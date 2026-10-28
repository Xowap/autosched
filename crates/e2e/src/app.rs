//! The real application on the private display (`docs/spec/10-e2e.md`).
//!
//! [`App`] launches the `autosched` binary with the environment of a scenario
//! — the private display and D-Bus session, the temporary home, the test
//! keyring, the temp database, the fake endpoints in the settings — and waits
//! for its window. It is killed by PID ([`App::kill`]) or closed like a window
//! manager closes it ([`App::close_window`]), never by a name pattern.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    ClientMessageData, ClientMessageEvent, ConnectionExt as _, EventMask,
};

use crate::session::Session;

/// How long the window may take to appear after the process started.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a screenshot waits for the window to paint. GPUI presents the first
/// frame of a process's *first* window seconds after the window is mapped (the
/// renderer initialises), which is longer than the accessibility tree needs to
/// appear.
const PAINT_TIMEOUT: Duration = Duration::from_secs(20);

/// How many moves a pointer drag makes between its two ends.
///
/// GPUI starts a drag once the pointer has moved past its threshold and every
/// row along the path decides where a drop would land, so the path — not just
/// its end — is what a drop needs (`App::drag`).
const DRAG_STEPS: i32 = 10;

/// How long a drag waits between two moves: enough for the frames that follow
/// the pointer to be drawn.
const DRAG_STEP_MILLIS: u64 = 60;

/// How long `xdotool type` waits between keystrokes, in milliseconds.
///
/// A text field's value arrives a keystroke at a time, and GPUI's input drops
/// keystrokes that land in the same frame as the one before.
const TYPE_DELAY: &str = "40";

/// The same, for `xdotool key`.
const KEY_DELAY: &str = "60";

/// A running application.
pub struct App {
    child: Child,
    window: u32,
    session: Rc<Session>,
    log: PathBuf,
    exited: Option<ExitStatus>,
}

impl App {
    /// Launch `binary` with `env` and `args` on `session`, writing everything
    /// the process prints to `log`, and wait for the window titled `title`.
    ///
    /// The log is a path of its own: a scenario that runs the app twice (the
    /// crash and the recovery of `docs/spec/10-e2e.md` §E2E-3) keeps the two
    /// processes' logs apart. A restore *replaces* the process (`exec`), so the
    /// second half of a run keeps writing to the same file.
    pub fn launch(
        session: Rc<Session>,
        log: &Path,
        binary: &Path,
        args: &[String],
        env: &[(String, String)],
        title: &str,
    ) -> Result<Self> {
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let log = log.to_path_buf();
        let out =
            std::fs::File::create(&log).with_context(|| format!("creating {}", log.display()))?;
        let err = out.try_clone().context("cloning the log file")?;

        let mut command = Command::new(binary);
        command
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        for (name, value) in env {
            command.env(name, value);
        }

        let child = command
            .spawn()
            .with_context(|| format!("launching {}", binary.display()))?;
        let pid = child.id();
        let mut app = Self {
            child,
            window: 0,
            session,
            log,
            exited: None,
        };
        app.window = app
            .window_titled(title, WINDOW_TIMEOUT)
            .with_context(|| format!("the window {title:?} of pid {pid} never appeared"))?;
        Ok(app)
    }

    /// The window the application opened first.
    pub fn window(&self) -> u32 {
        self.window
    }

    /// Wait for a window of this process whose title is exactly `title`, and
    /// return its X window id.
    ///
    /// The id comes from `xdotool search --pid` (only this process's windows)
    /// and the title is compared here rather than by `xdotool --name`: the
    /// window titles carry an em dash (`Autosched — Settings`), which the
    /// `--name` pattern of this xdotool does not match.
    pub fn window_titled(&self, title: &str, timeout: Duration) -> Result<u32> {
        let deadline = Instant::now() + timeout;
        loop {
            let windows = self.windows()?;
            if let Some((id, _)) = windows.iter().find(|(_, name)| name == title) {
                return Ok(*id);
            }
            if Instant::now() >= deadline {
                bail!(
                    "no window titled {title:?} after {timeout:?}; the process has {windows:?} \
                     and its log is {}",
                    self.log.display()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The windows of this process: `(X window id, title)`.
    fn windows(&self) -> Result<Vec<(u32, String)>> {
        let out = self.xdotool(&["search", "--pid", &self.pid().to_string()])?;
        let mut windows = Vec::new();
        for id in out
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
        {
            let title = match self.xdotool(&["getwindowname", &id.to_string()]) {
                Ok(title) => title.trim().to_owned(),
                // A window that disappeared between the two calls.
                Err(_) => continue,
            };
            windows.push((id, title));
        }
        Ok(windows)
    }

    /// Close `window` the way a window manager does: a `WM_DELETE_WINDOW`
    /// client message, which the platform turns into an ordinary window close,
    /// and then the application's own quit path (it exits once its last window
    /// is closed).
    ///
    /// The message is verified and re-sent until the window is **really gone**
    /// (bounded by `timeout`). Nothing acknowledges a client message — the
    /// harness is not a window manager — and GPUI's X11 client processes the
    /// connection from a file-descriptor event source: after a burst of X
    /// traffic (the screenshots of a scenario) it can sleep through a message
    /// that is already queued. Each retry therefore nudges the pointer inside
    /// the window first, which is an X event like any other keystroke or click
    /// a user would produce. A window that never closes is an error naming what
    /// is left.
    pub fn close_window(&self, window: u32, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.xdotool(&[
                "mousemove",
                "--window",
                &window.to_string(),
                &(attempt % 2).to_string(),
                "0",
            ])?;
            self.send_delete_window(window)?;

            let next_try = Instant::now() + Duration::from_millis(700);
            while Instant::now() < next_try {
                if !self.windows()?.iter().any(|(id, _)| *id == window) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if Instant::now() >= deadline {
                bail!(
                    "window {window} did not close within {timeout:?} ({attempt} attempts); \
                     the application still has {:?}",
                    self.windows()?
                );
            }
        }
    }

    /// Send one `WM_DELETE_WINDOW` client message to `window`.
    fn send_delete_window(&self, window: u32) -> Result<()> {
        let (connection, _) = x11rb::connect(Some(self.session.display()))
            .with_context(|| format!("connecting to {}", self.session.display()))?;
        let delete = connection
            .intern_atom(false, b"WM_DELETE_WINDOW")
            .context("interning WM_DELETE_WINDOW")?
            .reply()
            .context("interning WM_DELETE_WINDOW")?
            .atom;
        let event = ClientMessageEvent::new(
            32,
            window,
            delete,
            ClientMessageData::from([delete, 1, 0, 0, 0]),
        );
        connection
            .send_event(false, window, EventMask::NO_EVENT, event)
            .context("sending WM_DELETE_WINDOW")?;
        connection.flush().context("flushing the X connection")?;
        Ok(())
    }

    /// Wait for the process to end on its own, and return how it ended.
    pub fn wait_exit(&mut self, timeout: Duration) -> Result<ExitStatus> {
        if let Some(status) = self.exited {
            return Ok(status);
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self
                .child
                .try_wait()
                .context("waiting for the application")?
            {
                Some(status) => {
                    self.exited = Some(status);
                    return Ok(status);
                }
                None if Instant::now() >= deadline => {
                    bail!(
                        "the application did not exit within {timeout:?}; its windows are {:?} \
                         and its log is {}",
                        self.windows().unwrap_or_default(),
                        self.log.display()
                    );
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    /// Kill the process (only ever the PID this fixture started) and reap it,
    /// so a failed scenario leaves neither a window nor a zombie behind.
    ///
    /// `SIGKILL`: exactly what the `kill -9` of
    /// `docs/spec/10-e2e.md` §E2E-3 does to a crashed application. The
    /// database it had open keeps its WAL, and nothing of it is flushed.
    pub fn kill(&mut self) {
        if self.exited.is_some() {
            return;
        }
        let _ = self.child.kill();
        self.exited = self.child.wait().ok();
    }

    /// The process id of the application (the one [`App::kill`] kills and the
    /// windows of [`App::window_titled`] belong to).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Everything the process wrote to stdout and stderr so far.
    fn log(&self) -> Result<String> {
        std::fs::read_to_string(&self.log)
            .with_context(|| format!("reading {}", self.log.display()))
    }

    /// The `tracing` lines of `level` (e.g. `ERROR`) the app logged.
    pub fn log_lines(&self, level: &str) -> Result<Vec<String>> {
        let log = self.log()?;
        Ok(log
            .lines()
            .filter(|line| line.contains(&format!(" {level} ")))
            .map(str::to_owned)
            .collect())
    }

    /// Scroll the wheel `steps` notches down inside `window` at `(x, y)`, in
    /// window-relative pixels: the wheel is what moves a form taller than its
    /// window (the Backup section of `docs/spec/12-application.md` §2 keeps its
    /// **Back up now** and **Restore…** below the fold).
    ///
    /// `docs/spec/10-e2e.md` sends what AT-SPI cannot carry through `xdotool`,
    /// and a wheel event is one of those: the accessibility tree says where a
    /// control is, not that a pointer has to reach it.
    pub fn scroll(&self, window: u32, x: i32, y: i32, steps: u32) -> Result<()> {
        self.point_inside(window, x, y)?;
        self.xdotool(&[
            "click",
            "--repeat",
            &steps.to_string(),
            // Button 5 is the wheel's "down" notch.
            "5",
        ])?;
        Ok(())
    }

    /// Move the pointer to `(x, y)` inside `window`, in window-relative pixels.
    ///
    /// The wheel is aimed at a *form* rather than at a node the accessibility
    /// tree knows (`App::scroll`), so this one takes the pane's own
    /// coordinates; [`App::click_at`] and [`App::drag`] take the desktop ones
    /// the node bounds are reported in.
    fn point_inside(&self, window: u32, x: i32, y: i32) -> Result<()> {
        self.xdotool(&[
            "mousemove",
            "--window",
            &window.to_string(),
            &x.to_string(),
            &y.to_string(),
        ])?;
        Ok(())
    }

    /// Click the left button at `(x, y)`, in **desktop** pixels.
    ///
    /// A pointer click is what AT-SPI cannot carry: a control that registers no
    /// `click` action — a text field, whose node says where it is and nothing
    /// else — is reached with the pointer, exactly as a user reaches it.
    pub fn click_at(&self, x: i32, y: i32) -> Result<()> {
        self.xdotool(&["mousemove", &x.to_string(), &y.to_string()])?;
        self.xdotool(&["click", "1"])?;
        Ok(())
    }

    /// Drag from `(from_x, from_y)` to `(to_x, to_y)`, in **desktop** pixels:
    /// press, move in steps, release — a real drag & drop, which is what
    /// spec 10 §E2E-2 asks for ("drag a sequence into another bucket").
    ///
    /// The pointer moves in [`DRAG_STEPS`] steps rather than jumping: GPUI
    /// starts a drag once the pointer has moved past its threshold, and every
    /// row under the pointer decides where the drop lands, so the path — not
    /// just its end — is what makes a drop land on the right target.
    pub fn drag(&self, from: (i32, i32), to: (i32, i32)) -> Result<()> {
        self.xdotool(&["mousemove", &from.0.to_string(), &from.1.to_string()])?;
        self.xdotool(&["mousedown", "1"])?;
        for step in 1..=DRAG_STEPS {
            let x = from.0 + (to.0 - from.0) * step / DRAG_STEPS;
            let y = from.1 + (to.1 - from.1) * step / DRAG_STEPS;
            self.xdotool(&["mousemove", &x.to_string(), &y.to_string()])?;
            std::thread::sleep(Duration::from_millis(DRAG_STEP_MILLIS));
        }
        self.xdotool(&["mouseup", "1"])?;
        Ok(())
    }

    /// Type `text` into `window`, as a keyboard user does.
    ///
    /// The keystrokes go to the window's own keyboard focus — the input GPUI
    /// has focused — which is the one way to say something to a text field: its
    /// AT-SPI node carries no text interface to write through
    /// (spec 10 §Harness).
    pub fn type_text(&self, window: u32, text: &str) -> Result<()> {
        self.focus_window(window)?;
        self.xdotool(&["type", "--delay", TYPE_DELAY, text])?;
        Ok(())
    }

    /// Press the keys of `keys` (`alt+Down`, `ctrl+a`, `Return`) in `window`.
    pub fn press_keys(&self, window: u32, keys: &[&str]) -> Result<()> {
        self.focus_window(window)?;
        let mut args = vec!["key", "--delay", KEY_DELAY];
        args.extend_from_slice(keys);
        self.xdotool(&args)?;
        Ok(())
    }

    /// Give `window` the keyboard, the way a window manager's focus click does:
    /// the X input focus follows the pointer on a bare `Xvfb`, and GPUI only
    /// delivers keys to the window it considers focused.
    fn focus_window(&self, window: u32) -> Result<()> {
        self.xdotool(&["windowfocus", "--sync", &window.to_string()])?;
        Ok(())
    }

    /// Save a screenshot of `window` as PNG.
    ///
    /// The shot waits for the window to **paint**: an X window whose first frame
    /// the renderer has not presented yet answers an `import` with an empty
    /// image, and a scenario's shots are what a reviewer reads
    /// (`docs/spec/10-e2e.md`) — a black PNG says nothing about the app. A
    /// window that never paints keeps the last capture, so a scenario never
    /// fails for a screenshot.
    pub fn screenshot(&self, window: u32, path: &Path) -> Result<()> {
        let deadline = Instant::now() + PAINT_TIMEOUT;
        loop {
            self.capture(window, path)?;
            if colours(path)? > 1 || Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Write one `import` of `window` to `path`.
    fn capture(&self, window: u32, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let out = Command::new("import")
            .env("DISPLAY", self.session.display())
            .args(["-window", &window.to_string()])
            .arg(path)
            .output()
            .with_context(|| format!("screenshotting window {window}"))?;
        if !out.status.success() {
            bail!(
                "import -window {window} failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// Run an `xdotool` command against the private display.
    ///
    /// A search that finds nothing is an empty answer, not a failure: the
    /// caller is usually waiting for a window to appear.
    fn xdotool(&self, args: &[&str]) -> Result<String> {
        let out = Command::new("xdotool")
            .env("DISPLAY", self.session.display())
            .args(args)
            .output()
            .with_context(|| format!("running xdotool {}", args.join(" ")))?;
        if !out.status.success() && !args.first().is_some_and(|command| *command == "search") {
            bail!(
                "xdotool {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // A test that failed must not leave the user's machine with a stray
        // window, a GPU context and a background job runner.
        self.kill();
    }
}

/// How many colours the PNG at `path` holds: one means the window has not
/// painted yet (`App::screenshot`).
fn colours(path: &Path) -> Result<u64> {
    let out = Command::new("identify")
        .args(["-format", "%k"])
        .arg(path)
        .output()
        .with_context(|| format!("reading {} back", path.display()))?;
    if !out.status.success() {
        bail!(
            "identify {} failed ({}): {}",
            path.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .with_context(|| format!("identify {} answered {:?}", path.display(), out.stdout))
}
