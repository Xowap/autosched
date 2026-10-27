//! The `autosched` command line.
//!
//! Invoked without a subcommand, `autosched` opens the desktop window. The
//! subcommands of `docs/spec` print plain text, one fact per line as
//! `key=value`, so agents and the e2e scenarios can assert on them. Every
//! command receives its [`Context`] (open database, configuration, clock,
//! runtime) from the composition root in `main.rs`: nothing here reads the
//! environment, and the subcommands that T10b owns still report that they are
//! missing.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use autosched_core::clock::Clock;
use autosched_core::issue::IssueGraph;
use autosched_core::schedule::{ScheduleFocusHours, StrategyPreset, schedule};
use autosched_core::sequence;
use autosched_db::repo;
use autosched_db::{Config, row::BucketRow};
use chrono::{DateTime, Utc};
use clap::{Args, Parser, Subcommand, ValueEnum};
use sea_orm::DatabaseConnection;
use tokio::runtime::Handle;

use crate::data;
use crate::demo;

/// The name the CLI uses for the implicit root of the tree (spec 08 uses the
/// same word in the bucket picker).
const ROOT_BUCKET_NAME: &str = "Root";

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
    /// `AUTOSCHED_DB` is the environment equivalent (read here, at the CLI
    /// entry point); when neither is given, `[paths] database` of the
    /// configuration is used.
    #[arg(long, global = true, value_name = "PATH", env = "AUTOSCHED_DB")]
    pub db: Option<PathBuf>,

    /// Start on a freshly seeded demo database with a fixed "now".
    ///
    /// Only the desktop window uses it; it takes precedence over `--db`.
    #[arg(long, global = true)]
    pub demo: bool,
}

/// Everything a subcommand needs, built by the composition root.
#[derive(Clone)]
pub struct Context {
    /// The tokio runtime the database work runs on.
    pub runtime: Handle,
    /// The open database.
    pub db: DatabaseConnection,
    /// The loaded configuration file.
    pub config: Arc<Config>,
    /// The process clock (`AUTOSCHED_NOW` freezes it).
    pub clock: Arc<dyn Clock>,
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
    /// List the sequences waiting in triage.
    Triage,
    /// Put a work sequence in a bucket.
    Place {
        /// Identifier of any issue of the sequence (e.g. `KFF-102`).
        identifier: String,
        /// Bucket path, `/`-separated (e.g. `Clients/Primagaz`); missing
        /// buckets are created. The default is the root of the tree.
        #[arg(long, value_name = "PATH")]
        bucket: Option<String>,
        /// Weight of the target bucket, `0..=1000`.
        #[arg(long, value_name = "N")]
        weight: Option<i32>,
    },
    /// Discard a work sequence: it leaves triage.
    Discard {
        /// Identifier of any issue of the sequence.
        identifier: String,
    },
    /// Suggest what to work on next.
    Schedule {
        /// Which strategy to run.
        #[arg(long, value_enum, default_value_t = StrategyArg::Balanced)]
        strategy: StrategyArg,
        /// Maximum number of suggestions.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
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

/// The scheduling strategies of `docs/spec/04` §Strategies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StrategyArg {
    /// Balanced (the default).
    Balanced,
    /// Deadline first.
    DeadlineFirst,
    /// Overlooked first.
    OverlookedFirst,
    /// Priority first.
    PriorityFirst,
    /// Quick wins.
    QuickWins,
}

impl StrategyArg {
    /// The value as typed on the command line (`deadline-first`).
    fn name(self) -> &'static str {
        match self {
            StrategyArg::Balanced => "balanced",
            StrategyArg::DeadlineFirst => "deadline-first",
            StrategyArg::OverlookedFirst => "overlooked-first",
            StrategyArg::PriorityFirst => "priority-first",
            StrategyArg::QuickWins => "quick-wins",
        }
    }
}

impl From<StrategyArg> for StrategyPreset {
    fn from(arg: StrategyArg) -> Self {
        match arg {
            StrategyArg::Balanced => StrategyPreset::Balanced,
            StrategyArg::DeadlineFirst => StrategyPreset::DeadlineFirst,
            StrategyArg::OverlookedFirst => StrategyPreset::OverlookedFirst,
            StrategyArg::PriorityFirst => StrategyPreset::PriorityFirst,
            StrategyArg::QuickWins => StrategyPreset::QuickWins,
        }
    }
}

/// Run a subcommand on the runtime of the composition root.
pub fn run(command: Command, context: &Context) -> Result<()> {
    context.runtime.block_on(run_async(command, context))
}

/// The subcommands themselves.
async fn run_async(command: Command, context: &Context) -> Result<()> {
    match command {
        Command::Triage => triage(context).await,
        Command::Place {
            identifier,
            bucket,
            weight,
        } => place(context, &identifier, bucket.as_deref(), weight).await,
        Command::Discard { identifier } => discard(context, &identifier).await,
        Command::Schedule { strategy, limit } => schedule_cli(context, strategy, limit).await,
        Command::Dev {
            command: DevCommand::Seed { seed: seed_value },
        } => seed(context, seed_value.unwrap_or(demo::DEFAULT_SEED)).await,
        other => bail!("`autosched {}` is not implemented yet", path(&other)),
    }
}

/// `autosched triage`: the sequences of the triage set of `docs/spec/03`, in
/// order, one line of facts each.
async fn triage(context: &Context) -> Result<()> {
    let dataset = data::Dataset::load(&context.db, &context.config).await?;
    let sequences = sequence::triage(&dataset.graph, &dataset.placed, &dataset.discarded);

    for (rank, seq) in sequences.iter().enumerate() {
        let root = identifier_of(&dataset.graph, &seq.root_id)?;
        let head = match sequence::head(&dataset.graph, seq) {
            Some(head) => identifier_of(&dataset.graph, &head)?,
            None => "none".to_owned(),
        };
        let remaining =
            sequence::remaining_hours(&dataset.graph, seq, &dataset.estimates, &dataset.worked);

        println!(
            "rank={} root={root} head={head} members={} remaining={remaining:.1}h",
            rank + 1,
            seq.members.len(),
        );
    }
    println!("count={}", sequences.len());
    Ok(())
}

/// `autosched place`: put the sequence of `identifier` into a bucket,
/// creating the buckets of the path when they do not exist yet.
async fn place(
    context: &Context,
    identifier: &str,
    bucket_path: Option<&str>,
    weight: Option<i32>,
) -> Result<()> {
    let graph = data::load_issue_graph(&context.db, &context.config).await?;
    let now = context.clock.now();

    let (issue, root_id) = resolve_sequence(&graph, identifier)?;
    let root = identifier_of(&graph, &root_id)?;

    // Validate before writing anything: a rejected command must not create
    // buckets or move a sequence.
    if weight.is_some() && bucket_path.is_none() {
        bail!("--weight needs --bucket: the root of the tree has no weight");
    }

    let bucket = match bucket_path {
        Some(path) => Some(ensure_bucket(&context.db, path, now).await?),
        None => None,
    };
    if let Some(weight) = weight {
        let target = bucket
            .as_ref()
            .expect("a weight was rejected without a bucket above");
        repo::buckets::set_weight(&context.db, target.id, weight, now).await?;
    }
    repo::placements::append(
        &context.db,
        &root_id,
        bucket.as_ref().map(|bucket| bucket.id),
        now,
    )
    .await?;

    println!("issue={issue}");
    println!("root={root}");
    println!("bucket={}", bucket_path.unwrap_or(ROOT_BUCKET_NAME));
    if let Some(weight) = weight {
        println!("weight={weight}");
    }
    Ok(())
}

/// `autosched discard`: remove the sequence of `identifier` from triage.
async fn discard(context: &Context, identifier: &str) -> Result<()> {
    let graph = data::load_issue_graph(&context.db, &context.config).await?;
    let (_, root_id) = resolve_sequence(&graph, identifier)?;
    let root = identifier_of(&graph, &root_id)?;

    if repo::placements::placed_issue_ids(&context.db)
        .await?
        .contains(&root_id)
    {
        bail!("{root} is placed in a bucket: move it back to triage first");
    }

    repo::discards::discard(&context.db, &root_id, None, context.clock.now()).await?;
    println!("discarded={root}");
    Ok(())
}

/// `autosched schedule`: the suggestions of `docs/spec/04`, in rank order, one
/// line of facts each.
async fn schedule_cli(
    context: &Context,
    strategy: StrategyArg,
    limit: Option<usize>,
) -> Result<()> {
    let preset: StrategyPreset = strategy.into();
    let mut params = preset.params();
    if let Some(limit) = limit {
        params.max_suggestions = limit;
    }

    let now = context.clock.now();
    let work_schedule = data::work_schedule(&context.config)?;
    let graph = data::load_issue_graph(&context.db, &context.config).await?;
    let tree = data::load_sched_tree(&context.db, &graph, &params, now).await?;

    let focus = ScheduleFocusHours::new(now, &work_schedule);
    let suggestions = schedule(&tree, &params, &focus);

    for suggestion in &suggestions {
        println!(
            "rank={} id={} title={:?} slice={:.2}h start=+{:.2}h weight={:.2} bucket={} reasons=\"{}\"",
            suggestion.rank,
            suggestion.identifier,
            suggestion.title,
            suggestion.slice_hours,
            suggestion.cumulative_hours,
            suggestion.weight,
            bucket_path(&suggestion.bucket_path),
            suggestion.reasons.join("; "),
        );
    }
    println!("strategy={}", strategy.name());
    println!("count={}", suggestions.len());
    Ok(())
}

/// `autosched dev seed`: write the demo dataset of `docs/spec/09-testing.md`.
async fn seed(context: &Context, seed: u64) -> Result<()> {
    let summary = demo::seed(&context.db, seed).await?;
    println!("user={}", demo::USER);
    for line in summary.lines() {
        println!("{line}");
    }
    Ok(())
}

/// A bucket path, with the implicit root of the tree named.
fn bucket_path(path: &[String]) -> String {
    if path.is_empty() {
        return ROOT_BUCKET_NAME.to_owned();
    }
    path.join("/")
}

/// The identifier of a cached issue, as the CLI prints it.
fn identifier_of(graph: &IssueGraph, id: &str) -> Result<String> {
    graph
        .node(id)
        .map(|node| node.identifier.clone())
        .with_context(|| format!("issue {id} is not cached"))
}

/// The sequence root of `identifier`, together with the requested identifier.
fn resolve_sequence(graph: &IssueGraph, identifier: &str) -> Result<(String, String)> {
    let issue = graph
        .nodes()
        .find(|node| node.identifier == identifier)
        .with_context(|| format!("no issue with identifier {identifier}"))?;

    let root_id = sequence::root_of(graph, &issue.id)
        .with_context(|| format!("issue {identifier} has no work sequence"))?;
    Ok((issue.identifier.clone(), root_id))
}

/// The bucket named by a `/`-separated path, created when missing.
///
/// Every segment is a bucket of its parent; an existing bucket is reused, so
/// placing twice on the same path only moves the sequence.
async fn ensure_bucket(
    db: &DatabaseConnection,
    path: &str,
    now: DateTime<Utc>,
) -> Result<BucketRow> {
    let segments: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        bail!("--bucket {path:?} has no bucket name");
    }
    if segments.len() > 1 && segments.contains(&ROOT_BUCKET_NAME) {
        bail!("--bucket {path:?}: {ROOT_BUCKET_NAME} is the root of the tree, not a bucket");
    }

    let mut parent: Option<i32> = None;
    for segment in segments {
        let existing = repo::buckets::children(db, parent)
            .await?
            .into_iter()
            .find(|child| child.name == segment);
        let bucket = match existing {
            Some(bucket) => bucket,
            None => repo::buckets::create(db, parent, segment, now).await?,
        };
        parent = Some(bucket.id);
    }

    let id = parent.expect("the path has at least one segment");
    Ok(repo::buckets::require(db, id).await?)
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
        Command::Triage => "triage".to_owned(),
        Command::Place { identifier, .. } => format!("place {identifier}"),
        Command::Discard { identifier } => format!("discard {identifier}"),
        Command::Schedule { .. } => "schedule".to_owned(),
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
    fn place_and_schedule_parse_their_arguments() {
        let cli = Cli::parse_from([
            "autosched",
            "place",
            "KFF-102",
            "--bucket",
            "Clients/Primagaz",
            "--weight",
            "20",
        ]);
        assert!(matches!(
            cli.command,
            Some(Command::Place {
                ref identifier,
                bucket: Some(ref bucket),
                weight: Some(20),
            }) if identifier == "KFF-102" && bucket == "Clients/Primagaz"
        ));

        let cli = Cli::parse_from(["autosched", "schedule", "--strategy", "deadline-first"]);
        assert!(matches!(
            cli.command,
            Some(Command::Schedule {
                strategy: StrategyArg::DeadlineFirst,
                limit: None,
            })
        ));

        // An unknown strategy is rejected by clap instead of silently ignored.
        assert!(Cli::try_parse_from(["autosched", "schedule", "--strategy", "nope"]).is_err());
    }

    #[test]
    fn every_strategy_argument_maps_to_its_preset() {
        for (arg, preset) in [
            (StrategyArg::Balanced, StrategyPreset::Balanced),
            (StrategyArg::DeadlineFirst, StrategyPreset::DeadlineFirst),
            (
                StrategyArg::OverlookedFirst,
                StrategyPreset::OverlookedFirst,
            ),
            (StrategyArg::PriorityFirst, StrategyPreset::PriorityFirst),
            (StrategyArg::QuickWins, StrategyPreset::QuickWins),
        ] {
            assert_eq!(StrategyPreset::from(arg), preset);
        }
    }

    #[test]
    fn the_subcommands_of_t10b_are_still_stubs() {
        for (argv, expected) in [
            (vec!["autosched", "sync", "--full"], "sync"),
            (vec!["autosched", "worklog", "ingest"], "worklog ingest"),
            (vec!["autosched", "worklog", "report"], "worklog report"),
            (vec!["autosched", "worklog", "backfill"], "worklog backfill"),
            (vec!["autosched", "estimate", "run"], "estimate run"),
            (vec!["autosched", "estimate", "eval"], "estimate eval"),
            (vec!["autosched", "estimate", "show"], "estimate show"),
            (vec!["autosched", "restore"], "restore"),
            (vec!["autosched", "backfill"], "backfill"),
            (vec!["autosched", "plugin", "install"], "plugin install"),
        ] {
            let cli = Cli::parse_from(argv);
            assert_eq!(path(&cli.command.expect("a subcommand")), expected);
        }
    }
}
