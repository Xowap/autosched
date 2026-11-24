//! The Settings window entity: what it loads, what it saves, and the Test
//! buttons (`docs/spec/12-application.md` §2).
//!
//! The window owns
//!
//! * `stored` — the settings as the database has them, and `draft` — what the
//!   form edits; Save validates the draft, writes the section, and applies it
//!   live through [`SettingsStore`](crate::services::SettingsStore);
//! * the Linear and Everhour accounts (rows, each with its own Save, Test and
//!   Remove);
//! * one [`InputState`] per editable control, built when the data arrives (not
//!   in `render`) and subscribed to the thing it edits;
//! * the secret text the user typed and has not saved yet — a secret is never
//!   read back into the form, only written to the keyring. The form only asks
//!   the keyring *whether* a name is set.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::Result;
use autosched_db::repo;
use autosched_db::row::{EverhourAccountRow, LinearAccountRow};
use autosched_db::settings::{Settings, secret};
use autosched_estimate::{CallPlan, EvalReport};
use autosched_worklog::PluginStatus;
use chrono::{DateTime, Utc};
use gpui_kit::component::IndexPath;
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::SelectState;
use gpui_kit::{
    AppContext as _, Bounds, Context, ElementId, Entity, FocusHandle, ScrollHandle, Subscription,
    Window, WindowBounds, WindowOptions, point, px, size,
};
use sea_orm::DatabaseConnection;

use crate::services::{DataChanged, Services};
use crate::settings::field::{Field, FieldKind};
use crate::settings::section::{LAST_SECTION_KEY, SettingsSection};
use crate::shell::panes::{self, Opening, Pane, Panes, Screen};

/// Element id of the window's root (spec 12 §2).
pub const SETTINGS_WINDOW_ID: &str = "settings-window";

/// Window title, also used for the task-bar entry.
pub const TITLE: &str = "Autosched — Settings";

/// Default size of the Settings window: a utility window, smaller than the
/// main one and comfortable for a form.
const DEFAULT_SIZE: (f32, f32) = (960., 680.);

/// Smallest size the form still works at (one field column at the default
/// font size).
const MIN_SIZE: (f32, f32) = (720., 520.);

/// The window options of the Settings window.
pub fn options() -> WindowOptions {
    options_at(DEFAULT_SIZE)
}

/// The window options of a Settings window `width` × `height` logical pixels.
///
/// The screenshot driver renders the form at the sizes it has to survive
/// (spec 08 §Layout & balance), so the size is a parameter of the one
/// definition of the window.
pub fn options_at((width, height): (f32, f32)) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width), px(height)),
        })),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        app_id: Some("autosched".to_owned()),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some(TITLE.into()),
            ..TitleBar::title_bar_options()
        }),
        ..TitleBar::window_options()
    }
}

/// Element id of the left list of sections.
pub const NAV_ID: &str = "settings-nav";

/// The two panes of the window (spec 08 §Layout & balance).
///
/// The form is the window's primary pane: it takes what is left of the window
/// and is where the user works. The list of sections keeps the width its labels
/// need and stays put when the window grows.
pub fn settings_panes() -> Vec<Pane> {
    vec![
        Pane::new("sections", 12.).min(10.).max(18.).keep(),
        Pane::new("form", Opening::Rest).min(26.).max(70.),
    ]
}

/// Element id of the scrolling form of the active section.
pub const FORM_ID: &str = "settings-form";

/// Element id of the "Add" button of a list (`linear` / `everhour`).
pub fn add_id(kind: AccountKind) -> ElementId {
    (ElementId::from("settings-add"), kind.key().to_owned()).into()
}

/// Element id of one control of an account row.
pub fn account_input_id(account: AccountRef, part: &str) -> ElementId {
    (
        ElementId::from("settings-account-field"),
        account_key(account, part),
    )
        .into()
}

/// Element id of the card of one account row.
pub fn account_card_id(account: AccountRef) -> ElementId {
    (
        ElementId::from("settings-account"),
        format!("{}.{}", account.kind.key(), account.id),
    )
        .into()
}

/// Element id of one button of an account row (`save`, `test`, `remove`).
pub fn account_button_id(account: AccountRef, action: &str) -> ElementId {
    (
        ElementId::from("settings-account"),
        format!("{}-{}.{}", action, account.kind.key(), account.id),
    )
        .into()
}

/// Element id of a section's Test button (`estimation`, `backup`).
pub fn test_id(name: &str) -> ElementId {
    (ElementId::from("settings-test"), name.to_owned()).into()
}

/// Element id of the **Back up now** button of the Backup section
/// (`docs/spec/12-application.md` §2).
pub const BACKUP_NOW_ID: &str = "settings-backup-now";

/// Element id of the **Restore…** button of the Backup section.
pub const RESTORE_ID: &str = "settings-restore";

/// Element id of the row of generation `generation` in the Restore… dialog.
pub fn restore_generation_id(generation: &str) -> ElementId {
    (
        ElementId::from("settings-restore-generation"),
        generation.to_owned(),
    )
        .into()
}

/// Element id of the "Add remote machine" button.
pub const ADD_REMOTE_ID: &str = "settings-add-remote";

/// Element id of the Remove button of remote machine `index`.
pub fn remove_remote_id(index: usize) -> ElementId {
    (ElementId::from("settings-remove-remote"), index.to_string()).into()
}

/// Element id of the Test button of remote machine `index`.
pub fn test_remote_id(index: usize) -> ElementId {
    (ElementId::from("settings-test-remote"), index.to_string()).into()
}

/// Element id of the **Install plugin** button of this machine
/// (`docs/spec/05-work-reports.md` §3).
pub const INSTALL_PLUGIN_ID: &str = "settings-install-plugin";

/// Element id of the **Install plugin** button of remote machine `index`.
pub fn install_plugin_id(index: usize) -> ElementId {
    (
        ElementId::from("settings-install-plugin"),
        index.to_string(),
    )
        .into()
}

/// Element id of the **Import history** button of the Work reports section
/// (spec 05 §4).
pub const IMPORT_HISTORY_ID: &str = "settings-import-history";

/// Element id of the state line of this machine's plugin (spec 05 §3).
pub const PLUGIN_STATE_ID: &str = "settings-plugin-state";

/// Element id of the state line of remote machine `index`'s plugin.
pub fn plugin_state_id(index: usize) -> ElementId {
    (ElementId::from("settings-plugin-state"), index.to_string()).into()
}

/// Element id of the message shown under remote machine `index`'s `ssh args`
/// field when the value does not parse as POSIX shell words (spec 05 §5).
pub fn remote_error_id(index: usize) -> ElementId {
    (ElementId::from("settings-remote-error"), index.to_string()).into()
}

/// Element id of the **Train on history** button of the Estimation section
/// (spec 06 §7).
pub const TRAIN_ON_HISTORY_ID: &str = "settings-train-on-history";

/// Element id of the line showing the paid calls **Train on history** would
/// make (spec 06 §0).
pub const CALL_PLAN_ID: &str = "settings-call-plan";

/// Element id of the line reporting the last history import (spec 05 §4).
pub const LAST_IMPORT_ID: &str = "settings-last-import";

/// Element id of the "Open data folder" button of About.
pub const OPEN_DATA_FOLDER_ID: &str = "settings-open-data-folder";

/// Element id of the line a **demo** shows where the machine groups of the
/// Work reports section would be (`--demo` runs no command on a machine, spec
/// 09 §Demo dataset).
pub const DEMO_NOTE_ID: &str = "settings-demo-note";

/// Element id of the notice shown when the OS keyring cannot be used
/// (spec 12 §2: API keys live in it, so the window cannot pretend otherwise).
pub const KEYRING_NOTICE_ID: &str = "settings-keyring-notice";

/// Which account list a row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountKind {
    /// A Linear workspace.
    Linear,
    /// An Everhour account.
    Everhour,
}

impl AccountKind {
    /// Both kinds, in the window's order.
    pub const ALL: [AccountKind; 2] = [AccountKind::Linear, AccountKind::Everhour];

    /// The name the element ids use.
    pub fn key(self) -> &'static str {
        match self {
            AccountKind::Linear => "linear",
            AccountKind::Everhour => "everhour",
        }
    }

    /// The keyring name of the account's API key (spec 12 §2).
    pub fn secret_name(self, id: i32) -> String {
        match self {
            AccountKind::Linear => secret::linear(id),
            AccountKind::Everhour => secret::everhour(id),
        }
    }

    /// The production endpoint of the service.
    pub fn default_base_url(self) -> &'static str {
        match self {
            AccountKind::Linear => autosched_db::settings::DEFAULT_LINEAR_BASE_URL,
            AccountKind::Everhour => autosched_db::settings::DEFAULT_EVERHOUR_BASE_URL,
        }
    }

    /// What one account of this kind is called in the interface.
    pub fn label(self) -> &'static str {
        match self {
            AccountKind::Linear => "Linear",
            AccountKind::Everhour => "Everhour",
        }
    }

    /// The section that lists the accounts of this kind.
    pub fn section(self) -> SettingsSection {
        match self {
            AccountKind::Linear => SettingsSection::Linear,
            AccountKind::Everhour => SettingsSection::Everhour,
        }
    }
}

/// Which account a control belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AccountRef {
    /// The list it is in.
    pub kind: AccountKind,
    /// The row id.
    pub id: i32,
}

/// The window's copy of one account row: what the form edits.
#[derive(Clone, PartialEq)]
pub struct AccountDraft {
    /// Display name.
    pub name: String,
    /// Endpoint.
    pub base_url: String,
    /// Whether the account is used.
    pub enabled: bool,
    /// The API key the user typed and has not saved yet.
    pub typed_key: Option<String>,
    /// Whether the keyring holds a key for this account.
    pub has_key: bool,
    /// The detected workspace's short name, read-only (spec 12 §2). `None` for
    /// Everhour, which has no workspace, or before the detection.
    pub workspace: Option<String>,
    /// The detected user, read-only (spec 12 §2).
    pub detected: Option<String>,
}

impl AccountDraft {
    /// The form values of a Linear account row.
    pub fn of_linear(row: &LinearAccountRow, has_key: bool) -> Self {
        Self {
            name: row.name.clone(),
            base_url: row.base_url.clone(),
            enabled: row.enabled,
            typed_key: None,
            has_key,
            workspace: row.workspace_url_key.clone(),
            detected: detected(row.viewer_name.as_deref(), row.viewer_id.as_deref()),
        }
    }

    /// The form values of an Everhour account row.
    pub fn of_everhour(row: &EverhourAccountRow, has_key: bool) -> Self {
        Self {
            name: row.name.clone(),
            base_url: row.base_url.clone(),
            enabled: row.enabled,
            typed_key: None,
            has_key,
            workspace: None,
            detected: detected(row.user_name.as_deref(), row.user_id.as_deref()),
        }
    }
}

/// `name (id)`, or `id`, or nothing when the account's user is not detected.
fn detected(name: Option<&str>, id: Option<&str>) -> Option<String> {
    match (name, id) {
        (_, None) => None,
        (Some(name), Some(id)) => Some(format!("{name} ({id})")),
        (None, Some(id)) => Some(id.to_owned()),
    }
}

impl std::fmt::Debug for AccountDraft {
    /// The draft holds the key the user typed and has not saved yet, so it
    /// describes itself by what it has instead of printing it
    /// (`docs/spec/12-application.md` §2: a secret never reaches a log).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountDraft")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("enabled", &self.enabled)
            .field("typed_key", &self.typed_key.as_deref().map(|_| "<typed>"))
            .field("has_key", &self.has_key)
            .field("workspace", &self.workspace)
            .field("detected", &self.detected)
            .finish()
    }
}

/// The accounts of the database and what the form edits.
#[derive(Clone, Debug, Default)]
pub struct Accounts {
    /// The Linear rows.
    pub linear: Vec<AccountRef>,
    /// The Everhour rows.
    pub everhour: Vec<AccountRef>,
    /// Draft per row.
    pub drafts: HashMap<AccountRef, AccountDraft>,
}

impl Accounts {
    /// The rows of `kind`, in id order.
    pub fn of_kind(&self, kind: AccountKind) -> &[AccountRef] {
        match kind {
            AccountKind::Linear => &self.linear,
            AccountKind::Everhour => &self.everhour,
        }
    }

    /// Every row, Linear first.
    pub fn rows(&self) -> impl Iterator<Item = AccountRef> + '_ {
        self.linear.iter().chain(self.everhour.iter()).copied()
    }

    /// What the form shows for `account`.
    pub fn draft(&self, account: AccountRef) -> Option<&AccountDraft> {
        self.drafts.get(&account)
    }

    /// Replace the list of `kind` with `rows`, keeping the drafts of rows that
    /// are still there.
    pub fn replace(
        &mut self,
        kind: AccountKind,
        rows: Vec<AccountRef>,
        drafts: Vec<(AccountRef, AccountDraft)>,
    ) {
        match kind {
            AccountKind::Linear => self.linear = rows,
            AccountKind::Everhour => self.everhour = rows,
        }
        let ids: HashSet<AccountRef> = self.rows().collect();
        self.drafts.retain(|account, _| ids.contains(account));
        for (account, draft) in drafts {
            self.drafts.insert(account, draft);
        }
    }
}

/// What a status line belongs to: a section's form, or one account's card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusKey {
    /// The form of a section.
    Section(SettingsSection),
    /// The card of one account.
    Account(AccountRef),
    /// The row of one remote machine.
    Remote(usize),
}

/// What a section's Save or Test last reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The action is running.
    Working(String),
    /// It worked; one line of what happened.
    Done(String),
    /// It failed; the error chain, in the words of the layer that failed.
    Failed(String),
}

/// What the estimation pipeline has cached (spec 12 §2, Estimation: "shows
/// cache stats (aspects, embeddings, last model metrics)").
#[derive(Clone, Debug, PartialEq)]
pub struct EstimationCache {
    /// Extracted aspect rows.
    pub aspects: usize,
    /// Embedding rows.
    pub embeddings: usize,
    /// The active model artefact, when one was trained.
    pub model: Option<ModelSummary>,
}

/// The active model artefact's version, sample count and metrics.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelSummary {
    /// `model_artifact.version`.
    pub version: String,
    /// Training examples the artefact was fitted on.
    pub samples: usize,
    /// The cross-validation report stored with it, when it can be read.
    pub report: Option<EvalReport>,
}

/// What the Work reports section knows about the plugin of one machine
/// (`docs/spec/05-work-reports.md` §3, spec 12 §2: "plugin status").
///
/// What a machine reports is [`PluginStatus`]: `package.json` says what is
/// installed there, the heartbeat says which OpenCode loaded it — and the
/// process that wrote it is asked whether it still runs, so the row can tell
/// "loaded" from "loaded, but nothing captures now".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginState {
    /// What that machine answered.
    Reported(PluginStatus),
    /// The machine could not be asked, in the words of the failure.
    Unreachable(String),
}

/// The plugin state of every machine of the Work reports section: this machine
/// first, then the remotes in their order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plugins {
    states: Vec<PluginState>,
}

impl Plugins {
    /// The index of this machine.
    pub const LOCAL: usize = 0;

    /// The index of `index` in `work_reports.remote`.
    pub fn remote(index: usize) -> usize {
        index + 1
    }

    /// What the machines just answered, this machine first.
    pub fn new(states: Vec<PluginState>) -> Self {
        Self { states }
    }

    /// What is known about one machine ([`Plugins::LOCAL`],
    /// [`Plugins::remote`]).
    pub fn get(&self, machine: usize) -> Option<&PluginState> {
        self.states.get(machine)
    }
}

/// What the About section reports: facts about the open database.
#[derive(Clone, Debug, PartialEq)]
pub struct About {
    /// Where the database file is, when it is a file.
    pub path: Option<PathBuf>,
    /// Its size in bytes.
    pub bytes: Option<u64>,
    /// Cached issues.
    pub issues: usize,
    /// Buckets.
    pub buckets: usize,
    /// Placements.
    pub placements: usize,
    /// Derived work intervals.
    pub intervals: usize,
    /// Linear accounts.
    pub linear_accounts: usize,
    /// Everhour accounts.
    pub everhour_accounts: usize,
}

/// The settings window.
pub struct SettingsWindow {
    pub(super) focus_handle: FocusHandle,
    pub(super) services: Services,
    pub(super) section: SettingsSection,
    /// The settings as the database has them.
    pub(super) stored: Settings,
    /// What the form edits.
    pub(super) draft: Settings,
    /// The accounts and their drafts.
    pub(super) accounts: Accounts,
    /// The text controls, by the key of what they edit (a [`Field::path`], an
    /// account control key, or a remote-machine one).
    pub(super) inputs: HashMap<String, Entity<InputState>>,
    /// The secrets the user typed and has not saved, by keyring name.
    pub(super) typed_secrets: HashMap<String, String>,
    /// The keyring names that hold a secret.
    pub(super) keyring_keys: HashSet<String>,
    /// What a field refused to parse, by field.
    pub(super) parse_errors: HashMap<Field, String>,
    /// What a remote machine's `ssh args` refused to parse, by machine index
    /// (spec 05 §5: POSIX shell words).
    pub(super) remote_errors: HashMap<usize, String>,
    /// What the settings model rejected, by field path.
    pub(super) validation_errors: HashMap<String, String>,
    /// What each Save or Test last reported.
    pub(super) status: HashMap<StatusKey, Status>,
    /// Whether the keyring can be used, and why not when it cannot.
    pub(super) keyring: std::result::Result<(), String>,
    /// The first load, until it is done.
    pub(super) loaded: bool,
    /// Why the first load failed, when it did.
    pub(super) load_error: Option<String>,
    /// What About reports.
    pub(super) about: Option<About>,
    /// What the Estimation section reports about the cache.
    pub(super) cache: Option<EstimationCache>,
    /// What the Work reports section knows about each machine's plugin
    /// (spec 05 §3).
    pub(super) plugins: Plugins,
    /// When the history was last imported, and what that run reported
    /// (spec 05 §4).
    pub(super) last_import: Option<(DateTime<Utc>, String)>,
    /// The paid calls the next estimation run would make (spec 06 §0, §7), or
    /// why the pipeline could not be planned.
    pub(super) call_plan: Option<std::result::Result<CallPlan, String>>,
    /// The default-strategy control (spec 04 §Strategies).
    pub(super) strategy: Option<Entity<SelectState<SearchableVec<&'static str>>>>,
    pub(super) form_scroll: ScrollHandle,
    /// The sections and form panes, with the widths the user left behind
    /// (spec 08 §Layout & balance).
    pub(crate) panes: Panes,
    pub(super) _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    /// Build the window: it shows `section` and loads the rest.
    ///
    /// The body takes focus so the window's own shortcuts work; the controls
    /// move focus inside themselves when they need it.
    pub fn new(
        services: Services,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let stored = services.settings();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let panes = Panes::new(&services, Screen::Settings, settings_panes(), cx);

        let mut state = Self {
            focus_handle,
            services,
            section,
            stored: (*stored).clone(),
            draft: (*stored).clone(),
            accounts: Accounts::default(),
            inputs: HashMap::new(),
            typed_secrets: HashMap::new(),
            keyring_keys: HashSet::new(),
            parse_errors: HashMap::new(),
            remote_errors: HashMap::new(),
            validation_errors: HashMap::new(),
            status: HashMap::new(),
            keyring: Ok(()),
            loaded: false,
            load_error: None,
            about: None,
            cache: None,
            plugins: Plugins::default(),
            last_import: None,
            call_plan: None,
            strategy: None,
            form_scroll: ScrollHandle::new(),
            panes,
            _subscriptions: Vec::new(),
        };
        // The panes' widths are a preference, not data: the window draws its
        // declared layout until they arrive.
        panes::load(
            &state.services,
            Screen::Settings,
            window.window_handle(),
            cx,
            |view: &mut Self| &mut view.panes,
        );
        state.load(window, cx);
        state.follow_jobs(window, cx);
        state
    }

    /// The services the window runs on.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The section the window shows.
    pub fn section(&self) -> SettingsSection {
        self.section
    }

    /// The settings the form edits: what a test asserts after an edit.
    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    /// What the Save or Test of `key` last reported.
    pub fn status(&self, key: StatusKey) -> Option<&Status> {
        self.status.get(&key)
    }

    /// Whether the first load has finished.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Whether the keyring can be used, and why not when it cannot
    /// (spec 12 §2: the window says so instead of failing on the first read).
    pub fn keyring(&self) -> std::result::Result<(), String> {
        self.keyring.clone()
    }

    /// The accounts and the drafts the form edits.
    pub fn accounts(&self) -> &Accounts {
        &self.accounts
    }

    /// What the About section reports about the open database.
    pub fn about(&self) -> Option<&About> {
        self.about.as_ref()
    }

    /// Record what a Save or Test reported.
    pub(super) fn set_status(&mut self, key: StatusKey, status: Status, cx: &mut Context<Self>) {
        self.status.insert(key, status);
        cx.notify();
    }

    /// Show `section` and remember it (`setting["ui.settings_section"]`).
    pub fn select_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        self.section = section;
        self.persist_section(section);
        cx.notify();
    }

    // ----- loading --------------------------------------------------------

    /// Load the settings, the accounts and what the keyring knows.
    pub(super) fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let path = self.services.database_path().map(PathBuf::from);
        let receiver = self
            .services
            .spawn(async move { load(&database, secrets.as_ref(), path).await });

        cx.spawn_in(window, async move |this, cx| {
            let loaded = match receiver.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(_) => Err("the task that loads the settings stopped".to_owned()),
            };
            let _ = this.update_in(cx, |view, window, cx| match loaded {
                Ok(loaded) => view.apply_loaded(loaded, window, cx),
                Err(error) => {
                    view.load_error = Some(error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Take the loaded data into the window and build the form's controls.
    ///
    /// The form edits the settings the *app* runs on (what `Services` holds),
    /// not a fresh read of the `setting` table: the composition root fills the
    /// defaults no library can know (this machine's name), and the form must
    /// show the value in use.
    pub(super) fn apply_loaded(
        &mut self,
        loaded: Loaded,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.accounts = loaded.accounts;
        self.keyring_keys = loaded.keys;
        self.keyring = loaded.keyring;
        self.about = Some(loaded.about);
        self.cache = Some(loaded.cache);
        self.loaded = true;
        self.load_error = None;

        // The strategy control is retained state of its own: it is built here
        // and kept for the window's life.
        let labels = crate::settings::sections::strategy_labels();
        let current = Field::DefaultStrategy.value(&self.draft);
        let selected = labels
            .iter()
            .position(|label| *label == current)
            .map(IndexPath::new);
        let strategy =
            cx.new(|cx| SelectState::new(SearchableVec::new(labels), selected, window, cx));
        self._subscriptions.push(cx.subscribe_in(
            &strategy,
            window,
            |this: &mut Self, _, event, _window, cx| {
                let gpui_kit::component::select::SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                this.draft.scheduling.default_strategy = (*label).to_owned();
                this.validation_errors.remove("scheduling.default_strategy");
                cx.notify();
            },
        ));
        self.strategy = Some(strategy);

        self.rebuild_inputs(window, cx);
        self.reload_machines(cx);
        self.reload_call_plan(cx);
        cx.notify();
    }

    /// Build one control per editable thing, and subscribe it to what it edits.
    ///
    /// Called on every state change that replaces the values a control shows
    /// (the first load, a save, adding or removing an account or a remote
    /// machine): an `InputState` keeps the text the user typed, so the form
    /// rebuilds the controls whose model just changed instead of leaving them
    /// out of step with it.
    pub(super) fn rebuild_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.clear();
        self._subscriptions.clear();

        for field in Field::ALL {
            // A switch and a select are drawn with the field they edit
            // (`render_field`): nothing of the form holds text for them.
            if !field.kind().has_input() {
                continue;
            }

            if field.kind() == FieldKind::Secret {
                let name = field
                    .secret_name()
                    .expect("a secret field names its secret");
                let stored = self.keyring_keys.contains(name);
                let placeholder = if stored {
                    "Stored in the keyring"
                } else {
                    "Not set"
                };
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .masked(true)
                });
                self._subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this: &mut Self, input, event, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            this.typed_secret(field, &text, cx);
                        }
                    },
                ));
                self.inputs.insert(field.path().to_owned(), input);
                continue;
            }

            let value = field.value(&self.draft);
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            self._subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |this: &mut Self, input, event, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let text = input.read(cx).value().to_string();
                        this.write_field(field, &text, cx);
                    }
                },
            ));
            self.inputs.insert(field.path().to_owned(), input);
        }

        for account in self.accounts.rows().collect::<Vec<_>>() {
            let Some(draft) = self.accounts.draft(account).cloned() else {
                continue;
            };
            for (part, value, masked) in [
                ("name", draft.name.clone(), false),
                ("base_url", draft.base_url.clone(), false),
                ("key", String::new(), true),
            ] {
                let input = cx.new(|cx| {
                    let state = InputState::new(window, cx).default_value(value.clone());
                    if masked {
                        state.masked(true).placeholder(if draft.has_key {
                            "Stored"
                        } else {
                            "Not set"
                        })
                    } else {
                        state
                    }
                });
                self._subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this: &mut Self, input, event, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            this.write_account(account, part, &text, cx);
                        }
                    },
                ));
                self.inputs.insert(account_key(account, part), input);
            }
        }

        for index in 0..self.draft.work_reports.remote.len() {
            let machine = self.draft.work_reports.remote[index].clone();
            for (part, value) in [
                ("name", machine.name.clone()),
                ("ssh", machine.ssh.clone()),
                ("path", machine.path.clone()),
                (
                    "ssh_args",
                    autosched_worklog::format_ssh_args(&machine.ssh_args),
                ),
            ] {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value.clone()));
                self._subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    move |this: &mut Self, input, event, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            this.write_remote(index, part, &text, cx);
                        }
                    },
                ));
                self.inputs.insert(remote_key(index, part), input);
            }
        }
    }

    // ----- editing --------------------------------------------------------

    /// Write an edited settings field into the draft.
    pub(super) fn write_field(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        match field.write(&mut self.draft, text) {
            Ok(()) => {
                self.parse_errors.remove(&field);
                self.validation_errors.remove(field.path());
            }
            Err(message) => {
                self.parse_errors.insert(field, message);
            }
        }
        cx.notify();
    }

    /// Remember the text of a secret control; it is written on Save.
    pub(super) fn typed_secret(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        if let Some(name) = field.secret_name() {
            self.typed_secrets.insert(name.to_owned(), text.to_owned());
        }
        cx.notify();
    }

    /// Write an edited account control into its draft.
    pub(super) fn write_account(
        &mut self,
        account: AccountRef,
        part: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.accounts.drafts.get_mut(&account) {
            match part {
                "name" => draft.name = text.trim().to_owned(),
                "base_url" => draft.base_url = text.trim().to_owned(),
                "key" => draft.typed_key = (!text.trim().is_empty()).then(|| text.to_owned()),
                _ => {}
            }
        }
        cx.notify();
    }

    /// Flip an account's enabled switch.
    pub(super) fn toggle_account(
        &mut self,
        account: AccountRef,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.accounts.drafts.get_mut(&account) {
            draft.enabled = enabled;
        }
        cx.notify();
    }

    /// Flip the backup switch.
    pub(super) fn set_backup_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.draft.backup.enabled = enabled;
        self.validation_errors
            .retain(|field, _| !field.starts_with("backup."));
        cx.notify();
    }

    /// Remove one of the section's secrets from the keyring (spec 12 §2: the
    /// keyring is the only home of a secret).
    pub(super) fn clear_secret(
        &mut self,
        field: Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = field.secret_name() else {
            return;
        };
        let secrets = self.services.secrets().clone();
        let name = name.to_owned();
        let stored = name.clone();
        let receiver = self.services.spawn(async move {
            secrets.delete(&name).await?;
            Ok::<_, anyhow::Error>(())
        });
        let section = SettingsSection::from(field.section());
        cx.spawn_in(window, async move |this, cx| {
            let result = match receiver.await {
                Ok(Ok(())) => Ok("API key removed.".to_owned()),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(_) => Err("the task stopped before it reported".to_owned()),
            };
            let _ = this.update_in(cx, |view, window, cx| {
                let status = match result {
                    Ok(message) => {
                        view.keyring_keys.remove(&stored);
                        Status::Done(message)
                    }
                    Err(error) => Status::Failed(error),
                };
                view.set_status(StatusKey::Section(section), status, cx);
                view.rebuild_inputs(window, cx);
            });
        })
        .detach();
    }

    /// Write an edited remote-machine control into the draft.
    pub(super) fn write_remote(
        &mut self,
        index: usize,
        part: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if part == "ssh_args" {
            // The field is POSIX shell words (spec 05 §5): a value whose
            // quoting does not close is a field error, not a silently split
            // list.
            match autosched_worklog::parse_ssh_args(text) {
                Ok(args) => {
                    if let Some(machine) = self.draft.work_reports.remote.get_mut(index) {
                        machine.ssh_args = args;
                    }
                    self.remote_errors.remove(&index);
                }
                Err(message) => {
                    self.remote_errors.insert(index, message);
                }
            }
            cx.notify();
            return;
        }
        if let Some(machine) = self.draft.work_reports.remote.get_mut(index) {
            match part {
                "name" => machine.name = text.trim().to_owned(),
                "ssh" => machine.ssh = text.trim().to_owned(),
                "path" => machine.path = text.trim().to_owned(),
                _ => {}
            }
        }
        cx.notify();
    }

    // ----- saving ---------------------------------------------------------

    /// Save the section's form: validate, write the section, apply it live.
    pub(super) fn save_section(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(stored_section) = section.stored() else {
            return;
        };

        self.validation_errors.clear();
        let mut failed = false;
        for error in self.draft.validate_section(stored_section) {
            self.validation_errors.insert(error.field, error.message);
            failed = true;
        }
        for field in Field::of(stored_section) {
            if let Some(message) = self.parse_errors.get(&field) {
                self.validation_errors
                    .insert(field.path().to_owned(), message.clone());
                failed = true;
            }
        }
        // A remote machine's `ssh args` that did not parse is a field error of
        // that row (spec 05 §5), so the section is not saved with the quoting
        // half-taken.
        if stored_section == autosched_db::settings::Section::WorkReports
            && !self.remote_errors.is_empty()
        {
            failed = true;
        }
        if failed {
            self.status.insert(
                StatusKey::Section(section),
                Status::Failed("Fix the fields marked below, then save again.".to_owned()),
            );
            cx.notify();
            return;
        }

        let secrets_to_write: Vec<(String, String)> = Field::of(stored_section)
            .into_iter()
            .filter_map(|field| field.secret_name())
            .filter_map(|name| {
                self.typed_secrets
                    .get(name)
                    .filter(|text| !text.trim().is_empty())
                    .map(|text| (name.to_owned(), text.clone()))
            })
            .collect();

        self.status.insert(
            StatusKey::Section(section),
            Status::Working("Saving…".to_owned()),
        );
        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let draft = self.draft.clone();
        let written = secrets_to_write.clone();
        let receiver = self.services.spawn(async move {
            for (name, value) in &written {
                secrets.set(name, value).await?;
            }
            repo::settings::save_section(&database, stored_section, &draft).await?;
            Ok::<_, anyhow::Error>(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(_) => Err("the task that saves the settings stopped".to_owned()),
            };
            let _ = this.update_in(cx, |view, window, cx| {
                match outcome {
                    Ok(()) => {
                        view.stored = view.draft.clone();
                        view.services.settings_store().replace(view.draft.clone());
                        view.services.notify(DataChanged::Settings);
                        // Saving the machines or the models changes what the
                        // section reports: both are read again (spec 05 §3,
                        // spec 06 §0).
                        match section {
                            SettingsSection::WorkReports => view.reload_machines(cx),
                            SettingsSection::Estimation => view.reload_call_plan(cx),
                            _ => {}
                        }
                        for (name, _) in &secrets_to_write {
                            view.keyring_keys.insert(name.clone());
                        }
                        view.typed_secrets.clear();
                        view.status.insert(
                            StatusKey::Section(section),
                            Status::Done(format!("{} saved", section.label())),
                        );
                    }
                    Err(error) => {
                        view.status
                            .insert(StatusKey::Section(section), Status::Failed(error));
                    }
                }
                view.rebuild_inputs(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Write the shown section to the settings (`setting["ui.settings_section"]`).
    fn persist_section(&self, section: SettingsSection) {
        let db = self.services.database().clone();
        let key = section.key().to_owned();
        drop(self.services.spawn(async move {
            if let Err(error) = repo::settings::set(&db, LAST_SECTION_KEY, &key).await {
                tracing::error!(%error, "cannot save {LAST_SECTION_KEY}");
            }
        }));
    }
}

/// The data the window loads in one go.
#[derive(Debug)]
pub struct Loaded {
    /// The accounts.
    pub accounts: Accounts,
    /// The keyring names that hold a secret.
    pub keys: HashSet<String>,
    /// Whether the keyring can be used at all.
    pub keyring: std::result::Result<(), String>,
    /// What About reports.
    pub about: About,
    /// What the estimation cache holds.
    pub cache: EstimationCache,
}

/// Load everything the window shows, on the runtime.
async fn load(
    database: &DatabaseConnection,
    secrets: &dyn autosched_db::secrets::Secrets,
    path: Option<PathBuf>,
) -> Result<Loaded> {
    // The keyring is asked once whether it works at all: the window then says
    // so instead of offering controls that cannot write anywhere.
    let mut keyring = match secrets.check().await {
        Ok(()) => Ok(()),
        Err(error) => Err(error.to_string()),
    };

    let (accounts, keys, keys_keyring) = load_accounts(database, secrets).await?;
    if let Err(error) = keys_keyring {
        keyring = Err(error);
    }
    let about = about(database, path).await?;
    let cache = cache(database).await?;
    Ok(Loaded {
        accounts,
        keys,
        keyring,
        about,
        cache,
    })
}

/// The cache statistics of the estimation pipeline (spec 12 §2).
async fn cache(database: &DatabaseConnection) -> Result<EstimationCache> {
    let model = repo::estimates::active_artifact(database)
        .await?
        .map(|row| ModelSummary {
            version: row.version,
            samples: usize::try_from(row.n_samples).unwrap_or(0),
            report: serde_json::from_str(&row.metrics_json).ok(),
        });
    Ok(EstimationCache {
        aspects: repo::estimates::aspects(database).await?.len(),
        embeddings: repo::estimates::embeddings(database).await?.len(),
        model,
    })
}

/// The accounts of the database and the keyring names that hold a secret.
///
/// The keyring is asked only *whether* a name is set: the window never reads a
/// secret back into a form. A keyring that cannot answer leaves its accounts
/// without a key, so the form offers to paste one.
pub(super) async fn load_accounts(
    database: &DatabaseConnection,
    secrets: &dyn autosched_db::secrets::Secrets,
) -> Result<(Accounts, HashSet<String>, std::result::Result<(), String>)> {
    let mut keys = HashSet::new();
    let mut keyring: std::result::Result<(), String> = Ok(());

    // Ask the keyring whether `name` is set, recording a failure.
    macro_rules! ask {
        ($name:expr) => {
            match secrets.has($name).await {
                Ok(true) => {
                    keys.insert($name.to_owned());
                    true
                }
                Ok(false) => false,
                Err(error) => {
                    keyring = Err(error.to_string());
                    false
                }
            }
        };
    }

    for field in Field::ALL {
        if let Some(name) = field.secret_name() {
            ask!(name);
        }
    }

    let mut accounts = Accounts::default();
    let mut drafts = Vec::new();
    let mut rows = Vec::new();
    for row in &repo::accounts::linear(database).await? {
        let account = AccountRef {
            kind: AccountKind::Linear,
            id: row.id,
        };
        let name = AccountKind::Linear.secret_name(row.id);
        let has_key = ask!(&name);
        rows.push(account);
        drafts.push((account, AccountDraft::of_linear(row, has_key)));
    }
    accounts.replace(AccountKind::Linear, rows, drafts);

    let mut drafts = Vec::new();
    let mut rows = Vec::new();
    for row in &repo::accounts::everhour(database).await? {
        let account = AccountRef {
            kind: AccountKind::Everhour,
            id: row.id,
        };
        let name = AccountKind::Everhour.secret_name(row.id);
        let has_key = ask!(&name);
        rows.push(account);
        drafts.push((account, AccountDraft::of_everhour(row, has_key)));
    }
    accounts.replace(AccountKind::Everhour, rows, drafts);

    Ok((accounts, keys, keyring))
}

/// The facts the About section shows (spec 12 §2): the database file, its
/// size, and how much is in it.
async fn about(database: &DatabaseConnection, path: Option<PathBuf>) -> Result<About> {
    let bytes = match &path {
        Some(path) => std::fs::metadata(path).ok().map(|meta| meta.len()),
        None => None,
    };
    Ok(About {
        path,
        bytes,
        issues: repo::issues::list(database).await?.len(),
        buckets: repo::buckets::list(database).await?.len(),
        placements: repo::placements::list(database).await?.len(),
        intervals: repo::worklog::intervals(database).await?.len(),
        linear_accounts: repo::accounts::linear(database).await?.len(),
        everhour_accounts: repo::accounts::everhour(database).await?.len(),
    })
}

/// `text` as one line of at most `limit` characters, with an ellipsis when it
/// was longer.
///
/// Every message the window shows under a control comes from a chain of errors
/// or from a service: those can be several lines long, and a status line is not
/// a log viewer.
pub(super) fn one_line(text: &str, limit: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(limit) {
        Some((index, _)) => format!("{}…", &text[..index]),
        None => text,
    }
}

/// The key of one account control.
pub(super) fn account_key(account: AccountRef, part: &str) -> String {
    format!("{}.{}.{part}", account.kind.key(), account.id)
}

/// The key of one remote-machine control.
pub(super) fn remote_key(index: usize, part: &str) -> String {
    format!("work_reports.remote.{index}.{part}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn linear_row(id: i32, viewer: Option<(&str, &str)>) -> LinearAccountRow {
        LinearAccountRow {
            id,
            name: format!("Account {id}"),
            enabled: true,
            base_url: "https://api.linear.app/graphql".to_owned(),
            workspace_id: Some("workspace-1".to_owned()),
            workspace_url_key: Some("offworld".to_owned()),
            viewer_id: viewer.map(|(id, _)| id.to_owned()),
            viewer_name: viewer.map(|(_, name)| name.to_owned()),
            created_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        }
    }

    #[test]
    fn a_message_is_folded_into_one_short_line() {
        assert_eq!(one_line("a\nb   c", 80), "a b c");
        assert_eq!(one_line("abcdef", 3), "abc…");
    }

    #[test]
    fn an_account_control_key_names_the_account_and_the_control() {
        let account = AccountRef {
            kind: AccountKind::Linear,
            id: 3,
        };
        assert_eq!(account_key(account, "name"), "linear.3.name");
        assert_eq!(
            account_input_id(account, "name").to_string(),
            "settings-account-field-linear.3.name"
        );
        assert_eq!(
            account_button_id(account, "test").to_string(),
            "settings-account-test-linear.3"
        );
        assert_eq!(remote_key(1, "ssh"), "work_reports.remote.1.ssh");
    }

    #[test]
    fn a_linear_draft_shows_the_detected_workspace_and_viewer_read_only() {
        let draft = AccountDraft::of_linear(&linear_row(1, Some(("user-me", "Rémy"))), true);
        assert_eq!(draft.workspace.as_deref(), Some("offworld"));
        assert_eq!(draft.detected.as_deref(), Some("Rémy (user-me)"));
        assert!(draft.has_key);
        assert_eq!(draft.typed_key, None);

        let mut undetected = linear_row(2, None);
        undetected.workspace_url_key = None;
        let undetected = AccountDraft::of_linear(&undetected, false);
        assert_eq!(undetected.workspace, None);
        assert_eq!(undetected.detected, None);
        assert!(!undetected.has_key);
    }

    #[test]
    fn a_draft_never_prints_the_key_that_was_typed() {
        let mut draft = AccountDraft::of_linear(&linear_row(1, None), false);
        draft.typed_key = Some("lin_api_secret".to_owned());
        let printed = format!("{draft:?}");
        assert!(!printed.contains("lin_api_secret"), "printed {printed}");
        assert!(printed.contains("<typed>"), "printed {printed}");
    }

    #[test]
    fn replacing_a_list_keeps_the_drafts_of_the_rows_that_stay() {
        let mut accounts = Accounts::default();
        let first = AccountRef {
            kind: AccountKind::Linear,
            id: 1,
        };
        let second = AccountRef {
            kind: AccountKind::Linear,
            id: 2,
        };
        accounts.replace(
            AccountKind::Linear,
            vec![first],
            vec![(first, AccountDraft::of_linear(&linear_row(1, None), false))],
        );
        accounts.replace(
            AccountKind::Linear,
            vec![second],
            vec![(second, AccountDraft::of_linear(&linear_row(2, None), false))],
        );
        assert_eq!(accounts.of_kind(AccountKind::Linear), &[second]);
        assert!(accounts.draft(first).is_none(), "the removed row is gone");
        assert!(accounts.draft(second).is_some());
    }

    #[test]
    fn an_account_lives_in_the_section_that_lists_it() {
        assert_eq!(AccountKind::Linear.section(), SettingsSection::Linear);
        assert_eq!(AccountKind::Everhour.section(), SettingsSection::Everhour);
    }

    #[test]
    fn the_keyring_names_of_the_accounts_follow_the_spec() {
        assert_eq!(AccountKind::Linear.secret_name(4), "linear/4");
        assert_eq!(AccountKind::Everhour.secret_name(4), "everhour/4");
        assert_eq!(
            AccountKind::Linear.default_base_url(),
            "https://api.linear.app/graphql"
        );
        assert_eq!(
            AccountKind::Everhour.default_base_url(),
            "https://api.everhour.com"
        );
    }
}
