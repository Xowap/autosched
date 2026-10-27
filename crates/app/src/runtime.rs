//! The tokio runtime that owns every blocking or async operation.
//!
//! GPUI runs on the main thread and must never block, so all database, network
//! and file work runs on a multi-thread tokio runtime living on its own thread
//! (spec 00, "Runtime model"). The composition root starts it once and passes
//! the `Handle` into `Services`; there is no process-wide runtime.

use anyhow::{Context as _, Result};
use tokio::runtime::Handle;

/// Start a fresh multi-thread runtime on a dedicated thread.
///
/// The thread parks forever on a pending future, which keeps the runtime (and
/// every task spawned on it) alive for the lifetime of the process.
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
            Ok(42),
            "the spawned task must run on the dedicated runtime thread"
        );
    }
}
