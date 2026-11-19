//! The deterministic demo dataset (`docs/spec/09-testing.md` §Demo dataset).
//!
//! `autosched dev seed --db <path>` and the app's `--demo` flag write exactly
//! this workspace through the repositories of `autosched-db`: ~45 issues of
//! five teams, five nested work sequences, buckets with weights, placements,
//! discards, work history for the last three weeks on two machines and
//! estimates for the open tickets. Nothing here touches the network, and with
//! the same `--seed` the resulting database is byte-for-byte reproducible.
//!
//! The dataset is **data-driven**: [`workspace`] is the single table of issues
//! (state, priority, parent, deadline, estimate, work history, home bucket), so
//! a test can assert on the fixture and the e2e `FakeLinear` server can serve
//! the same workspace instead of duplicating it. Only the work-report
//! timestamps are generated, from [`StdRng::seed_from_u64`].
//!
//! "Now" is the fixed instant of spec 09 (`2026-10-27T10:00:00+01:00`): every
//! generated timestamp and deadline is relative to it, never to the wall clock.

use std::collections::HashMap;

use crate::jobs::JobId;
use anyhow::{Context as _, Result, bail};
use autosched_core::worklog::{
    EventKind, IntervalTuning, MarkerSource, Role, WORK_EVENT_VERSION, WorkEvent,
};
use autosched_db::Settings;
use autosched_db::repo::{
    self as repo, accounts, buckets, discards, estimates, issues, placements, relations, worklog,
};
use autosched_db::row::{EstimateRow, IssueRelationRow, IssueRow};
use autosched_db::settings::DEFAULT_LINEAR_BASE_URL;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone as _, Utc};
use rand::Rng as _;
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use sea_orm::DatabaseConnection;

/// The Linear user the demo workspace belongs to (spec 09: `me = user-me`).
pub const USER: &str = "user-me";

/// The Linear user of the issues that are context only.
pub const OTHER_USER: &str = "user-other";

/// The seed used when `--seed` is not given.
pub const DEFAULT_SEED: u64 = 42;

/// Display name of the demo user, as the Linear `viewer` query would return
/// it (spec 09: `me = user-me`).
const USER_NAME: &str = "Rémy";

/// The instant the demo dataset is built around (spec 09, `--demo`).
pub const NOW: &str = "2026-10-27T10:00:00+01:00";

/// Model version stamped on the demo estimates.
const ESTIMATE_MODEL: &str = "demo-demo-1";

/// The machines that produced the work reports (spec 09: two machines).
pub const MACHINES: [&str; 2] = ["zbook", "desktop"];

/// Days of work history before "now" (spec 09: the last 21 days).
const HISTORY_DAYS: i64 = 21;

/// Longest single work session, in hours.
const SESSION_HOURS: f64 = 2.5;

/// Cadence of the activity events inside a session. It must stay below the
/// 20-minute idle gap of [`IntervalTuning`], so a session derives exactly one
/// interval.
const ACTIVITY_MINUTES: i64 = 15;

/// First and last UTC hour a demo session may start at (08:00–16:00 UTC is
/// 09:00–17:00 in Madrid, inside the configured working week).
const FIRST_HOUR: u32 = 8;
const LAST_HOUR: u32 = 16;

/// The fixed "now" of the demo dataset.
pub fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(NOW)
        .expect("the demo instant is a valid RFC 3339 timestamp")
        .with_timezone(&Utc)
}

/// The local date of [`now`], the anchor of every demo deadline.
pub fn date() -> NaiveDate {
    now().with_timezone(&chrono_tz::Europe::Madrid).date_naive()
}

/// The settings the demo runs with: the defaults of
/// `docs/spec/00-overview.md` §Configuration plus this machine's name (a
/// library never reads the machine it runs on).
///
/// The demo's Linear account is a *row* [`seed`] writes, not a setting
/// (`docs/spec/13-multi-account.md`).
pub fn settings() -> Settings {
    let mut settings = Settings::default();
    settings.work_reports.machine_name = MACHINES[0].to_owned();
    settings
}

/// The name of the demo's Linear account.
pub const ACCOUNT_NAME: &str = "Demo workspace";

/// The name of the demo's Everhour account
/// (`docs/spec/13-multi-account.md`).
pub const EVERHOUR_ACCOUNT_NAME: &str = "Demo Everhour";

/// The row id of the demo's Everhour account (a fresh database, so it is the
/// first one).
pub const EVERHOUR_ACCOUNT_ID: i32 = 1;

/// The Everhour user the demo account's key belongs to, as `users/me` reports
/// it (spec 12 §2: the account's detected user).
pub const EVERHOUR_USER_ID: &str = "9001";

/// Display name of that user.
const EVERHOUR_USER_NAME: &str = "Rémy";

/// The workflow states of a demo team (`docs/spec/02-linear-sync.md`
/// §Mutations): `(slug, name, type, position)`, the states the `team` query of
/// a Linear workspace answers with.
///
/// Three `completed` states so the "Mark done" command is the **menu** the user
/// with several done-states needs, and two `canceled` ones.
const WORKFLOW_STATES: [(&str, &str, &str, f64); 10] = [
    ("triage", "Triage", "triage", 0.0),
    ("backlog", "Backlog", "backlog", 1.0),
    ("todo", "Todo", "unstarted", 2.0),
    ("in-progress", "In Progress", "started", 3.0),
    ("in-review", "In Review", "started", 4.0),
    ("done", "Done", "completed", 5.0),
    ("in-production", "In Production", "completed", 6.0),
    ("merged", "Merged", "completed", 7.0),
    ("canceled", "Canceled", "canceled", 8.0),
    ("duplicate", "Duplicate", "canceled", 9.0),
];

/// Every demo state, as `(slug, name, Linear type, position)`.
///
/// `docs/spec/02-linear-sync.md` §Mutations: the states are what the `team`
/// query of a workspace answers with. The e2e `FakeLinear` serves exactly this
/// table through that query (`docs/spec/10-e2e.md`: the fake **is** the demo
/// fixture), so a workspace synced from it holds what `--demo` seeds — the
/// three `completed` states included, which is what makes **Mark done** a menu.
pub fn workflow_states() -> &'static [(&'static str, &'static str, &'static str, f64)] {
    &WORKFLOW_STATES
}

/// The demo state a Linear `name` names, as [`workflow_states`] holds it.
pub fn state_named(name: &str) -> Option<(&'static str, &'static str, &'static str, f64)> {
    workflow_states()
        .iter()
        .copied()
        .find(|(_, state_name, _, _)| *state_name == name)
}

/// The Linear UUID of one state of a team: `<TEAM>-<slug>`, e.g. `KFF-done`.
pub fn state_id(team_key: &str, slug: &str) -> String {
    format!("{team_key}-{slug}")
}

/// The Linear UUID of one team of the demo workspace: `team-<KEY>`, the id the
/// cached workflow states and the e2e `FakeLinear` use (spec 02 §Mutations).
pub fn team_id(team_key: &str) -> String {
    format!("team-{team_key}")
}

/// The slug of the demo state a lifecycle is in (`Lifecycle::Completed` →
/// `done`).
fn state_slug(state: Lifecycle) -> &'static str {
    match state {
        Lifecycle::Triage => "triage",
        Lifecycle::Backlog => "backlog",
        Lifecycle::Unstarted => "todo",
        Lifecycle::Started => "in-progress",
        Lifecycle::InReview => "in-review",
        Lifecycle::Completed => "done",
        Lifecycle::Canceled => "canceled",
    }
}

/// The teams of the demo workspace: the team keys its issues use.
fn team_keys() -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = workspace()
        .iter()
        .map(|fixture| fixture.team_key())
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// The workflow states of the demo teams, as the sync would have cached them
/// (`setting["linear.<account id>.workflow_states"]`).
fn team_states() -> Vec<autosched_linear::TeamStates> {
    team_keys()
        .into_iter()
        .map(|key| autosched_linear::TeamStates {
            id: team_id(key),
            key: key.to_owned(),
            name: key.to_owned(),
            states: workflow_states()
                .iter()
                .map(
                    |(slug, name, state_type, position)| autosched_linear::WorkflowState {
                        id: state_id(key, slug),
                        name: (*name).to_owned(),
                        state_type: (*state_type).to_owned(),
                        position: *position,
                    },
                )
                .collect(),
        })
        .collect()
}

/// The demo tickets the Everhour account does **not** hold as tasks: their time
/// is reported as "not in Everhour" and posted nowhere (spec 11 §3 step 3).
///
/// They are tickets with real work behind them (a ticket with none would never
/// reach the export), so a screenshot of the preview shows the rule.
const NOT_IN_EVERHOUR: [&str; 3] = ["GAZ-120", "KFF-300", "FAH-70"];

/// The days of the demo's "last week" that already carry time in the Everhour
/// account, so the preview has days it will not touch
/// (`docs/spec/11-everhour-export.md` §3 step 2).
pub fn everhour_filled() -> [NaiveDate; 2] {
    let today = date();
    [today - Duration::days(6), today - Duration::days(4)]
}

/// The demo's Everhour account, as the tests, the screenshots and the e2e
/// harness see it: a `FakeEverhour` (spec 11 §4) that holds every demo ticket
/// as a Linear-imported task except [`NOT_IN_EVERHOUR`], with
/// [`everhour_filled`] already filled.
pub fn everhour() -> autosched_everhour::FakeEverhour {
    let tickets = workspace()
        .iter()
        .filter(|fixture| !NOT_IN_EVERHOUR.contains(&fixture.identifier))
        .map(|fixture| (fixture.identifier.to_owned(), issue_id(fixture.identifier)))
        .collect::<Vec<_>>();
    let fake = autosched_everhour::FakeEverhour::with_linear_tasks(tickets);
    for day in everhour_filled() {
        fake.add_time_already_there(EVERHOUR_USER_ID, "li:recorded-by-hand", day, 3600);
    }
    fake
}

/// The row id of the demo's Linear account: the database is fresh, so the
/// first account is `1`.
pub const ACCOUNT_ID: i32 = 1;

/// `organization.urlKey` of the demo workspace, as the `viewer` query reports
/// it (`docs/spec/12-application.md` §2: the account's detected workspace).
pub const WORKSPACE_URL_KEY: &str = "demo-workspace";

/// Linear UUID of the demo workspace.
const WORKSPACE_ID: &str = "workspace-demo";

// --------------------------------------------------------------- the table

/// The viewer of the demo workspace, as the Linear `viewer` query returns it.
pub fn viewer() -> autosched_linear::Viewer {
    autosched_linear::Viewer {
        id: USER.to_owned(),
        name: USER_NAME.to_owned(),
        organization: autosched_linear::Organization {
            id: WORKSPACE_ID.to_owned(),
            url_key: WORKSPACE_URL_KEY.to_owned(),
        },
    }
}

/// The lifecycle of a demo issue, as the `state_type` / `state_name` columns
/// of `docs/spec/01-data-model.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// Linear triage state.
    Triage,
    /// Backlog.
    Backlog,
    /// Todo.
    Unstarted,
    /// In progress.
    Started,
    /// In progress, but in a review state (spec 03: "in review" ⇒ done-ish).
    InReview,
    /// Done.
    Completed,
    /// Won't do.
    Canceled,
}

impl Lifecycle {
    /// The `state_type` column value.
    pub const fn state_type(self) -> &'static str {
        match self {
            Lifecycle::Triage => "triage",
            Lifecycle::Backlog => "backlog",
            Lifecycle::Unstarted => "unstarted",
            Lifecycle::Started => "started",
            Lifecycle::InReview => "started",
            Lifecycle::Completed => "completed",
            Lifecycle::Canceled => "canceled",
        }
    }

    /// The `state_name` column value.
    pub const fn state_name(self) -> &'static str {
        match self {
            Lifecycle::Triage => "Triage",
            Lifecycle::Backlog => "Backlog",
            Lifecycle::Unstarted => "Todo",
            Lifecycle::Started => "In Progress",
            Lifecycle::InReview => "In Review",
            Lifecycle::Completed => "Done",
            Lifecycle::Canceled => "Canceled",
        }
    }

    /// `true` when the issue is closed (spec 03 "Closed").
    pub const fn is_closed(self) -> bool {
        matches!(self, Lifecycle::Completed | Lifecycle::Canceled)
    }
}

/// Who a demo issue belongs to (spec 03 "Mine").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mine {
    /// Assigned to [`USER`].
    Assigned,
    /// Unassigned, created by [`USER`]: still mine, and actionable when a head.
    Created,
    /// Created by and assigned to somebody else: context only.
    Other,
}

impl Mine {
    /// `is_mine` of `docs/spec/01-data-model.md`.
    pub const fn is_mine(self) -> bool {
        matches!(self, Mine::Assigned | Mine::Created)
    }
}

/// Where a demo sequence lives (spec 04: the tree has an implicit root).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home {
    /// Not placed: the sequence waits in triage.
    Triage,
    /// Placed in the implicit root bucket of the tree.
    Root,
    /// Placed in a named bucket.
    Bucket(&'static str),
}

/// A deadline of a demo issue, relative to [`date`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Due {
    /// Days from the demo date (negative = already past).
    pub days: i64,
    /// Carries the `Hard Deadline` label.
    pub hard: bool,
}

/// One issue of the demo workspace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IssueFixture {
    /// e.g. `KFF-129`; the prefix is the team key.
    pub identifier: &'static str,
    /// Title.
    pub title: &'static str,
    /// Markdown description, when the issue has one.
    pub description: Option<&'static str>,
    /// The Linear project the issue belongs to, when it has one
    /// (spec 01 `issue.project_name`).
    pub project: Option<&'static str>,
    /// Lifecycle state.
    pub state: Lifecycle,
    /// Linear priority (`0` none … `4` low).
    pub priority: u8,
    /// Parent issue, for the nested sequences.
    pub parent: Option<&'static str>,
    /// Deadline, when the issue has one.
    pub due: Option<Due>,
    /// Who owns it.
    pub mine: Mine,
    /// Estimated remaining effort, when known (spec 09: most open issues).
    pub estimate_hours: Option<f64>,
    /// Hours of work history to generate (0 = never worked on).
    pub worked_hours: f64,
    /// Where the sequence rooted here lives. Only the root of a sequence is
    /// placed; the field is ignored on an issue that is no sequence root.
    pub home: Home,
    /// Reason of the discard, for the sequences that left triage that way.
    pub discarded: Option<&'static str>,
    /// Days before the demo instant the issue was closed; `None` uses the
    /// default of the fixture's state. Only meaningful on a closed issue.
    pub closed_days_ago: Option<i64>,
}

impl IssueFixture {
    /// A row with the demo defaults: unstarted, no priority, no parent, no
    /// deadline, assigned to [`USER`], no estimate and no work history.
    const fn new(identifier: &'static str, title: &'static str) -> Self {
        Self {
            identifier,
            title,
            description: None,
            project: None,
            state: Lifecycle::Unstarted,
            priority: 0,
            parent: None,
            due: None,
            mine: Mine::Assigned,
            estimate_hours: None,
            worked_hours: 0.0,
            home: Home::Triage,
            discarded: None,
            closed_days_ago: None,
        }
    }

    /// Lifecycle state.
    const fn state(mut self, state: Lifecycle) -> Self {
        self.state = state;
        self
    }

    /// Linear priority.
    const fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Parent issue.
    const fn child_of(mut self, parent: &'static str) -> Self {
        self.parent = Some(parent);
        self
    }

    /// Deadline `days` after the demo date; `hard` adds the label.
    const fn due_in(mut self, days: i64, hard: bool) -> Self {
        self.due = Some(Due { days, hard });
        self
    }

    /// Ownership.
    const fn owned_by(mut self, mine: Mine) -> Self {
        self.mine = mine;
        self
    }

    /// Estimated effort.
    const fn estimate(mut self, hours: f64) -> Self {
        self.estimate_hours = Some(hours);
        self
    }

    /// Hours of work history to generate.
    const fn worked(mut self, hours: f64) -> Self {
        self.worked_hours = hours;
        self
    }

    /// Home bucket of the sequence.
    const fn in_bucket(mut self, bucket: &'static str) -> Self {
        self.home = Home::Bucket(bucket);
        self
    }

    /// Places the sequence in the implicit root bucket.
    const fn at_root(mut self) -> Self {
        self.home = Home::Root;
        self
    }

    /// Leaves triage through a discard.
    const fn discarded(mut self, reason: &'static str) -> Self {
        self.discarded = Some(reason);
        self
    }

    /// Closes the issue `days` before the demo instant (spec 08: how long a
    /// closed ticket stays in the Work buckets tree). `None` keeps the
    /// fixture's default, months back.
    const fn closed_ago(mut self, days: i64) -> Self {
        self.closed_days_ago = Some(days);
        self
    }

    /// Markdown description.
    const fn about(mut self, description: &'static str) -> Self {
        self.description = Some(description);
        self
    }

    /// The Linear project the issue belongs to.
    const fn project(mut self, project: &'static str) -> Self {
        self.project = Some(project);
        self
    }

    /// The team key of the identifier (`KFF-129` → `KFF`).
    pub fn team_key(&self) -> &'static str {
        self.identifier
            .split_once('-')
            .map(|(team, _)| team)
            .unwrap_or(self.identifier)
    }

    /// `true` when the sequence is placed (in a bucket or at the root).
    pub fn is_placed(&self) -> bool {
        !matches!(self.home, Home::Triage)
    }
}

/// The demo workspace: every issue of the dataset, in table order.
///
/// The five nested sequences are `KFF-300` (depth 2), `GAZ-100` (depth 3),
/// `FAH-50` (depth 3), `LOG-20` (depth 3) and `REMY-20` (depth 2).
pub fn workspace() -> &'static [IssueFixture] {
    static WORKSPACE: &[IssueFixture] = &[
        // ---- Kerfufoo (internal search engine), placed in Internal/Kerfufoo
        IssueFixture::new("KFF-300", "Kerfufoo : moteur de recherche interne")
            .project("Kerfufoo")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(10.0)
            .worked(4.0)
            .in_bucket("Kerfufoo")
            .about(
                "Le moteur de recherche maison doit remplacer l'instance Elasticsearch \
                 de 2019. Le périmètre couvre l'indexation des documents partagés et \
                 la recherche par facettes.",
            ),
        IssueFixture::new("KFF-301", "Indexer les documents partagés")
            .child_of("KFF-300")
            .state(Lifecycle::Started)
            .priority(2)
            .due_in(10, false)
            .estimate(6.0)
            .about("Crawler les espaces partagés et pousser les documents dans l'index."),
        IssueFixture::new("KFF-302", "Recherche par facettes")
            .child_of("KFF-300")
            .state(Lifecycle::InReview)
            .priority(3)
            .estimate(5.0)
            .worked(1.0)
            .about("Filtres par équipe, projet, type de document et date."),
        IssueFixture::new("KFF-303", "Réindexation incrémentale")
            .child_of("KFF-300")
            .state(Lifecycle::Unstarted)
            .priority(3)
            .estimate(3.0)
            .worked(2.0),
        IssueFixture::new("KFF-304", "Spike : moteur vectoriel")
            .child_of("KFF-300")
            .state(Lifecycle::Canceled)
            .priority(0),
        IssueFixture::new("KFF-305", "Montée de version de la lib d'index")
            .state(Lifecycle::Started)
            .priority(2)
            .owned_by(Mine::Other)
            .about("Action de l'équipe plateforme : indispensable avant la mise en production."),
        IssueFixture::new("KFF-310", "L'export CSV sort un fichier vide")
            .project("Kerfufoo")
            .state(Lifecycle::Unstarted)
            .priority(1)
            .estimate(4.0)
            .about(
                "Quand aucun filtre n'est appliqué, `/export/csv` renvoie le bon nombre \
                 de lignes d'en-tête mais aucune donnée. Reproduit sur le dump de prod.",
            ),
        IssueFixture::new("KFF-311", "Erreur 500 sur /api/v1/search")
            .state(Lifecycle::Backlog)
            .priority(3)
            .about("Un timeout de l'index fait remonter une 500 au lieu d'un 503."),
        IssueFixture::new("KFF-320", "Vieux spike : Elasticsearch")
            .state(Lifecycle::Unstarted)
            .priority(4)
            .estimate(3.0)
            .discarded("Tranché en réunion : on ne garde pas Elasticsearch."),
        IssueFixture::new("KFF-321", "Doublon : ancien import Kerfufoo")
            .state(Lifecycle::Backlog)
            .priority(0)
            .estimate(2.0)
            .discarded("Doublon de KFF-301."),
        IssueFixture::new("KFF-290", "Migration Postgres 16")
            .project("Kerfufoo")
            .state(Lifecycle::Completed)
            .priority(3)
            .worked(6.0),
        // ---- Primagaz, placed in Clients/Primagaz
        IssueFixture::new("GAZ-100", "Primagaz : refonte de la facturation")
            .project("Primagaz")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(12.0)
            .worked(3.5)
            .in_bucket("Primagaz")
            .about(
                "La facturation Primagaz est encore générée par un script Perl. Objectif : \
                 un service de facturation testé, avec relèves de compteurs et contrôle \
                 manuel des factures atypiques.",
            ),
        IssueFixture::new("GAZ-101", "Migrer les relèves de compteurs")
            .child_of("GAZ-100")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(6.0)
            .worked(1.0),
        IssueFixture::new("GAZ-102", "Parser les fichiers CSV Primagaz")
            .child_of("GAZ-101")
            .state(Lifecycle::Unstarted)
            .priority(2)
            .estimate(5.0)
            .about("Les CSV arrivent en latin-1 avec des séparateurs `;` et des lignes vides."),
        IssueFixture::new("GAZ-103", "Écran de contrôle des factures")
            .child_of("GAZ-100")
            .state(Lifecycle::Started)
            .priority(3)
            .due_in(14, false)
            .estimate(4.0)
            .worked(1.0)
            .about("Validation manuelle des factures hors tolérance avant envoi."),
        IssueFixture::new("GAZ-104", "Reprise des anciens contrats")
            .child_of("GAZ-100")
            .state(Lifecycle::Started)
            .priority(3)
            .owned_by(Mine::Other),
        IssueFixture::new("GAZ-110", "TVA à 0 pour les clients espagnols")
            .project("Primagaz")
            .state(Lifecycle::Unstarted)
            .priority(2)
            .estimate(3.0)
            .about("Le taux doit dépendre du pays de livraison, pas du pays de facturation."),
        IssueFixture::new("GAZ-111", "Relances automatiques des impayés")
            .state(Lifecycle::Backlog)
            .priority(3)
            .about("Trois niveaux de relance, puis mise en demeure."),
        IssueFixture::new("GAZ-120", "Passerelle de paiement SEPA")
            .project("Primagaz")
            .state(Lifecycle::Completed)
            .priority(2)
            .worked(8.0),
        IssueFixture::new("GAZ-121", "Corriger l'arrondi des centimes")
            .state(Lifecycle::Completed)
            .priority(3)
            .worked(1.5),
        // ---- Food@Home, placed in Clients/Food@Home
        IssueFixture::new("FAH-50", "Food@Home : panier récurrent")
            .project("Food@Home")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(14.0)
            .worked(5.0)
            .in_bucket("Food@Home")
            .about(
                "Les clients commandent chaque semaine le même panier. Il faut un \
                 abonnement, la gestion des paiements refusés et une notification avant \
                 la coupure du service.",
            ),
        IssueFixture::new("FAH-51", "Abonnement hebdomadaire")
            .child_of("FAH-50")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(8.0)
            .worked(2.0),
        IssueFixture::new("FAH-52", "Stripe : gérer les échecs de paiement")
            .child_of("FAH-51")
            .state(Lifecycle::Unstarted)
            .priority(1)
            .due_in(3, true)
            .estimate(6.0)
            .about(
                "Engagement client : au 30 octobre, plus aucun prélèvement ne doit partir \
                 sans relance préalable. Les webhooks Stripe `invoice.payment_failed` \
                 doivent déclencher la séquence de relance.",
            ),
        IssueFixture::new("FAH-53", "Notifier les clients avant la coupure")
            .child_of("FAH-50")
            .state(Lifecycle::InReview)
            .priority(3)
            .estimate(3.0)
            .worked(1.0),
        IssueFixture::new("FAH-60", "Recette : le panier perd les options")
            .project("Food@Home")
            .state(Lifecycle::Unstarted)
            .priority(1)
            .estimate(2.0)
            .about("Après un changement d'adresse, les options du panier sont remises à zéro."),
        IssueFixture::new("FAH-61", "Cartes cadeaux")
            .state(Lifecycle::Unstarted)
            .priority(3)
            .estimate(3.0)
            .in_bucket("Someday"),
        IssueFixture::new("FAH-70", "Migration Stripe API v2")
            .state(Lifecycle::Completed)
            .priority(3)
            .worked(4.0),
        IssueFixture::new("FAH-71", "Bug : email de confirmation en double")
            .state(Lifecycle::Completed)
            .priority(2)
            .worked(2.5),
        // ---- Logistique, placed at the root of the tree
        IssueFixture::new("LOG-10", "Logistique (marché public)")
            .state(Lifecycle::Backlog)
            .priority(3)
            .owned_by(Mine::Other)
            .about("Appel d'offres de la région : contexte fourni par le client."),
        IssueFixture::new("LOG-20", "Refonte des étiquettes de colis")
            .project("Marché public")
            .child_of("LOG-10")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(9.0)
            .worked(3.0)
            .at_root()
            .about(
                "Les étiquettes sont éditées à la main dans Word. Il faut un générateur \
                 PDF, le support des formats A6 et l'impression par lot.",
            ),
        IssueFixture::new("LOG-21", "Générer les étiquettes en PDF")
            .child_of("LOG-20")
            .state(Lifecycle::Started)
            .priority(2)
            .estimate(6.0),
        IssueFixture::new("LOG-22", "Support du format A6")
            .child_of("LOG-21")
            .state(Lifecycle::Unstarted)
            .priority(3)
            .estimate(3.0),
        IssueFixture::new("LOG-23", "Impression par lot")
            .child_of("LOG-20")
            .state(Lifecycle::Started)
            .priority(2)
            .due_in(-3, false)
            .estimate(5.0)
            .worked(1.0)
            .about("Sélectionner plusieurs commandes et imprimer toutes les étiquettes d'affilée."),
        IssueFixture::new("LOG-24", "Étiquettes : polices ZPL")
            .child_of("LOG-20")
            .state(Lifecycle::Unstarted)
            .priority(4)
            .estimate(2.0),
        IssueFixture::new("LOG-30", "Suivi : transporteur GLS")
            .project("Marché public")
            .state(Lifecycle::Unstarted)
            .priority(2)
            .estimate(4.0)
            .about("Les numéros de suivi GLS ne sont pas exposés dans l'écran de commande."),
        IssueFixture::new("LOG-31", "Ajouter la mention « fragile »")
            .state(Lifecycle::Unstarted)
            .priority(0)
            .owned_by(Mine::Created),
        IssueFixture::new("LOG-32", "Améliorer l'écran de suivi")
            .state(Lifecycle::Unstarted)
            .priority(3)
            .estimate(5.0)
            .at_root()
            .about("Regrouper les statuts et afficher le transporteur par commande."),
        IssueFixture::new("LOG-40", "Correctif : encodage des adresses")
            .state(Lifecycle::Completed)
            .priority(2)
            .worked(3.0)
            // The sequence stays in the tree's placement table but has been
            // done for long enough to leave it (spec 08 §Work buckets).
            .at_root()
            .closed_ago(30),
        IssueFixture::new("LOG-41", "Nettoyer les anciennes étiquettes")
            .state(Lifecycle::Completed)
            .priority(4)
            .worked(1.0),
        // ---- Site perso
        IssueFixture::new("REMY-5", "Site perso : refonte du portfolio")
            .state(Lifecycle::Started)
            .priority(3)
            .estimate(8.0)
            .worked(2.0)
            .at_root()
            .about("Nouvelle maquette, pages projets et formulaire de contact."),
        IssueFixture::new("REMY-6", "Portfolio : page projets")
            .project("Portfolio")
            .state(Lifecycle::Unstarted)
            .priority(3)
            .estimate(3.0),
        IssueFixture::new("REMY-7", "Portfolio : maquette Figma")
            .child_of("REMY-22")
            .state(Lifecycle::Completed)
            .priority(3)
            .worked(1.0)
            // Done three days ago: it would show on its own, but its hidden
            // parent takes it out with its subtree (spec 08 §Work buckets).
            .closed_ago(3),
        IssueFixture::new("REMY-20", "Newsletter perso")
            .state(Lifecycle::Started)
            .priority(4)
            .estimate(4.0)
            .at_root(),
        IssueFixture::new("REMY-21", "Newsletter : inscription")
            .child_of("REMY-20")
            .state(Lifecycle::Completed)
            .priority(4)
            .worked(1.5)
            // Done two days ago: still shown in the sequence's inspector.
            .closed_ago(2),
        IssueFixture::new("REMY-22", "Blog : migration des articles")
            .child_of("REMY-20")
            .project("Portfolio")
            .state(Lifecycle::Completed)
            .priority(3)
            .worked(5.0)
            // Done months ago: it and its subtree have left the tree.
            .closed_ago(60),
    ];
    WORKSPACE
}

/// A bucket of the demo tree (spec 09 §Buckets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketFixture {
    /// Parent bucket name; `None` = top level.
    pub parent: Option<&'static str>,
    /// Name.
    pub name: &'static str,
    /// Weight in `[0, 1000]`; `0` kills the bucket.
    pub weight: i32,
}

/// The demo bucket tree, parents before children.
pub fn bucket_tree() -> &'static [BucketFixture] {
    static BUCKETS: &[BucketFixture] = &[
        BucketFixture {
            parent: None,
            name: "Clients",
            weight: 20,
        },
        BucketFixture {
            parent: Some("Clients"),
            name: "Primagaz",
            weight: 10,
        },
        BucketFixture {
            parent: Some("Clients"),
            name: "Food@Home",
            weight: 10,
        },
        BucketFixture {
            parent: None,
            name: "Internal",
            weight: 10,
        },
        BucketFixture {
            parent: Some("Internal"),
            name: "Kerfufoo",
            weight: 15,
        },
        BucketFixture {
            parent: None,
            name: "Someday",
            weight: 0,
        },
    ];
    BUCKETS
}

/// The `blocks` relations of the demo workspace, as `(blocker, blocked)`.
///
/// `KFF-305` is in progress, so `GAZ-102` is blocked; `LOG-40` is done, so
/// `LOG-23` is already unblocked (spec 09: one active and one resolved).
pub fn blockers() -> &'static [(&'static str, &'static str)] {
    static BLOCKERS: &[(&str, &str)] = &[("KFF-305", "GAZ-102"), ("LOG-40", "LOG-23")];
    BLOCKERS
}

/// The Linear-shaped row id of a demo issue (`docs/spec/01-data-model.md`).
///
/// Deterministic and stable whatever the order of [`workspace`]: FNV-1a of
/// `<kind>:<key>`, rendered as a UUID.
pub fn row_id(kind: &str, key: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in kind.bytes().chain(b":".iter().copied()).chain(key.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!(
        "00000000-0000-4000-8000-{:012x}",
        hash & 0x0000_ffff_ffff_ffff
    )
}

/// The row id of an issue: `row_id("issue", "KFF-129")`.
pub fn issue_id(identifier: &str) -> String {
    row_id("issue", identifier)
}

/// What a [`seed`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Issue rows.
    pub issues: usize,
    /// `blocks` relations.
    pub relations: usize,
    /// Buckets.
    pub buckets: usize,
    /// Placements.
    pub placements: usize,
    /// Discards.
    pub discards: usize,
    /// Estimate rows.
    pub estimates: usize,
    /// Work-report events.
    pub work_events: usize,
    /// Derived work intervals.
    pub work_intervals: usize,
    /// Recorded job runs (the Activity page of spec 12 §3).
    pub job_runs: usize,
    /// Recorded log lines.
    pub log_lines: usize,
}

impl Summary {
    /// One `key=value` line per count, in field order, for the CLI.
    pub fn lines(&self) -> Vec<String> {
        vec![
            format!("issues={}", self.issues),
            format!("relations={}", self.relations),
            format!("buckets={}", self.buckets),
            format!("placements={}", self.placements),
            format!("discards={}", self.discards),
            format!("estimates={}", self.estimates),
            format!("work_events={}", self.work_events),
            format!("work_intervals={}", self.work_intervals),
            format!("job_runs={}", self.job_runs),
            format!("log_lines={}", self.log_lines),
        ]
    }
}

/// The runs and log lines the demo dataset holds: a day of the application's
/// own history (spec 12 §3), stamped around the demo's `now`.
///
/// Returns `(runs, log lines)`.
async fn seed_activity(db: &DatabaseConnection, now: DateTime<Utc>) -> Result<(usize, usize)> {
    use autosched_db::repo::logs::Level;
    use chrono::TimeDelta;

    let account = JobId::LinearSync {
        account_id: ACCOUNT_ID,
    };
    let sync =
        repo::jobs::start(db, &account.key(), "schedule", now - TimeDelta::minutes(6)).await?;
    repo::jobs::finish_ok(
        db,
        sync,
        now - TimeDelta::minutes(5),
        Some(r#"{"text":"synced 42 issues, 6 relations","issues":42,"relations":6}"#),
    )
    .await?;

    let reports = repo::jobs::start(
        db,
        &JobId::WorkReports.key(),
        "schedule",
        now - TimeDelta::minutes(3),
    )
    .await?;
    repo::jobs::finish_ok(
        db,
        reports,
        now - TimeDelta::minutes(2),
        Some(
            r#"{"text":"ingested 120 events from 2 machines","events":120,"machines":2,"invalid":0,"remote_failures":0}"#,
        ),
    )
    .await?;

    let estimates = repo::jobs::start(
        db,
        &JobId::Estimates.key(),
        "schedule",
        now - TimeDelta::minutes(2),
    )
    .await?;
    repo::jobs::finish_ok(
        db,
        estimates,
        now - TimeDelta::minutes(1),
        Some(
            r#"{"text":"estimated 28 issues (6 calls, 22 cached), model knn","chat_calls":4,"chat_calls_cached":24,"embedding_calls":2,"embeddings_cached":6,"predicted":28,"predictions_cached":0,"trained":false,"n_samples":32,"model_version":"demo","method":"knn","mae_ln":0.42,"median_ape":0.31}"#,
        ),
    )
    .await?;

    let backup = repo::jobs::start(
        db,
        &JobId::Backup.key(),
        "schedule",
        now - TimeDelta::seconds(40),
    )
    .await?;
    repo::jobs::finish_ok(
        db,
        backup,
        now - TimeDelta::seconds(39),
        Some(r#"{"text":"shipped generation 20261027T085500-1a2b3c4d","generation":"20261027T085500-1a2b3c4d"}"#),
    )
    .await?;

    // One failure the user has to act on, with the hint of spec 12 §4, and the
    // log lines of the runs around it.
    let failed =
        repo::jobs::start(db, &account.key(), "manual", now - TimeDelta::minutes(31)).await?;
    repo::jobs::finish_error(
        db,
        failed,
        now - TimeDelta::minutes(30),
        "Linear sync of Primagaz\ncaused by: linear api http 401: {\"errors\":[{\"message\":\"Unauthorized\"}]}",
        Some(r#"{"hint":"Linear refused the API key: check it in Settings › Linear."}"#),
    )
    .await?;

    // The history import of `docs/spec/05-work-reports.md` §4, six hours after
    // the last report ingestion: the Work reports section says when it ran.
    let imported = repo::jobs::start(
        db,
        &JobId::HistoryImport.key(),
        "manual",
        now - TimeDelta::hours(6),
    )
    .await?;
    repo::jobs::finish_ok(
        db,
        imported,
        now - TimeDelta::hours(6) + TimeDelta::seconds(12),
        Some(
            r#"{"text":"backfilled 4312 messages → 356 markers into 24 files on 2 of 2 machines, replaced 118 events, then ingested 120 events from 2 machines","messages":4312,"markers":356,"top_tickets":[["KFF-129",42],["FAH-84",31]],"events":120,"machines":2,"replaced_events":118}"#,
        ),
    )
    .await?;

    let lines = [
        (
            sync,
            Level::Info,
            "autosched_app::jobs",
            "the run finished summary=synced 42 issues, 6 relations",
        ),
        (
            reports,
            Level::Info,
            "autosched_worklog",
            "ingested the work reports files=4 invalid=0",
        ),
        (
            estimates,
            Level::Info,
            "autosched_estimate",
            "the run finished summary=estimated 28 issues",
        ),
        (
            backup,
            Level::Info,
            "autosched_replicate",
            "shipped the snapshot of generation 20261027T085500-1a2b3c4d",
        ),
        (
            failed,
            Level::Warn,
            "autosched_linear",
            "linear answered 401 Unauthorized",
        ),
    ];
    let entries: Vec<_> = lines
        .into_iter()
        .enumerate()
        .map(|(index, (run, level, target, message))| {
            autosched_db::repo::logs::NewEntry::new(
                now - TimeDelta::minutes(6) + TimeDelta::seconds(index as i64),
                level,
                target,
                message,
                Some(run),
            )
        })
        .collect();
    // A line no run emitted, so the log's own filter has something to show.
    let mut entries = entries;
    entries.push(autosched_db::repo::logs::NewEntry::new(
        now - TimeDelta::seconds(10),
        Level::Info,
        "autosched_app",
        "the window opened",
        None,
    ));
    let log_lines = repo::logs::insert(db, &entries).await? as usize;

    Ok((5, log_lines))
}

// ----------------------------------------------------------------- seeding

/// Write the demo dataset into `db` and return what was written.
///
/// The database must be empty: seeding into a database that already holds
/// issues would mix two datasets (and duplicate the bucket tree), so this is
/// an error instead. `seed` drives the generated work-report timestamps only;
/// everything else comes from [`workspace`].
pub async fn seed(db: &DatabaseConnection, seed: u64) -> Result<Summary> {
    let existing = issues::list(db).await?;
    if !existing.is_empty() {
        bail!(
            "the database already holds {} issues: seed a fresh database instead",
            existing.len()
        );
    }

    let now = self::now();
    // The workspace the fixtures come from (`docs/spec/13-multi-account.md`):
    // one account, with the viewer the `viewer` query would report.
    let account = accounts::create_linear(db, ACCOUNT_NAME, DEFAULT_LINEAR_BASE_URL, now).await?;
    accounts::set_linear_viewer(db, account.id, USER, USER_NAME).await?;
    accounts::set_linear_workspace(db, account.id, WORKSPACE_ID, WORKSPACE_URL_KEY).await?;
    // The viewer a sync stores, so the account's own write (spec 02 §Mutations)
    // does not have to ask Linear who its user is first.
    repo::settings::set(db, &autosched_linear::viewer_key(account.id), &viewer()).await?;

    // The Everhour account the export posts to (spec 13): its key belongs to
    // the composition root, which is where a secret lives (spec 12 §2).
    let everhour = accounts::create_everhour(
        db,
        EVERHOUR_ACCOUNT_NAME,
        autosched_db::settings::DEFAULT_EVERHOUR_BASE_URL,
        now,
    )
    .await?;
    accounts::set_everhour_user(db, everhour.id, EVERHOUR_USER_ID, EVERHOUR_USER_NAME).await?;

    let rows = issue_rows(account.id)?;
    issues::upsert_many(db, &rows).await?;
    // The workflow states of the workspace's teams, as the sync caches them:
    // the "Mark done" / "Mark canceled" commands are offered from them
    // (spec 02 §Mutations).
    autosched_db::repo::settings::set(
        db,
        &autosched_linear::workflow_states_key(account.id),
        &team_states(),
    )
    .await?;

    let relation_rows: Vec<IssueRelationRow> = blockers()
        .iter()
        .map(|(blocker, blocked)| {
            Ok(IssueRelationRow {
                id: row_id("relation", &format!("{blocker}->{blocked}")),
                issue_id: issue_id(blocker),
                related_issue_id: issue_id(blocked),
                relation_type: relations::BLOCKS.to_owned(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    relations::upsert_many(db, &relation_rows).await?;

    let mut bucket_ids: HashMap<&str, i32> = HashMap::with_capacity(bucket_tree().len());
    for bucket in bucket_tree() {
        let parent_id = match bucket.parent {
            Some(parent) => Some(*bucket_ids.get(parent).with_context(|| {
                format!("bucket {} must come after its parent {parent}", bucket.name)
            })?),
            None => None,
        };
        let row = buckets::create(db, parent_id, bucket.name, now).await?;
        if row.weight != bucket.weight {
            buckets::set_weight(db, row.id, bucket.weight, now).await?;
        }
        bucket_ids.insert(bucket.name, row.id);
    }

    let mut placements = 0;
    for fixture in workspace() {
        let bucket_id = match fixture.home {
            Home::Triage => continue,
            Home::Root => None,
            Home::Bucket(bucket) => Some(*bucket_ids.get(bucket).with_context(|| {
                format!(
                    "issue {} is placed in unknown bucket {bucket}",
                    fixture.identifier
                )
            })?),
        };
        placements::append(db, &issue_id(fixture.identifier), bucket_id, now).await?;
        placements += 1;
    }

    let mut discards_written = 0;
    for fixture in workspace()
        .iter()
        .filter(|fixture| fixture.discarded.is_some())
    {
        discards::discard(db, &issue_id(fixture.identifier), fixture.discarded, now).await?;
        discards_written += 1;
    }

    let estimate_rows: Vec<EstimateRow> = workspace()
        .iter()
        .filter_map(|fixture| fixture.estimate_hours.map(|hours| (fixture, hours)))
        .map(|(fixture, hours)| EstimateRow {
            // The demo predictions are stand-ins: no extraction key, so the
            // pipeline recomputes them on its first run (spec 06 §0).
            content_hash: String::new(),
            issue_id: issue_id(fixture.identifier),
            hours,
            p10: hours * 0.6,
            p90: hours * 1.6,
            model_version: ESTIMATE_MODEL.to_owned(),
            method: "prior".to_owned(),
            created_at: now,
        })
        .collect();
    estimates::upsert_estimates(db, &estimate_rows).await?;

    let events = work_events(seed);
    worklog::insert_events(db, &events).await?;
    let recomputed =
        autosched_worklog::recompute_intervals(db, IntervalTuning::default(), now).await?;

    // What the application did while it ran (spec 12 §3): the Activity page is
    // part of the demo dataset, so the page a screenshot shows is the page the
    // app records — only its timestamps come from `now`.
    let (job_runs, log_lines) = seed_activity(db, now).await?;

    Ok(Summary {
        issues: rows.len(),
        relations: relation_rows.len(),
        buckets: bucket_tree().len(),
        placements,
        discards: discards_written,
        estimates: estimate_rows.len(),
        work_events: events.len(),
        work_intervals: recomputed.intervals,
        job_runs,
        log_lines,
    })
}

/// The `issue` rows of the demo workspace, as [`seed`] writes them, for
/// `account_id` and the demo's fixed "now".
///
/// The table of [`workspace`] is the single source of the fixture: the seeder
/// writes these rows, and the e2e `FakeLinear` server (`docs/spec/10-e2e.md`)
/// serves the same workspace over GraphQL instead of holding a second copy of
/// it. The order is the order of [`workspace`].
pub fn issue_rows(account_id: i32) -> Result<Vec<IssueRow>> {
    let now = self::now();
    workspace()
        .iter()
        .enumerate()
        .map(|(index, fixture)| issue_row(index, fixture, account_id, now))
        .collect()
}

/// One `issue` row of a fixture (`docs/spec/01-data-model.md`); `index` is the
/// fixture's position in [`workspace`], the anchor of its creation timestamp.
fn issue_row(
    index: usize,
    fixture: &IssueFixture,
    account_id: i32,
    synced_at: DateTime<Utc>,
) -> Result<IssueRow> {
    let number: f64 = fixture
        .identifier
        .split_once('-')
        .and_then(|(_, number)| number.parse().ok())
        .with_context(|| {
            format!(
                "issue identifier {} is not <TEAM>-<number>",
                fixture.identifier
            )
        })?;

    let (assignee_id, creator_id) = match fixture.mine {
        Mine::Assigned => (Some(USER.to_owned()), Some(USER.to_owned())),
        Mine::Created => (None, Some(USER.to_owned())),
        Mine::Other => (Some(OTHER_USER.to_owned()), Some(OTHER_USER.to_owned())),
    };
    let labels: Vec<&str> = match fixture.due {
        Some(Due { hard: true, .. }) => vec!["Hard Deadline"],
        _ => Vec::new(),
    };

    // Issues are created over the ~4 months before the demo instant, in table
    // order, so "recently created" is meaningful for triage ordering.
    let created_at = synced_at - Duration::days(200) + Duration::days(index as i64 * 3);
    let started_at = matches!(
        fixture.state,
        Lifecycle::Started | Lifecycle::InReview | Lifecycle::Completed
    )
    .then(|| created_at + Duration::days(2));
    let closed_at = fixture
        .closed_days_ago
        .map(|days| synced_at - Duration::days(days));
    let completed_at = (fixture.state == Lifecycle::Completed)
        .then(|| closed_at.unwrap_or(created_at + Duration::days(9)));
    let canceled_at = (fixture.state == Lifecycle::Canceled)
        .then(|| closed_at.unwrap_or(created_at + Duration::days(4)));

    Ok(IssueRow {
        id: issue_id(fixture.identifier),
        identifier: fixture.identifier.to_owned(),
        title: fixture.title.to_owned(),
        description: fixture.description.map(str::to_owned),
        url: format!("https://linear.app/autosched/issue/{}", fixture.identifier),
        team_key: fixture.team_key().to_owned(),
        project_name: fixture.project.map(str::to_owned),
        state_name: fixture.state.state_name().to_owned(),
        state_id: Some(state_id(fixture.team_key(), state_slug(fixture.state))),
        state_type: fixture.state.state_type().to_owned(),
        priority: i32::from(fixture.priority),
        linear_estimate: None,
        due_date: fixture.due.map(|due| date() + Duration::days(due.days)),
        labels_json: serde_json::to_string(&labels)?,
        parent_id: fixture.parent.map(issue_id),
        sort_order: number,
        sub_issue_sort_order: None,
        creator_id,
        assignee_id,
        created_at,
        updated_at: created_at,
        started_at,
        completed_at,
        canceled_at,
        archived_at: None,
        is_mine: fixture.mine.is_mine(),
        account_id: Some(account_id),
        raw_json: "{}".to_owned(),
        synced_at,
    })
}

/// The work-report events of the demo history: each issue with
/// [`IssueFixture::worked_hours`] gets sessions of at most [`SESSION_HOURS`]
/// spread over the last [`HISTORY_DAYS`] days, on the two [`MACHINES`].
///
/// Only the session start times are random (from `seed`); a session is then a
/// regular cadence of activity events with one marker, which derives exactly
/// one work interval (`docs/spec/05-work-reports.md` §6).
fn work_events(seed: u64) -> Vec<WorkEvent> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut events = Vec::new();

    for (index, fixture) in workspace().iter().enumerate() {
        if fixture.worked_hours <= 0.0 {
            continue;
        }
        let sessions = (fixture.worked_hours / SESSION_HOURS).ceil().max(1.0) as usize;
        let per_session = fixture.worked_hours / sessions as f64;

        for session in 0..sessions {
            let machine = MACHINES[(index + session) % MACHINES.len()];
            let days_ago = rng.random_range(1..=HISTORY_DAYS);
            let hour = rng.random_range(FIRST_HOUR..LAST_HOUR);
            let minute = rng.random_range(0..4) * 15;
            let start = session_start(days_ago, hour, minute);
            let session_id = format!("ses_demo_{index}_{session}");

            events.extend(session_events(
                machine,
                &session_id,
                fixture,
                start,
                per_session,
            ));
        }
    }

    events.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
    events
}

/// The UTC instant of a session `days_ago` days before the demo instant.
fn session_start(days_ago: i64, hour: u32, minute: u32) -> DateTime<Utc> {
    let day = now() - Duration::days(days_ago);
    let time = NaiveTime::from_hms_opt(hour, minute, 0).expect("a valid demo session time");
    Utc.from_utc_datetime(&day.date_naive().and_time(time))
}

/// The events of one work session: a marker plus user/assistant activity
/// every [`ACTIVITY_MINUTES`] for `hours`.
fn session_events(
    machine: &str,
    session_id: &str,
    fixture: &IssueFixture,
    start: DateTime<Utc>,
    hours: f64,
) -> Vec<WorkEvent> {
    let directory = format!("/home/remys/dev/{}", fixture.team_key().to_lowercase());
    let points = (hours * 60.0 / ACTIVITY_MINUTES as f64).ceil().max(1.0) as i64 + 1;

    (0..points)
        .flat_map(|point| {
            let ts = start + Duration::minutes(point * ACTIVITY_MINUTES);
            let role = if point % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            };
            let message_id = format!("msg-{session_id}-{point}");

            let mut events = vec![WorkEvent {
                v: WORK_EVENT_VERSION,
                id: format!("{session_id}-{point}"),
                kind: EventKind::Activity,
                ts,
                machine: machine.to_owned(),
                session_id: session_id.to_owned(),
                parent_session_id: None,
                directory: Some(directory.clone()),
                role: Some(role),
                message_id: Some(message_id.clone()),
                ticket: None,
                source: None,
                confidence: None,
                evidence: None,
            }];

            if point == 0 {
                events.push(WorkEvent {
                    v: WORK_EVENT_VERSION,
                    id: format!("{session_id}-marker"),
                    kind: EventKind::Marker,
                    ts,
                    machine: machine.to_owned(),
                    session_id: session_id.to_owned(),
                    parent_session_id: None,
                    directory: Some(directory.clone()),
                    role: None,
                    message_id: Some(message_id),
                    ticket: Some(fixture.identifier.to_owned()),
                    source: Some(MarkerSource::UserIntent),
                    confidence: Some(0.8),
                    evidence: Some(fixture.title.chars().take(80).collect()),
                });
            }

            events
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use autosched_core::issue::GraphConfig;
    use autosched_core::sequence;
    use std::collections::HashSet;

    fn fixtures() -> &'static [IssueFixture] {
        workspace()
    }

    /// `true` when the fixture survives every triage filter of spec 03: mine,
    /// not closed, not placed, not discarded, and its own sequence root.
    fn is_triage_root(fixture: &IssueFixture) -> bool {
        if !fixture.mine.is_mine()
            || fixture.state.is_closed()
            || fixture.is_placed()
            || fixture.discarded.is_some()
        {
            return false;
        }
        match fixture.parent {
            None => true,
            // An ancestor that is mine takes over the sequence root.
            Some(parent) => !fixtures()
                .iter()
                .any(|candidate| candidate.identifier == parent && candidate.mine.is_mine()),
        }
    }

    #[test]
    fn the_workspace_matches_the_spec_shape() {
        assert_eq!(fixtures().len(), 45, "spec 09: ~45 issues");

        let mut teams: Vec<&str> = fixtures().iter().map(IssueFixture::team_key).collect();
        teams.sort_unstable();
        teams.dedup();
        assert_eq!(teams, ["FAH", "GAZ", "KFF", "LOG", "REMY"]);

        let triage = fixtures()
            .iter()
            .filter(|fixture| is_triage_root(fixture))
            .count();
        assert_eq!(triage, 8, "spec 09: ~8 issues left in triage");
        assert_eq!(
            fixtures()
                .iter()
                .filter(|fixture| fixture.discarded.is_some())
                .count(),
            2
        );
        assert_eq!(bucket_tree().len(), 6);
        assert_eq!(
            fixtures().iter().filter(|f| f.is_placed()).count(),
            9,
            "placements, the old done sequence included (spec 08)"
        );
        // One placed sequence has been done for months: it stays placed but
        // leaves the tree (spec 08 §Work buckets). A sub-issue done two days
        // ago (REMY-21) is still inside a live sequence.
        assert_eq!(
            fixtures()
                .iter()
                .filter(|f| f.is_placed() && f.state.is_closed())
                .map(|f| f.identifier)
                .collect::<Vec<_>>(),
            ["LOG-40"]
        );
        assert_eq!(
            fixtures()
                .iter()
                .filter(|f| f.parent == Some("REMY-20"))
                .map(|f| (f.identifier, f.closed_days_ago))
                .collect::<Vec<_>>(),
            [("REMY-21", Some(2)), ("REMY-22", Some(60))]
        );
        assert_eq!(blockers().len(), 2);
        assert!(
            fixtures()
                .iter()
                .any(|fixture| fixture.state == Lifecycle::InReview),
            "spec 09: states include In Review"
        );

        let hard: Vec<&str> = fixtures()
            .iter()
            .filter(|fixture| matches!(fixture.due, Some(Due { hard: true, .. })))
            .map(|fixture| fixture.identifier)
            .collect();
        assert_eq!(hard, ["FAH-52"], "spec 09: one hard deadline");
        let overdue: Vec<&str> = fixtures()
            .iter()
            .filter(|fixture| fixture.due.is_some_and(|due| due.days < 0))
            .map(|fixture| fixture.identifier)
            .collect();
        assert_eq!(overdue, ["LOG-23"], "spec 09: one overdue soft deadline");
    }

    #[test]
    fn row_ids_are_unique_and_stable() {
        let ids: HashSet<String> = fixtures()
            .iter()
            .map(|fixture| issue_id(fixture.identifier))
            .collect();
        assert_eq!(ids.len(), fixtures().len(), "row ids must be unique");
        assert_eq!(issue_id("KFF-310"), issue_id("KFF-310"));
        assert_ne!(issue_id("KFF-310"), issue_id("KFF-311"));
        assert_eq!(issue_id("GAZ-100").len(), 36);
    }

    #[test]
    fn every_parent_and_bucket_reference_resolves() {
        let identifiers: HashSet<&str> = fixtures()
            .iter()
            .map(|fixture| fixture.identifier)
            .collect();
        let buckets: HashSet<&str> = bucket_tree().iter().map(|bucket| bucket.name).collect();

        for fixture in fixtures() {
            if let Some(parent) = fixture.parent {
                assert!(
                    identifiers.contains(parent),
                    "{} has unknown parent {parent}",
                    fixture.identifier
                );
            }
            if let Home::Bucket(bucket) = fixture.home {
                assert!(
                    buckets.contains(bucket),
                    "{} is placed in unknown bucket {bucket}",
                    fixture.identifier
                );
            }
            assert!(
                !(fixture.is_placed() && fixture.discarded.is_some()),
                "{} is both placed and discarded",
                fixture.identifier
            );
            if fixture.state.is_closed() {
                assert!(
                    fixture.due.is_none(),
                    "{} is closed but has a deadline",
                    fixture.identifier
                );
            } else {
                assert!(
                    fixture.closed_days_ago.is_none(),
                    "{} is open but carries a close date",
                    fixture.identifier
                );
            }
        }
        for (blocker, blocked) in blockers() {
            assert!(identifiers.contains(blocker) && identifiers.contains(blocked));
        }
    }

    #[test]
    fn the_open_leaves_are_estimated() {
        // Spec 09: estimates for most open issues. Three open tickets have
        // none, so the default estimate of `autosched-core` is exercised too.
        let without: Vec<&str> = fixtures()
            .iter()
            .filter(|fixture| {
                !fixture.state.is_closed()
                    && fixture.mine.is_mine()
                    && fixture.estimate_hours.is_none()
            })
            .map(|fixture| fixture.identifier)
            .collect();
        assert_eq!(without, ["KFF-311", "GAZ-111", "LOG-31"]);
    }

    #[test]
    fn the_work_history_spans_two_machines_and_three_weeks() {
        let events = work_events(DEFAULT_SEED);
        let machines: HashSet<&str> = events.iter().map(|event| event.machine.as_str()).collect();
        assert_eq!(machines.len(), 2);

        let newest = events.iter().map(|event| event.ts).max().expect("events");
        let oldest = events.iter().map(|event| event.ts).min().expect("events");
        assert!(newest < now(), "the history is in the past");
        assert!(
            oldest > now() - Duration::days(HISTORY_DAYS + 1),
            "the history starts within the last {HISTORY_DAYS} days"
        );
        assert!(
            events.iter().any(|event| event.kind == EventKind::Marker),
            "every session is attributed to its ticket by a marker"
        );
    }

    async fn seeded(seed_value: u64) -> (DatabaseConnection, Summary) {
        let db = autosched_db::testing::memory_db().await;
        let summary = seed(&db, seed_value).await.expect("seed");
        (db, summary)
    }

    #[tokio::test]
    async fn seed_writes_the_whole_dataset() {
        let (db, summary) = seeded(DEFAULT_SEED).await;
        assert_eq!(summary.issues, 45);
        assert_eq!(summary.relations, 2);
        assert_eq!(summary.buckets, 6);
        assert_eq!(summary.placements, 9);
        assert_eq!(summary.discards, 2);
        assert_eq!(summary.estimates, 28, "estimates for most open issues");
        assert!(summary.work_events > 100);
        assert!(summary.work_intervals >= 20);
        assert_eq!(summary.job_runs, 5, "the Activity page has a history");
        assert!(summary.log_lines >= 5);

        assert_eq!(
            autosched_db::repo::issues::list(&db)
                .await
                .expect("issues")
                .len(),
            45
        );
        assert_eq!(
            autosched_db::repo::buckets::list(&db)
                .await
                .expect("buckets")
                .len(),
            6
        );
        assert_eq!(
            autosched_db::repo::placements::list(&db)
                .await
                .expect("placements")
                .len(),
            9
        );
        assert_eq!(
            autosched_db::repo::discards::list(&db)
                .await
                .expect("discards")
                .len(),
            2
        );
        assert_eq!(
            autosched_db::repo::worklog::events(&db)
                .await
                .expect("events")
                .len(),
            summary.work_events
        );
        assert_eq!(
            autosched_db::repo::worklog::intervals(&db)
                .await
                .expect("intervals")
                .len(),
            summary.work_intervals
        );
        // The viewer is on the account row (spec 13: "mine" is per account),
        // which is where the pages read it from.
        assert_eq!(
            autosched_db::repo::accounts::viewers(&db)
                .await
                .expect("viewers"),
            vec![USER.to_owned()]
        );
    }

    #[tokio::test]
    async fn the_seeded_graph_shapes_triage_and_the_tree() {
        let (db, _) = seeded(DEFAULT_SEED).await;
        let graph = autosched_db::repo::issues::load_issue_graph(&db, &graph_config())
            .await
            .expect("graph");

        let placed: HashSet<String> = autosched_db::repo::placements::placed_issue_ids(&db)
            .await
            .expect("placed")
            .into_iter()
            .collect();
        let discarded: HashSet<String> = autosched_db::repo::discards::discarded_issue_ids(&db)
            .await
            .expect("discarded")
            .into_iter()
            .collect();
        let triage = sequence::triage(&graph, &placed, &discarded);
        let roots: Vec<&str> = triage
            .iter()
            .map(|seq| {
                graph
                    .node(&seq.root_id)
                    .expect("triage roots are cached")
                    .identifier
                    .as_str()
            })
            .collect();
        assert_eq!(
            roots,
            [
                "FAH-60", "KFF-310", "LOG-30", "GAZ-110", "REMY-6", "GAZ-111", "KFF-311", "LOG-31"
            ],
            "triage order is priority, then due date, then recency"
        );

        // The five nested sequences keep their shape, blockers included.
        let primagaz = sequence::sequence_for_root(&graph, &issue_id("GAZ-100")).expect("sequence");
        assert_eq!(
            primagaz
                .members
                .iter()
                .map(|id| graph.node(id).expect("member").identifier.as_str())
                .collect::<Vec<_>>(),
            ["GAZ-100", "GAZ-101", "GAZ-102", "GAZ-103", "GAZ-104"]
        );
        assert!(
            graph.has_active_blocker(&issue_id("GAZ-102")),
            "KFF-305 is in progress"
        );
        assert!(
            !graph.has_active_blocker(&issue_id("LOG-23")),
            "LOG-40 is done"
        );
        assert_eq!(
            sequence::head(&graph, &primagaz, &autosched_core::Snoozes::default()).map(|id| graph
                .node(&id)
                .expect("head")
                .identifier
                .clone()),
            Some("GAZ-103".to_owned()),
            "the blocked GAZ-102 and the leaf assigned to someone else are skipped"
        );

        let food = sequence::sequence_for_root(&graph, &issue_id("FAH-50")).expect("sequence");
        assert_eq!(
            sequence::head(&graph, &food, &autosched_core::Snoozes::default()).map(|id| graph
                .node(&id)
                .expect("head")
                .identifier
                .clone()),
            Some("FAH-52".to_owned())
        );
        assert_eq!(
            sequence::sequence_deadlines(&graph, &food),
            vec![sequence::Deadline {
                date: date() + Duration::days(3),
                hard: true
            }]
        );

        let logistics = sequence::sequence_for_root(&graph, &issue_id("LOG-20")).expect("sequence");
        assert_eq!(
            sequence::head(&graph, &logistics, &autosched_core::Snoozes::default()).map(|id| graph
                .node(&id)
                .expect("head")
                .identifier
                .clone()),
            Some("LOG-22".to_owned())
        );

        // A sequence whose only leaf is done is idle (newsletter).
        let newsletter = sequence::sequence_for_root(&graph, &issue_id("REMY-20")).expect("seq");
        assert!(sequence::is_idle(
            &graph,
            &newsletter,
            &autosched_core::Snoozes::default()
        ));

        // Depth of the nested sequences, as spec 09 asks for. The canceled
        // spike of KFF-300 is ignored entirely (spec 03).
        let kerfufoo = sequence::sequence_for_root(&graph, &issue_id("KFF-300")).expect("seq");
        assert_eq!(
            kerfufoo
                .members
                .iter()
                .map(|id| graph.node(id).expect("member").identifier.as_str())
                .collect::<Vec<_>>(),
            ["KFF-300", "KFF-301", "KFF-302", "KFF-303"]
        );
    }

    /// `(id, ts, machine)` of every stored work event.
    async fn event_keys(db: &DatabaseConnection) -> Vec<(String, DateTime<Utc>, String)> {
        autosched_db::repo::worklog::events(db)
            .await
            .expect("events")
            .into_iter()
            .map(|event| (event.id, event.ts, event.machine))
            .collect()
    }

    /// `(ticket, start, end, machine)` of every stored work interval.
    async fn interval_keys(
        db: &DatabaseConnection,
    ) -> Vec<(String, DateTime<Utc>, DateTime<Utc>, String)> {
        autosched_db::repo::worklog::intervals(db)
            .await
            .expect("intervals")
            .into_iter()
            .map(|interval| {
                (
                    interval.ticket,
                    interval.start,
                    interval.end,
                    interval.machine,
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn seeding_is_deterministic() {
        let (first, summary) = seeded(DEFAULT_SEED).await;
        let (second, again) = seeded(DEFAULT_SEED).await;
        assert_eq!(summary, again);

        assert_eq!(event_keys(&first).await, event_keys(&second).await);
        assert_eq!(interval_keys(&first).await, interval_keys(&second).await);
        assert_eq!(
            autosched_db::repo::issues::list(&first)
                .await
                .expect("issues"),
            autosched_db::repo::issues::list(&second)
                .await
                .expect("issues")
        );
    }

    #[tokio::test]
    async fn a_different_seed_moves_the_sessions_but_not_the_data() {
        let (first, _) = seeded(DEFAULT_SEED).await;
        let (other, summary) = seeded(7).await;
        assert_ne!(event_keys(&first).await, event_keys(&other).await);
        assert_eq!(
            autosched_db::repo::issues::list(&first)
                .await
                .expect("issues"),
            autosched_db::repo::issues::list(&other)
                .await
                .expect("issues")
        );
        assert_eq!(summary.work_intervals, interval_keys(&first).await.len());
    }

    #[tokio::test]
    async fn seeding_a_used_database_is_refused() {
        let (db, _) = seeded(DEFAULT_SEED).await;
        let error = seed(&db, DEFAULT_SEED).await.expect_err("refused");
        assert!(
            error.to_string().contains("already holds"),
            "error was {error}"
        );
    }

    /// The graph configuration of the demo workspace: the spec vocabulary plus
    /// the viewers of the seeded account.
    fn graph_config() -> GraphConfig {
        GraphConfig {
            me: vec![USER.to_owned()],
            ..settings().graph_config()
        }
    }
}
