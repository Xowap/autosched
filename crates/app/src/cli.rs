//! The `autosched` command line.
//!
//! Invoked without a subcommand, `autosched` opens the desktop window. Every
//! documented subcommand exists already so the interface is stable; each one
//! reports that its implementation has not landed yet.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};

/// What should I work on next?
///
/// Autosched reads your Linear tickets, your past working time and your
/// deadlines, and suggests the next ticket to pick up.
#[derive(Debug, Parser)]
#[command(name = "autosched", version, about, long_about = None)]
pub struct Cli {
    /// Flags shared by the window and every subcommand.
    #[command(flatten)]
    pub options: Options,

    /// What to run. Without a subcommand, the desktop app starts.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Global command-line options.
#[derive(Debug, Args)]
pub struct Options {
    /// Path of the SQLite database.
    ///
    /// Defaults to the configured database path.
    #[arg(long, global = true, value_name = "PATH", env = "AUTOSCHED_DB")]
    pub db: Option<PathBuf>,

    /// Start on a freshly seeded demo database with a fixed "now".
    #[arg(long, global = true)]
    pub demo: bool,
}

/// The CLI surface, mirroring `docs/spec`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sync issues from Linear.
    Sync {
        /// Re-fetch everything instead of continuing from the cursor.
        #[arg(long)]
        full: bool,
    },
    /// Work reports: ingest, report and backfill.
    Worklog {
        /// What to do.
        #[command(subcommand)]
        command: WorklogCommand,
    },
    /// The estimation pipeline.
    Estimate {
        /// What to do.
        #[command(subcommand)]
        command: EstimateCommand,
    },
    /// Restore the database from the replication bucket.
    Restore,
    /// Install the OpenCode work-report plugin.
    Plugin {
        /// What to do.
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Backfill your OpenCode history into work reports.
    Backfill,
    /// Development helpers.
    Dev {
        /// What to do.
        #[command(subcommand)]
        command: DevCommand,
    },
}

/// `autosched worklog …`
#[derive(Debug, Subcommand)]
pub enum WorklogCommand {
    /// Read new work-report files into the database.
    Ingest,
    /// Print the derived work intervals.
    Report,
    /// Rewrite history into work-report files.
    Backfill,
}

/// `autosched estimate …`
#[derive(Debug, Subcommand)]
pub enum EstimateCommand {
    /// Estimate the remaining effort of open issues.
    Run,
    /// Evaluate the model on held-out data.
    Eval,
    /// Print the current estimates.
    Show,
}

/// `autosched plugin …`
#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// Install the plugin into the OpenCode configuration.
    Install,
}

/// `autosched dev …`
#[derive(Debug, Subcommand)]
pub enum DevCommand {
    /// Seed a deterministic demo dataset.
    Seed {
        /// Random seed of the generated dataset.
        #[arg(long)]
        seed: Option<u64>,
    },
}

/// Run a subcommand.
pub fn run(command: Command) -> Result<()> {
    bail!("`autosched {}` is not implemented yet", path(&command))
}

/// The command as the user would type it.
fn path(command: &Command) -> String {
    match command {
        Command::Sync { .. } => "sync".to_owned(),
        Command::Worklog { command } => match command {
            WorklogCommand::Ingest => "worklog ingest".to_owned(),
            WorklogCommand::Report => "worklog report".to_owned(),
            WorklogCommand::Backfill => "worklog backfill".to_owned(),
        },
        Command::Estimate { command } => match command {
            EstimateCommand::Run => "estimate run".to_owned(),
            EstimateCommand::Eval => "estimate eval".to_owned(),
            EstimateCommand::Show => "estimate show".to_owned(),
        },
        Command::Restore => "restore".to_owned(),
        Command::Plugin { command } => match command {
            PluginCommand::Install => "plugin install".to_owned(),
        },
        Command::Backfill => "backfill".to_owned(),
        Command::Dev { command } => match command {
            DevCommand::Seed { .. } => "dev seed".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[test]
    fn the_cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_subcommand_means_the_desktop_app() {
        let cli = Cli::parse_from(["autosched"]);
        assert!(cli.command.is_none());
        assert!(!cli.options.demo);
        assert!(cli.options.db.is_none());
    }

    #[test]
    fn global_flags_are_accepted_before_and_after_a_subcommand() {
        let cli = Cli::parse_from(["autosched", "--demo", "dev", "seed", "--seed", "42"]);
        assert!(cli.options.demo);
        assert!(matches!(
            cli.command,
            Some(Command::Dev {
                command: DevCommand::Seed { seed: Some(42) }
            })
        ));

        let cli = Cli::parse_from(["autosched", "dev", "seed", "--db", "/tmp/x.db"]);
        assert_eq!(
            cli.options.db.as_deref(),
            Some(std::path::Path::new("/tmp/x.db"))
        );
    }

    #[test]
    fn every_subcommand_reports_that_it_is_missing() {
        let cli = Cli::parse_from(["autosched", "sync", "--full"]);
        let error = run(cli.command.expect("a subcommand")).expect_err("stubs fail");
        assert_eq!(error.to_string(), "`autosched sync` is not implemented yet");

        let cli = Cli::parse_from(["autosched", "worklog", "ingest"]);
        let error = run(cli.command.expect("a subcommand")).expect_err("stubs fail");
        assert_eq!(
            error.to_string(),
            "`autosched worklog ingest` is not implemented yet"
        );
    }
}
