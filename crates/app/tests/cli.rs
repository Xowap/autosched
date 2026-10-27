//! End-to-end tests of the `autosched` subcommands (spec 09 §Levels, spec 10
//! §"CLI additions required by the scenarios").
//!
//! Every test runs the **real binary** the way the e2e harness does: a
//! temporary `HOME` with a `config.toml`, an isolated database path and the
//! demo instant in `AUTOSCHED_NOW`, asserting on the plain-text output.
//! ```text
//! cargo test -p autosched-app --test cli
//! ```

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The binary cargo built for this test.
fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_autosched"))
}

/// A temporary home directory, config file and database.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("autosched-cli-")
            .tempdir()
            .expect("a temporary directory");
        std::fs::create_dir_all(dir.path().join("home")).expect("home directory");
        std::fs::write(
            dir.path().join("config.toml"),
            "[user]\nlinear_user_id = \"user-me\"\n",
        )
        .expect("config file");
        Self { dir }
    }

    fn db(&self) -> PathBuf {
        self.db_named("autosched")
    }

    fn db_named(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.db"))
    }

    /// Run `autosched <args…>` against this fixture's database.
    fn run(&self, args: &[&str]) -> Output {
        let db = self.db();
        self.run_on(&db, args)
    }

    /// Run `autosched <args…>` against `db`.
    fn run_on(&self, db: &Path, args: &[&str]) -> Output {
        Command::new(binary())
            .arg("--db")
            .arg(db)
            .args(args)
            .env("HOME", self.dir.path().join("home"))
            .env("AUTOSCHED_CONFIG", self.dir.path().join("config.toml"))
            .env("AUTOSCHED_NOW", "2026-10-27T10:00:00+01:00")
            .env("AUTOSCHED_LOG", "warn")
            .env_remove("AUTOSCHED_DB")
            .output()
            .expect("run the autosched binary")
    }

    /// Seed the demo dataset and return the database path.
    fn seeded(&self) -> PathBuf {
        let output = self.run(&["dev", "seed"]);
        assert!(
            output.status.success(),
            "dev seed failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.db()
    }
}

/// stdout of a successful run.
fn report(output: &Output) -> String {
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

/// stderr of a failed run, asserting the exit code.
fn failure(output: &Output) -> String {
    assert!(
        !output.status.success(),
        "command unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stderr.clone()).expect("utf-8 stderr")
}

/// The `key=value` lines of a report, as `(key, value)` pairs.
fn facts(output: &str) -> Vec<(&str, &str)> {
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.split_once('=')
                .expect("every line is a key=value fact")
        })
        .collect()
}

/// The bucket names stored in `db`, as a later run would see them (no
/// subcommand lists buckets yet, so this reads the SQLite file directly).
fn bucket_names(db: &Path) -> Vec<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime");
    runtime.block_on(async {
        let connection = autosched_db::connect(db).await.expect("open the database");
        autosched_db::repo::buckets::list(&connection)
            .await
            .expect("buckets")
            .into_iter()
            .map(|bucket| bucket.name)
            .collect()
    })
}

/// The value of a `key=value` fact, if present.
fn fact<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    facts(output)
        .into_iter()
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value)
}

#[test]
fn dev_seed_writes_the_demo_dataset() {
    let fixture = Fixture::new();
    let output = fixture.run(&["dev", "seed"]);
    let stdout = report(&output);

    // The fixture-derived counts are exact; the generated work history is
    // checked for its order of magnitude.
    assert!(
        stdout.starts_with(
            "user=user-me\nissues=45\nrelations=2\nbuckets=6\nplacements=8\ndiscards=2\nestimates=28\n"
        ),
        "stdout was:\n{stdout}"
    );
    let events: usize = fact(&stdout, "work_events")
        .expect("work_events")
        .parse()
        .expect("a number");
    let intervals: usize = fact(&stdout, "work_intervals")
        .expect("work_intervals")
        .parse()
        .expect("a number");
    assert!(events > 100, "work_events was {events}");
    assert!(intervals >= 20, "work_intervals was {intervals}");
}

#[test]
fn dev_seed_is_deterministic_and_refuses_a_used_database() {
    let fixture = Fixture::new();
    let first = fixture.db_named("first");
    let second = fixture.db_named("second");
    let other = fixture.db_named("other");

    let seed =
        |db: &Path, seed: &str| report(&fixture.run_on(db, &["dev", "seed", "--seed", seed]));
    let baseline = seed(&first, "42");
    assert_eq!(
        baseline,
        seed(&second, "42"),
        "the same seed writes the same dataset"
    );

    // Another seed only moves the generated work history: the fixture-derived
    // lines (the first seven) are identical.
    let different = seed(&other, "7");
    assert_eq!(
        baseline.lines().take(7).collect::<Vec<_>>(),
        different.lines().take(7).collect::<Vec<_>>()
    );
    assert_eq!(baseline.lines().count(), different.lines().count());

    // Seeding into a database that already holds the dataset is refused.
    let error = failure(&fixture.run_on(&first, &["dev", "seed"]));
    assert!(error.contains("already holds"), "stderr was:\n{error}");
}

#[test]
fn triage_lists_the_sequences_of_the_demo_dataset() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    let stdout = report(&fixture.run_on(&db, &["triage"]));
    assert_eq!(
        stdout,
        "rank=1 root=FAH-60 head=FAH-60 members=1 remaining=2.0h\n\
         rank=2 root=KFF-310 head=KFF-310 members=1 remaining=4.0h\n\
         rank=3 root=LOG-30 head=LOG-30 members=1 remaining=4.0h\n\
         rank=4 root=GAZ-110 head=GAZ-110 members=1 remaining=3.0h\n\
         rank=5 root=REMY-6 head=REMY-6 members=1 remaining=3.0h\n\
         rank=6 root=GAZ-111 head=GAZ-111 members=1 remaining=2.0h\n\
         rank=7 root=KFF-311 head=KFF-311 members=1 remaining=2.0h\n\
         rank=8 root=LOG-31 head=LOG-31 members=1 remaining=2.0h\n\
         count=8\n"
    );
}

#[test]
fn place_moves_a_sequence_and_creates_the_bucket_path() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    // An existing bucket path, with its weight.
    let stdout = report(&fixture.run_on(
        &db,
        &[
            "place",
            "GAZ-110",
            "--bucket",
            "Clients/Primagaz",
            "--weight",
            "30",
        ],
    ));
    assert_eq!(
        stdout,
        "issue=GAZ-110\nroot=GAZ-110\nbucket=Clients/Primagaz\nweight=30\n"
    );

    // Placing any issue of a sequence places the sequence root.
    let stdout = report(&fixture.run_on(
        &db,
        &["place", "GAZ-102", "--bucket", "E2E", "--weight", "20"],
    ));
    assert_eq!(
        stdout,
        "issue=GAZ-102\nroot=GAZ-100\nbucket=E2E\nweight=20\n"
    );

    // Missing buckets are created along the path; the root stays available.
    let stdout =
        report(&fixture.run_on(&db, &["place", "KFF-311", "--bucket", "Deep/Nested/Path"]));
    assert_eq!(
        stdout,
        "issue=KFF-311\nroot=KFF-311\nbucket=Deep/Nested/Path\n"
    );

    // Placing the same sequence again just moves it (no duplicate bucket).
    let stdout =
        report(&fixture.run_on(&db, &["place", "KFF-311", "--bucket", "Deep/Nested/Path"]));
    assert_eq!(
        stdout,
        "issue=KFF-311\nroot=KFF-311\nbucket=Deep/Nested/Path\n"
    );

    // The triaged sequences are gone from triage (GAZ-110 and KFF-311 were
    // the only triaged roots among them; GAZ-100 was already placed).
    let stdout = report(&fixture.run_on(&db, &["triage"]));
    assert_eq!(fact(&stdout, "count"), Some("6"), "stdout was:\n{stdout}");
    assert!(!stdout.contains("GAZ-110"));
    assert!(!stdout.contains("KFF-311"));

    // The moved sequence shows up in the schedule under its new bucket.
    let stdout = report(&fixture.run_on(&db, &["schedule"]));
    assert!(
        stdout.contains("id=GAZ-103") && stdout.contains("bucket=E2E"),
        "stdout was:\n{stdout}"
    );
    assert!(
        stdout.contains("bucket=Deep/Nested/Path"),
        "stdout was:\n{stdout}"
    );
}

#[test]
fn place_rejects_what_it_cannot_do() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    let error = failure(&fixture.run_on(&db, &["place", "NOPE-1"]));
    assert!(
        error.contains("no issue with identifier NOPE-1"),
        "stderr was:\n{error}"
    );

    let error = failure(&fixture.run_on(&db, &["place", "KFF-311", "--weight", "5"]));
    assert!(
        error.contains("--weight needs --bucket"),
        "stderr was:\n{error}"
    );

    let error = failure(&fixture.run_on(
        &db,
        &[
            "place",
            "KFF-311",
            "--bucket",
            "out/of/range",
            "--weight",
            "1001",
        ],
    ));
    assert!(error.contains("1001"), "stderr was:\n{error}");

    // A rejected command writes nothing: the bucket path does not exist and
    // KFF-311 is still in triage.
    let buckets = bucket_names(&db);
    for created in ["out", "of", "range"] {
        assert!(
            !buckets.iter().any(|name| name == created),
            "the rejected command created the bucket {created:?}: {buckets:?}"
        );
    }
    let stdout = report(&fixture.run_on(&db, &["triage"]));
    assert_eq!(fact(&stdout, "count"), Some("8"), "stdout was:\n{stdout}");
}

#[test]
fn discard_removes_a_sequence_from_triage() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    let stdout = report(&fixture.run_on(&db, &["discard", "KFF-311"]));
    assert_eq!(stdout, "discarded=KFF-311\n");

    let stdout = report(&fixture.run_on(&db, &["triage"]));
    assert_eq!(fact(&stdout, "count"), Some("7"), "stdout was:\n{stdout}");
    assert!(!stdout.contains("KFF-311"));

    // Discarding a placed sequence is refused: it is not in triage.
    let error = failure(&fixture.run_on(&db, &["discard", "KFF-300"]));
    assert!(
        error.contains("KFF-300 is placed in a bucket"),
        "stderr was:\n{error}"
    );

    let error = failure(&fixture.run_on(&db, &["discard", "NOPE-1"]));
    assert!(
        error.contains("no issue with identifier NOPE-1"),
        "stderr was:\n{error}"
    );
}

#[test]
fn schedule_ranks_the_work_and_never_suggests_a_killed_bucket() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    let stdout = report(&fixture.run_on(&db, &["schedule"]));
    assert_eq!(fact(&stdout, "strategy"), Some("balanced"));

    let suggestions: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("rank="))
        .collect();
    assert!(suggestions.len() >= 10, "stdout was:\n{stdout}");
    assert_eq!(
        fact(&stdout, "count")
            .expect("count")
            .parse::<usize>()
            .expect("a number"),
        suggestions.len()
    );
    for (position, line) in suggestions.iter().enumerate() {
        assert!(
            line.starts_with(&format!("rank={} ", position + 1)),
            "line {position} was {line}"
        );
    }

    // `Someday` has weight 0: nothing from it may ever be suggested.
    assert!(!stdout.contains("Someday"));
    assert!(!stdout.contains("FAH-61"));

    // Every suggestion is a head of a placed sequence, with its reasons.
    assert!(stdout.contains("id=FAH-52") && stdout.contains("Hard deadline in"));
    assert!(stdout.contains("bucket=Clients/Food@Home"));
    assert!(stdout.contains("bucket=Internal/Kerfufoo"));
    assert!(stdout.contains("bucket=Root"));
    assert!(stdout.contains("id=LOG-22"));
}

#[test]
fn schedule_honours_the_strategy_and_the_limit() {
    let fixture = Fixture::new();
    let db = fixture.seeded();

    let stdout = report(&fixture.run_on(&db, &["schedule", "--limit", "3"]));
    assert_eq!(fact(&stdout, "count"), Some("3"));
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.starts_with("rank="))
            .count(),
        3
    );

    let stdout = report(&fixture.run_on(&db, &["schedule", "--strategy", "quick-wins"]));
    assert_eq!(fact(&stdout, "strategy"), Some("quick-wins"));
    assert!(stdout.contains("Quick win:"), "stdout was:\n{stdout}");

    let deadline = report(&fixture.run_on(&db, &["schedule", "--strategy", "deadline-first"]));
    assert_eq!(fact(&deadline, "strategy"), Some("deadline-first"));
    assert!(
        deadline
            .lines()
            .next()
            .expect("a line")
            .starts_with("rank=1 id=LOG-22"),
        "the overdue soft deadline goes first under deadline-first: {deadline}"
    );

    let priority = report(&fixture.run_on(&db, &["schedule", "--strategy", "priority-first"]));
    assert_eq!(fact(&priority, "strategy"), Some("priority-first"));

    // An unknown strategy is a usage error, not a silent fallback.
    let error = failure(&fixture.run_on(&db, &["schedule", "--strategy", "nope"]));
    assert!(
        error.contains("invalid value") || error.contains("possible values"),
        "stderr was:\n{error}"
    );
}
