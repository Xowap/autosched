//! The tokio runtime that owns every blocking or async operation.
//!
//! GPUI runs on the main thread and must never block, so all database, network
//! and file work runs on a multi-thread tokio runtime living on its own thread
//! (spec 00, "Runtime model"). `Services` carries only the thread's `Handle`.

use std::sync::OnceLock;

use anyhow::{Context as _, Result};
use tokio::runtime::Handle;

/// Start a fresh multi-thread runtime on a dedicated thread.
///
/// The thread parks forever on a pending future, which keeps the runtime (and
/// every task spawned on it) alive for the lifetime of the process. Dropping
/// the returned handle does not stop the runtime.
pub fn start() -> Result<Handle> {
    let (sender, receiver) = std::sync::mpsc::channel();

    std::thread::Builder::new()
        .name("autosched-tokio".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };

            if sender.send(Ok(runtime.handle().clone())).is_err() {
                return;
            }

            runtime.block_on(std::future::pending::<()>());
        })
        .context("failed to spawn the autosched tokio runtime thread")?;

    receiver
        .recv()
        .context("the autosched tokio runtime thread stopped during startup")?
        .context("failed to build the autosched tokio runtime")
}

static SHARED: OnceLock<Handle> = OnceLock::new();

/// The process-wide runtime handle, started on first use.
///
/// The application calls this once during startup; the headless screenshots
/// binary and the tests reach it through their own `Services` setup.
pub fn shared() -> Result<Handle> {
    if let Some(handle) = SHARED.get() {
        return Ok(handle.clone());
    }

    let handle = start()?;
    Ok(SHARED.get_or_init(|| handle).clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_started_runtime_runs_spawned_tasks() {
        let handle = start().expect("start a tokio runtime");
        let (sender, receiver) = std::sync::mpsc::channel();

        handle.spawn(async move {
            let _ = sender.send(42_u32);
        });

        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(10)),
            Ok(42_u32),
            "the spawned task must run on the dedicated runtime thread"
        );
    }

    #[test]
    fn the_shared_runtime_is_one_runtime() {
        let first = shared().expect("first shared handle");
        let second = shared().expect("second shared handle");

        assert_eq!(
            first.id(),
            second.id(),
            "every caller must get the same shared runtime"
        );
    }
}
