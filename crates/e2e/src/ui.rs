//! Driving the real window through its accessibility tree
//! (`docs/spec/10-e2e.md`).
//!
//! **Decision (spike of E0): AT-SPI works.** GPUI exposes its widgets through
//! AccessKit, which registers the window on the AT-SPI bus of the session
//! ([`crate::session::Session`]) with roles, names, supported actions and
//! desktop-coordinate bounds — `docs/spec/10-e2e.md` asks for the spike and the
//! fallback to `xdotool` only if AT-SPI cannot reach the widgets. It can, so
//! this driver speaks AT-SPI: it reads the role, the accessible name, the states
//! and the bounds of every node ([`Node`], what the strict lookups need) and
//! [`UiDriver::click`] performs the node's own `click` action, which is the same
//! action a screen reader would invoke.
//!
//! **The fallback carries what AT-SPI cannot do or name** (the E2 finding of
//! `docs/spec/10-e2e.md` §Harness): a *gesture* — a click on a control of the
//! kit that registers no action at all, a drag and drop, the text a field
//! needs — is sent with `xdotool` at the bounds the tree reports, on the
//! scenario's own display ([`crate::app::App::click_at`],
//! [`crate::app::App::drag`], [`crate::app::App::type_text`]); `xdotool` also
//! finds the X window id and takes the screenshots.
//!
//! The lookups are deliberately strict: a name that matches no node, or more
//! than one, is an error naming what was found. A scenario must never click
//! "something close enough".

use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use crate::session::Session;

/// How long one accessibility call may take before it is a failure.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How deep the accessibility tree is read, and how many nodes at most.
///
/// The windows are deep (the shell, the panes, a page and its detail pane),
/// and a shallow or truncated dump would silently miss the widgets a scenario
/// is looking for, so both limits are generous.
const DUMP_DEPTH: u32 = 28;
const DUMP_NODES: u32 = 20_000;

/// One node of the accessibility tree.
#[derive(Debug, Clone, Deserialize)]
pub struct Node {
    /// AT-SPI role, as its name (`push button`, `tree item`, `heading` …).
    pub role: String,
    /// The accessible name: what a screen reader announces.
    pub name: String,
    /// The AT-SPI states (`showing`, `enabled`, …).
    #[serde(default)]
    pub states: Vec<String>,
    /// The node's bounds on the display, in desktop pixels, when it has any.
    #[serde(default)]
    pub bounds: Option<Bounds>,
    /// This node's position in the tree dump (`0/3/1`): what [`UiDriver::inside`]
    /// scopes a lookup with, within one snapshot.
    #[serde(default)]
    pub path: String,
}

impl Node {
    /// Whether the node is on screen.
    pub fn is_showing(&self) -> bool {
        self.states.iter().any(|state| state == "showing")
    }

    /// Whether the node is selected.
    pub fn is_selected(&self) -> bool {
        self.states.iter().any(|state| state == "selected")
    }

    /// The centre of the node on the display: where a pointer has to be to hit
    /// it, which is what the clicks AT-SPI cannot carry need
    /// (`docs/spec/10-e2e.md`: the tree says where a control is).
    pub fn centre(&self) -> Result<(i32, i32)> {
        let bounds = self.bounds.as_ref().with_context(|| {
            format!("the {0} named {1:?} is not on screen", self.role, self.name)
        })?;
        Ok((bounds.x + bounds.width / 2, bounds.y + bounds.height / 2))
    }
}

/// The bounds of a node, in desktop pixels.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Bounds {
    /// Left edge, in desktop pixels.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width, in pixels.
    pub width: i32,
    /// Height, in pixels.
    pub height: i32,
}

impl Bounds {
    /// A point in the `fraction` of the height, on the horizontal centre: the
    /// upper and lower quarters are where a drop inserts a row before or after
    /// its neighbour (spec 08 §Work buckets).
    pub fn at_height(&self, fraction: f64) -> (i32, i32) {
        (
            self.x + self.width / 2,
            self.y + (f64::from(self.height) * fraction) as i32,
        )
    }
}

/// The AT-SPI driver of one scenario.
pub struct UiDriver {
    session: Rc<Session>,
    app: String,
    script: PathBuf,
}

impl UiDriver {
    /// Drive the application `application` (its AT-SPI name, e.g. `autosched`)
    /// on the private session.
    pub fn new(session: Rc<Session>, application: &str) -> Self {
        Self {
            session,
            app: application.to_owned(),
            script: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ui/atspi.py"),
        }
    }

    /// Every node of the tree, depth first.
    pub fn nodes(&self) -> Result<Vec<Node>> {
        let answer = self.call(
            "dump",
            &[&self.app, &DUMP_NODES.to_string(), &DUMP_DEPTH.to_string()],
        )?;
        let nodes: Nodes = serde_json::from_value(answer).context("reading the tree dump")?;
        Ok(nodes.nodes)
    }

    /// The names of every node of `role`, for assertions and messages.
    fn names(&self, role: &str) -> Result<Vec<String>> {
        Ok(self
            .nodes()?
            .into_iter()
            .filter(|node| node.role == role)
            .map(|node| node.name)
            .collect())
    }

    /// Whether a node of `role` named `name` exists.
    pub fn has(&self, role: &str, name: &str) -> Result<bool> {
        Ok(self
            .nodes()?
            .iter()
            .any(|node| node.role == role && node.name == name))
    }

    /// The one node of `role` named `name`.
    pub fn find(&self, role: &str, name: &str) -> Result<Node> {
        let mut found: Vec<Node> = self
            .nodes()?
            .into_iter()
            .filter(|node| node.role == role && node.name == name)
            .collect();
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => bail!(
                "no {role} named {name:?} in the window; {} are: {:?}",
                role,
                self.names(role)?
            ),
            count => bail!("{count} {role} nodes are named {name:?}: the lookup must be unique"),
        }
    }

    /// Whether a node of `role` has a name containing `needle`.
    pub fn has_containing(&self, role: &str, needle: &str) -> Result<bool> {
        Ok(self
            .nodes()?
            .iter()
            .any(|node| node.role == role && node.name.contains(needle)))
    }

    /// The nodes of `role` whose name `accept` accepts and that are inside the
    /// node of `outer.0` named `outer.1`, from **one** snapshot of the tree.
    ///
    /// What a row carries is a node of its own (the project tag, the weight
    /// badge), and the tag of *this* row is the question — a name lookup alone
    /// would find the same tag on another row.
    pub fn inside(
        &self,
        outer: (&str, &str),
        role: &str,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Vec<Node>> {
        let nodes = self.nodes()?;
        let scope = nodes
            .iter()
            .find(|node| node.role == outer.0 && node.name == outer.1)
            .with_context(|| {
                format!(
                    "no {} named {:?} to look inside; the {} nodes are {:?}",
                    outer.0,
                    outer.1,
                    outer.0,
                    nodes
                        .iter()
                        .filter(|node| node.role == outer.0)
                        .map(|node| &node.name)
                        .collect::<Vec<_>>()
                )
            })?;
        let prefix = format!("{}/", scope.path);
        Ok(nodes
            .into_iter()
            .filter(|node| {
                node.role == role && node.path.starts_with(&prefix) && accept(&node.name)
            })
            .collect())
    }

    /// The one node of `role` named `name` inside the node of `outer.0` named
    /// `outer.1`.
    ///
    /// Strict like [`UiDriver::find`]: a row that holds no such node, or holds
    /// several, is an error naming what is there.
    pub fn inside_one(&self, outer: (&str, &str), role: &str, name: &str) -> Result<Node> {
        let mut found = self.inside(outer, role, |candidate| candidate == name)?;
        match found.len() {
            1 => Ok(found.remove(0)),
            0 => bail!(
                "the {} named {:?} holds no {role} named {name:?}: it holds {}",
                outer.0,
                outer.1,
                self.describe_inside(outer)?
            ),
            count => bail!(
                "the {} named {:?} holds {count} {role} named {name:?}",
                outer.0,
                outer.1
            ),
        }
    }

    /// Every node inside `outer`, as `<role> <name>`, for a failure message.
    fn describe_inside(&self, outer: (&str, &str)) -> Result<String> {
        let nodes = self.nodes()?;
        let Some(scope) = nodes
            .iter()
            .find(|node| node.role == outer.0 && node.name == outer.1)
        else {
            return Ok("<nothing: the row is gone>".to_owned());
        };
        let prefix = format!("{}/", scope.path);
        let inside: Vec<String> = nodes
            .iter()
            .filter(|node| node.path.starts_with(&prefix))
            .map(|node| format!("{} {:?}", node.role, node.name))
            .collect();
        Ok(inside.join(", "))
    }

    /// Wait until a node of `role` has a name `accept` accepts, and return it.
    ///
    /// The names of the shell carry live values (`Linear · Demo workspace:
    /// just now`), so a scenario waits on the part that does not change.
    pub fn wait_for_name(
        &self,
        role: &str,
        what: &str,
        timeout: Duration,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Node> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let found: Vec<Node> = self
                .nodes()?
                .into_iter()
                .filter(|node| node.role == role && accept(&node.name))
                .collect();
            match found.len() {
                1 => return Ok(found.into_iter().next().expect("one node")),
                count if count > 1 => bail!(
                    "{count} {role} nodes match {what}; the lookup must be unique: {:?}",
                    found.iter().map(|node| &node.name).collect::<Vec<_>>()
                ),
                _ => {}
            }
            if std::time::Instant::now() >= deadline {
                bail!(
                    "no {role} matched {what} within {timeout:?}; the {role} nodes are {:?}",
                    self.names(role)?
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Wait until at least one node of `role` has a name `accept` accepts, and
    /// answer the **first** one in tree order.
    ///
    /// A page that ranks its rows draws them in that order, so "the first
    /// suggestion" is a position in the tree, not a name a lookup can be
    /// unique on (`UiDriver::wait_for_name` refuses those).
    pub fn wait_for_first(
        &self,
        role: &str,
        what: &str,
        timeout: Duration,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Node> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let found = self
                .nodes()?
                .into_iter()
                .find(|node| node.role == role && accept(&node.name));
            match found {
                Some(node) => return Ok(node),
                None if std::time::Instant::now() >= deadline => bail!(
                    "no {role} matched {what} within {timeout:?}; the {role} nodes are {:?}",
                    self.names(role)?
                ),
                None => {}
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Wait until exactly one node of `role` named `name` exists.
    pub fn wait_for(&self, role: &str, name: &str, timeout: Duration) -> Result<Node> {
        let answer = self.call(
            "wait",
            &[
                &self.app,
                role,
                name,
                &(timeout.as_millis() as u64).to_string(),
            ],
        )?;
        serde_json::from_value(answer)
            .with_context(|| format!("waiting for the {role} named {name:?}"))
    }

    /// Perform the `click` action of the node of `role` named `name`, the way
    /// assistive technology does.
    pub fn click(&self, role: &str, name: &str) -> Result<Node> {
        let answer = self.call("click", &[&self.app, role, name])?;
        serde_json::from_value(answer)
            .with_context(|| format!("clicking the {role} named {name:?}"))
    }

    /// Click a control that may not be actionable **yet**: the app disables an
    /// action while its job or its check runs (spec 12 §2), and a disabled
    /// control exposes no `click` action — so the driver waits for the action to
    /// come back rather than clicking something close enough.
    pub fn click_when_ready(&self, role: &str, name: &str, timeout: Duration) -> Result<Node> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match self.click(role, name) {
                Ok(node) => return Ok(node),
                Err(error) if std::time::Instant::now() >= deadline => {
                    return Err(error)
                        .with_context(|| format!("clicking the {role} named {name:?}"));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    /// Run one driver command and return its JSON answer.
    fn call(&self, command: &str, args: &[&str]) -> Result<serde_json::Value> {
        let out = Command::new("timeout")
            .arg(CALL_TIMEOUT.as_secs().to_string())
            .arg("python3")
            .arg(&self.script)
            .arg(command)
            .args(args)
            .env("DISPLAY", self.session.display())
            .env("DBUS_SESSION_BUS_ADDRESS", self.session.session_bus())
            .env("AT_SPI_BUS_ADDRESS", self.session.at_spi_bus())
            .env("XDG_RUNTIME_DIR", self.session.runtime_dir())
            .output()
            .with_context(|| format!("running the accessibility driver ({command})"))?;

        if !out.status.success() {
            bail!(
                "the accessibility driver {command} {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        serde_json::from_slice(&out.stdout)
            .with_context(|| format!("the driver {command} did not answer JSON"))
    }
}

#[derive(Deserialize)]
struct Nodes {
    nodes: Vec<Node>,
}
