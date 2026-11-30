//! What the Settings window's buttons do: add, save, test and remove accounts,
//! the section Test buttons, and About's "Open data folder"
//! (`docs/spec/12-application.md` §2).
//!
//! Every action follows the same shape: take the values the *form* shows, spawn
//! the work on the runtime, and report the outcome on the card or form it
//! belongs to — never only in a log (spec 12 §4).

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use autosched_db::repo;
use autosched_db::secrets::Secrets;
use autosched_db::settings::RemoteMachine;
use futures::channel::oneshot;
use gpui_kit::component::dialog::{DialogButtonProps, DialogContent};
use gpui_kit::component::{Sizable as _, WindowExt as _, button::Button};
use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
};

use crate::connections::{EverhourUser, LinearViewer};
use crate::jobs::backup::Generation;
use crate::jobs::{JobId, Outcome};
use crate::machines::Machine;
use crate::services::DataChanged;
use crate::settings::SettingsSection;
use crate::settings::window::{
    AccountKind, AccountRef, PluginState, Plugins, SettingsWindow, Status, StatusKey, one_line,
    restore_generation_id,
};

/// What **Restore…** does to the database in use, in one sentence: the object
/// and the verb, and the two facts a user needs before agreeing (spec 12 §2,
/// spec 07 §Restore).
fn restore_note(target: &str) -> String {
    format!(
        "Restoring replaces {target}. The file in use is kept as a .bak, and Autosched starts again on the restored one."
    )
}

/// The label of one **Restore…** row (spec 07 §Restore): the verb, the
/// generation, when its newest object was written and how big its snapshot is —
/// the facts the listing holds and nothing else. A generation whose snapshot the
/// bucket does not hold names the facts there are rather than a size it does not
/// have.
fn restore_label(generation: &Generation, tz: chrono_tz::Tz) -> String {
    let mut label = format!(
        "Restore {} · {}",
        generation.id,
        crate::text::stamp(generation.newest_at, tz),
    );
    if let Some(bytes) = generation.snapshot_bytes {
        label.push_str(&format!(" · {}", crate::text::file_size(bytes)));
    }
    label
}

impl SettingsWindow {
    /// Follow the manual runs the Settings window asks for: the backup
    /// section reports the backup runs, the Work reports section the plugin
    /// install and the history import, the Estimation section the training.
    /// A successful restore ends the process — the composition root starts
    /// again on the restored database (spec 12 §2: "reopens").
    pub(super) fn follow_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut events = self.services.jobs().subscribe();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let job = event.job();
                if !matches!(
                    job,
                    JobId::Backup
                        | JobId::Restore
                        | JobId::PluginInstall
                        | JobId::HistoryImport
                        | JobId::TrainOnHistory
                ) {
                    continue;
                }
                let restored =
                    matches!(job, JobId::Restore) && matches!(event.outcome(), Outcome::Ok { .. });
                let status = match event.outcome() {
                    Outcome::Ok { summary } => Status::Done(summary.clone()),
                    Outcome::Failed { message, hint } => Status::Failed(match hint {
                        Some(hint) => format!("{message} — {hint}"),
                        None => message.clone(),
                    }),
                };
                let key = StatusKey::Section(job.section());
                if this
                    .update_in(cx, |view, _, cx| {
                        view.set_status(key, status.clone(), cx);
                        // An install changed a machine, an import changed the
                        // history, a training warmed the caches: the section
                        // reads its facts again instead of showing what was
                        // true before the run (spec 05 §3, §4; spec 06 §7).
                        match job {
                            JobId::HistoryImport => {
                                // A machine that cannot be reached takes its
                                // ten-second timeout to answer, so the line
                                // reports the run that just finished *now*, and
                                // the read below replaces it with what the
                                // database recorded (spec 05 §4).
                                if let Status::Done(summary) = &status {
                                    view.last_import = Some((view.services.now(), summary.clone()));
                                }
                                view.reload_machines(cx);
                            }
                            JobId::PluginInstall => view.reload_machines(cx),
                            JobId::TrainOnHistory => view.reload_call_plan(cx),
                            _ => {}
                        }
                    })
                    .is_err()
                {
                    break;
                }
                if restored {
                    let _ = cx.update(|_, cx: &mut gpui_kit::App| cx.quit());
                }
            }
        })
        .detach();
    }

    /// Add an account of `kind` with a fresh name, then reload the list.
    pub(super) fn add_account(
        &mut self,
        kind: AccountKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = format!("{} account", kind.label());
        let base_url = kind.default_base_url().to_owned();
        let now = self.services.now();
        let database = self.services.database().clone();

        let key = StatusKey::Section(kind.section());
        self.set_status(key, Status::Working("Adding…".to_owned()), cx);

        let receiver = self.services.spawn(async move {
            match kind {
                AccountKind::Linear => {
                    repo::accounts::create_linear(&database, &name, &base_url, now).await?;
                }
                AccountKind::Everhour => {
                    repo::accounts::create_everhour(&database, &name, &base_url, now).await?;
                }
            }
            Ok::<_, anyhow::Error>(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await.map(|_| "Account added.".to_owned());
            let _ = this.update_in(cx, |view, window, cx| {
                view.report(key, result, cx);
                // The account changes the issue graph the pages load (its
                // viewer is "me", spec 13) *and* the set of background jobs
                // (spec 12 §5): both must not keep showing the state a
                // database without accounts is in.
                view.services.notify(DataChanged::Settings);
                view.reload_accounts(window, cx);
            });
        })
        .detach();
    }

    /// Write the account's form: name, endpoint, enabled, and the typed key.
    pub(super) fn save_account(
        &mut self,
        account: AccountRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.accounts.draft(account).cloned() else {
            return;
        };
        if draft.name.trim().is_empty() {
            self.set_status(
                StatusKey::Account(account),
                Status::Failed("Give the account a name.".to_owned()),
                cx,
            );
            return;
        }

        let key = StatusKey::Account(account);
        self.set_status(key, Status::Working("Saving…".to_owned()), cx);

        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let name = account.kind.secret_name(account.id);
        let typed_key = draft.typed_key.clone();
        let receiver = self.services.spawn(async move {
            if let Some(key) = &typed_key {
                secrets.set(&name, key).await?;
            }
            match account.kind {
                AccountKind::Linear => {
                    repo::accounts::update_linear(
                        &database,
                        account.id,
                        &draft.name,
                        &draft.base_url,
                        draft.enabled,
                    )
                    .await?;
                }
                AccountKind::Everhour => {
                    repo::accounts::update_everhour(
                        &database,
                        account.id,
                        &draft.name,
                        &draft.base_url,
                        draft.enabled,
                    )
                    .await?;
                }
            }
            Ok::<_, anyhow::Error>(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await.map(|_| "Account saved.".to_owned());
            let _ = this.update_in(cx, |view, window, cx| {
                view.report(key, result, cx);
                // A renamed, re-pointed or disabled account is a changed
                // configuration: the pages reload and the job set follows
                // (spec 12 §2).
                view.services.notify(DataChanged::Settings);
                view.reload_accounts(window, cx);
            });
        })
        .detach();
    }

    /// Run the account's client against the form's values.
    ///
    /// The key is the one the user typed, or the one the keyring holds. The
    /// check never writes a key: `save_account` does that. What it stores is
    /// what the service reported about itself (the detected user, spec 12 §2).
    pub(super) fn test_account(
        &mut self,
        account: AccountRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.accounts.draft(account).cloned() else {
            return;
        };
        let key = StatusKey::Account(account);
        self.set_status(key, Status::Working("Connecting…".to_owned()), cx);

        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let connections = self.services.connections().clone();
        let secret_name = account.kind.secret_name(account.id);
        let typed = draft.typed_key.clone();
        let base_url = draft.base_url.clone();

        let receiver = self.services.spawn(async move {
            let Some(key) = key_for(secrets.as_ref(), typed, &secret_name).await? else {
                bail!("no API key is stored for this account: paste one and save");
            };
            match account.kind {
                AccountKind::Linear => {
                    let viewer: LinearViewer = connections.linear(&base_url, &key).await?;
                    repo::accounts::set_linear_viewer(
                        &database,
                        account.id,
                        &viewer.id,
                        &viewer.name,
                    )
                    .await?;
                    // The workspace is what makes the account identifiable
                    // among several (spec 12 §2, spec 13).
                    repo::accounts::set_linear_workspace(
                        &database,
                        account.id,
                        &viewer.workspace_id,
                        &viewer.workspace_url_key,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(connected(viewer.name.as_str(), &viewer.id))
                }
                AccountKind::Everhour => {
                    let user: EverhourUser = connections.everhour(&base_url, &key).await?;
                    repo::accounts::set_everhour_user(&database, account.id, &user.id, &user.name)
                        .await?;
                    Ok(connected(user.name.as_str(), &user.id))
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.report(key, result, cx);
                // A renamed, re-pointed or disabled account is a changed
                // configuration: the pages reload and the job set follows
                // (spec 12 §2).
                view.services.notify(DataChanged::Settings);
                view.reload_accounts(window, cx);
            });
        })
        .detach();
    }

    /// Ask before deleting an account: the confirmation names what goes with
    /// it (`docs/spec/13`: the cached tickets leave, the work history stays).
    pub(super) fn confirm_remove_account(
        &mut self,
        account: AccountRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.accounts.draft(account).cloned() else {
            return;
        };
        let issues = self.about.as_ref().map(|about| about.issues).unwrap_or(0);
        let description = match account.kind {
            AccountKind::Linear => format!(
                "Deleting \"{}\" removes the {} tickets cached from it and their triage \
                 state. Work reports and estimates stay.",
                draft.name, issues
            ),
            AccountKind::Everhour => format!(
                "Deleting \"{}\" removes the account and its API key. Nothing is exported \
                 from Autosched yet.",
                draft.name
            ),
        };

        let title = format!("Delete \"{}\"?", draft.name);
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .title(title.clone())
                .description(description.clone())
                .confirm()
                .ok_text("Delete")
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| view.remove_account(account, window, cx));
                    }
                    true
                })
        });
    }

    /// Delete the account and its API key, then reload the list.
    pub(super) fn remove_account(
        &mut self,
        account: AccountRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = StatusKey::Account(account);
        self.set_status(key, Status::Working("Deleting…".to_owned()), cx);

        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let name = account.kind.secret_name(account.id);
        let receiver = self.services.spawn(async move {
            match account.kind {
                AccountKind::Linear => repo::accounts::delete_linear(&database, account.id).await?,
                AccountKind::Everhour => {
                    repo::accounts::delete_everhour(&database, account.id).await?
                }
            }
            secrets.delete(&name).await?;
            Ok::<_, anyhow::Error>(())
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver)
                .await
                .map(|_| "Account deleted.".to_owned());
            let _ = this.update_in(cx, |view, window, cx| {
                view.report(StatusKey::Section(account.kind.section()), result, cx);
                // The account is gone: so is its sync job (spec 12 §5).
                view.services.notify(DataChanged::Settings);
                view.reload_accounts(window, cx);
            });
        })
        .detach();
    }

    /// Forget the account's key in the keyring.
    pub(super) fn clear_account_key(
        &mut self,
        account: AccountRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let secrets = self.services.secrets().clone();
        let name = account.kind.secret_name(account.id);
        let receiver = self.services.spawn(async move {
            secrets.delete(&name).await?;
            Ok::<_, anyhow::Error>(())
        });

        let key = StatusKey::Account(account);
        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver)
                .await
                .map(|_| "API key removed.".to_owned());
            let _ = this.update_in(cx, |view, window, cx| {
                view.report(key, result, cx);
                // A renamed, re-pointed or disabled account is a changed
                // configuration: the pages reload and the job set follows
                // (spec 12 §2).
                view.services.notify(DataChanged::Settings);
                view.reload_accounts(window, cx);
            });
        })
        .detach();
    }

    /// Load the accounts again (after a write, or a Test that stored a detected
    /// user).
    pub(super) fn reload_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let database = self.services.database().clone();
        let secrets = self.services.secrets().clone();
        let receiver = self
            .services
            .spawn(async move { super::window::load_accounts(&database, secrets.as_ref()).await });

        cx.spawn_in(window, async move |this, cx| {
            let loaded = outcome(receiver).await;
            let _ = this.update_in(cx, |view, window, cx| match loaded {
                Ok((accounts, keys, keyring)) => {
                    view.accounts = accounts;
                    view.keyring_keys = keys;
                    view.keyring = keyring;
                    view.rebuild_inputs(window, cx);
                }
                Err(error) => {
                    tracing::error!(%error, "cannot reload the accounts");
                    let section = view.section;
                    view.set_status(StatusKey::Section(section), Status::Failed(error), cx);
                }
            });
        })
        .detach();
    }

    /// Load what the Work reports section reports about the machines
    /// (`docs/spec/05-work-reports.md` §3, §4): what the plugin config of each
    /// enables, whether an OpenCode there really loaded it, and what the last
    /// history import did.
    ///
    /// This is a *read* of the machines: the rows say what is really configured
    /// and really loaded, so "not configured" and "not loaded yet" are facts
    /// and not placeholders.
    pub(super) fn reload_machines(&mut self, cx: &mut Context<Self>) {
        // A demo runs no command on a machine and draws no machine group: the
        // read would only report the refusal (spec 09 §Demo dataset).
        if self.services.is_demo() {
            return;
        }
        let clients = self.services.clients();
        let database = self.services.database().clone();
        let config_dir = self.services.config_dir().to_path_buf();
        let data_dir = self.services.data_dir().to_path_buf();
        let machine_name = self.draft.work_reports.machine_name.trim().to_owned();
        let mut machines = vec![Machine::Local];
        machines.extend(
            self.draft
                .work_reports
                .remote
                .iter()
                .cloned()
                .map(Machine::Remote),
        );

        let receiver = self.services.spawn(async move {
            let mut states = Vec::with_capacity(machines.len());
            for machine in &machines {
                let shell = clients.machine(machine);
                let config = machine.config_dir(&config_dir);
                let legacy = machine.plugin_dir(&config_dir);
                let root = machine.reports_root(&data_dir, &machine_name);
                states.push(
                    match autosched_worklog::read_plugin(shell.as_ref(), &config, &legacy, &root)
                        .await
                    {
                        Ok(plugin) => PluginState::Reported(plugin),
                        Err(error) => {
                            PluginState::Unreachable(one_line(&format!("{error:#}"), 200))
                        }
                    },
                );
            }
            let last = repo::jobs::latest_ok(&database, &JobId::HistoryImport.key()).await?;
            Ok::<_, anyhow::Error>((states, last))
        });

        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(one_line(&format!("{error:#}"), 200)),
                Err(_) => Err("the task that reads the machines stopped".to_owned()),
            };
            let _ = this.update(cx, |view, cx| {
                match outcome {
                    Ok((states, last)) => {
                        view.plugins = Plugins::new(states);
                        view.last_import = last.map(|run| {
                            (
                                run.finished_at.unwrap_or(run.started_at),
                                run.summary().unwrap_or_default(),
                            )
                        });
                    }
                    Err(error) => {
                        tracing::error!(%error, "cannot read the machines");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Load the paid calls the next estimation run would make
    /// (`docs/spec/06-estimation.md` §0): what **Train on history** shows
    /// before it runs.
    pub(super) fn reload_call_plan(&mut self, cx: &mut Context<Self>) {
        let database = self.services.database().clone();
        // The models the *form* shows, so the preview follows an edit that has
        // not been saved yet.
        let estimation = self.draft.estimation.clone();
        let receiver = self.services.spawn(async move {
            autosched_estimate::plan_calls(
                &database,
                &estimation.chat_model,
                &estimation.embedding_model,
                estimation.max_calls_per_run,
            )
            .await
            .map_err(|error| one_line(&format!("{error:#}"), 200))
        });

        cx.spawn(async move |this, cx| {
            let plan = match receiver.await {
                Ok(plan) => plan,
                Err(_) => Err("the task that plans the run stopped".to_owned()),
            };
            let _ = this.update(cx, |view, cx| {
                view.call_plan = Some(plan);
                cx.notify();
            });
        })
        .detach();
    }

    /// **Install plugin** (spec 05 §3): copy the plugin this build carries onto
    /// `machine`.
    pub(super) fn install_plugin(&mut self, machine: &Machine, cx: &mut Context<Self>) {
        self.services.jobs().install_plugin(machine.clone());
        self.set_status(
            StatusKey::Section(SettingsSection::WorkReports),
            Status::Working(format!("Installing the plugin on {}…", machine.label())),
            cx,
        );
    }

    /// **Import history** (spec 05 §4): backfill every machine, then ingest.
    pub(super) fn import_history(&mut self, cx: &mut Context<Self>) {
        self.services.jobs().import_history();
        self.set_status(
            StatusKey::Section(SettingsSection::WorkReports),
            Status::Working("Importing the history…".to_owned()),
            cx,
        );
    }

    /// **Train on history** (spec 06 §7): fetch what the history names, then
    /// estimate.
    pub(super) fn train_on_history(&mut self, cx: &mut Context<Self>) {
        self.services.jobs().train_on_history();
        self.set_status(
            StatusKey::Section(SettingsSection::Estimation),
            Status::Working("Training on the history…".to_owned()),
            cx,
        );
    }

    // ----- the section Test buttons ---------------------------------------

    /// Send one chat call to the configured OpenRouter model.
    pub(super) fn test_estimation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = StatusKey::Section(SettingsSection::Estimation);
        self.set_status(key, Status::Working("Connecting…".to_owned()), cx);

        let secrets = self.services.secrets().clone();
        let connections = self.services.connections().clone();
        let base_url = self.draft.estimation.base_url.clone();
        let model = self.draft.estimation.chat_model.clone();
        let typed = self
            .typed_secrets
            .get(autosched_db::settings::secret::OPENROUTER)
            .cloned();

        let receiver = self.services.spawn(async move {
            let secret = autosched_db::settings::secret::OPENROUTER;
            let Some(key) = key_for(secrets.as_ref(), typed, secret).await? else {
                bail!("no OpenRouter API key is set: paste one and save");
            };
            let reply = connections.openrouter(&base_url, &key, &model).await?;
            Ok::<_, anyhow::Error>(format!(
                "Connected: {model} answered {}",
                one_line(&reply, 80)
            ))
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await;
            let _ = this.update_in(cx, |view, _window, cx| view.report(key, result, cx));
        })
        .detach();
    }

    /// List the backup prefix with the form's credentials.
    pub(super) fn test_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = StatusKey::Section(SettingsSection::Backup);
        self.set_status(key, Status::Working("Connecting…".to_owned()), cx);

        let secrets = self.services.secrets().clone();
        let connections = self.services.connections().clone();
        let backup = self.draft.backup.clone();
        let typed_access = self
            .typed_secrets
            .get(autosched_db::settings::secret::BACKUP_ACCESS_KEY)
            .cloned();
        let typed_secret = self
            .typed_secrets
            .get(autosched_db::settings::secret::BACKUP_SECRET_KEY)
            .cloned();

        let receiver = self.services.spawn(async move {
            use autosched_db::settings::secret;
            let access = key_for(secrets.as_ref(), typed_access, secret::BACKUP_ACCESS_KEY).await?;
            let secret = key_for(secrets.as_ref(), typed_secret, secret::BACKUP_SECRET_KEY).await?;
            let (Some(access), Some(secret)) = (access, secret) else {
                bail!("set the access key and the secret key first");
            };
            let objects = connections.backup(&backup, &access, &secret).await?;
            Ok::<_, anyhow::Error>(format!(
                "Connected: {objects} object(s) under {}/ in {}",
                backup.prefix, backup.bucket
            ))
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await;
            let _ = this.update_in(cx, |view, _window, cx| view.report(key, result, cx));
        })
        .detach();
    }

    /// **Back up now** (spec 12 §2): ship what is pending, through the runner,
    /// so the run is in Activity and the status panel too.
    pub(super) fn back_up_now(&mut self, cx: &mut Context<Self>) {
        self.services.jobs().run_now(JobId::Backup);
        self.set_status(
            StatusKey::Section(SettingsSection::Backup),
            Status::Working("Backing up…".to_owned()),
            cx,
        );
    }

    /// **Restore…** (spec 12 §2): offer the generations the bucket holds.
    ///
    /// The generations are read on the runtime; when the answer is there, the
    /// dialog names the action, its object and what it does to the database in
    /// use (spec 07 §Restore): restoring replaces the file, keeps the old one
    /// as `.bak`, and Autosched starts again on the restored one.
    pub(super) fn open_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = StatusKey::Section(SettingsSection::Backup);
        self.set_status(key, Status::Working("Reading the backup…".to_owned()), cx);
        let receiver = self.services.jobs().generations();

        cx.spawn_in(window, async move |this, cx| {
            let generations = match receiver.await {
                Ok(Ok(generations)) => generations,
                Ok(Err(error)) => {
                    let message = format!("{error:#}");
                    let _ = this.update_in(cx, |view, _, cx| {
                        view.set_status(key, Status::Failed(message), cx);
                    });
                    return;
                }
                Err(_) => {
                    let _ = this.update_in(cx, |view, _, cx| {
                        view.set_status(
                            key,
                            Status::Failed("the generations could not be read".to_owned()),
                            cx,
                        );
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |view, window, cx| {
                view.set_status(
                    key,
                    Status::Done(match generations.len() {
                        0 => "the bucket holds no generation".to_owned(),
                        1 => "1 generation in the bucket".to_owned(),
                        count => format!("{count} generations in the bucket"),
                    }),
                    cx,
                );
                view.restore_dialog(generations, window, cx);
            });
        })
        .detach();
    }

    /// The dialog of **Restore…**: one row per generation, each naming the
    /// verb, the generation and the two facts that tell one generation from
    /// another — when its newest object was written and how big its snapshot is
    /// (spec 07 §Restore: two generations of the same second differ only in a
    /// random suffix, so the id alone is nothing to choose on).
    fn restore_dialog(
        &mut self,
        generations: Vec<Generation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let tz = crate::views::timezone(&self.services.settings());
        let target = self
            .services
            .database_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "the database in use".to_owned());
        window.open_dialog(cx, move |dialog, _, _| {
            let empty = generations.is_empty();
            let rows = {
                let generations = generations.clone();
                let view = view.clone();
                move || -> Vec<AnyElement> {
                    generations
                        .iter()
                        .map(|generation| {
                            let view = view.clone();
                            let chosen = generation.id.clone();
                            let label = restore_label(generation, tz);
                            Button::new(restore_generation_id(&generation.id))
                                .outline()
                                .small()
                                .label(SharedString::from(label))
                                .on_click(move |_, window, cx| {
                                    let chosen = chosen.clone();
                                    let _ = view.update(cx, |view, cx| {
                                        view.restore_now(chosen, cx);
                                    });
                                    window.close_dialog(cx);
                                })
                                .into_any_element()
                        })
                        .collect()
                }
            };

            dialog
                .title("Restore from backup")
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .ok_text("Close")
                        .cancel_text("Cancel"),
                )
                .content(move |_, _, _| {
                    DialogContent::new().gap_2().children(match empty {
                        true => vec![
                            div()
                                .text_sm()
                                .child("The bucket holds no generation to restore.")
                                .into_any_element(),
                        ],
                        false => rows(),
                    })
                })
                .footer(
                    div()
                        .text_xs()
                        .child(SharedString::from(restore_note(&target))),
                )
        });
    }

    /// Run the restore of `generation` through the runner.
    fn restore_now(&mut self, generation: String, cx: &mut Context<Self>) {
        self.services.jobs().restore(Some(generation));
        self.set_status(
            StatusKey::Section(SettingsSection::Backup),
            Status::Working("Restoring…".to_owned()),
            cx,
        );
    }

    /// Add an empty remote machine to the form.
    pub(super) fn add_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.work_reports.remote.push(RemoteMachine {
            path: "~/.local/share/autosched/work-reports".to_owned(),
            ..Default::default()
        });
        self.remote_errors.clear();
        self.rebuild_inputs(window, cx);
        cx.notify();
    }

    /// Remove remote machine `index` from the form.
    pub(super) fn remove_remote(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index < self.draft.work_reports.remote.len() {
            self.draft.work_reports.remote.remove(index);
        }
        // The indexes of the rows below shifted: what an old row refused to
        // parse is not an error of the row that took its place.
        self.remote_errors.clear();
        self.rebuild_inputs(window, cx);
        cx.notify();
    }

    /// List the work reports of remote machine `index` over `ssh`.
    pub(super) fn test_remote(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(machine) = self.draft.work_reports.remote.get(index).cloned() else {
            return;
        };
        let key = StatusKey::Remote(index);
        self.set_status(key, Status::Working("Connecting…".to_owned()), cx);

        let connections = self.services.connections().clone();
        let receiver = self.services.spawn(async move {
            let check = connections.reports(&machine).await?;
            Ok::<_, anyhow::Error>(match check.files {
                0 => "Connected: no work reports there yet (install the plugin on that machine)"
                    .to_owned(),
                files => format!(
                    "Connected: {files} report file(s), {} kB",
                    check.bytes / 1024
                ),
            })
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = outcome(receiver).await;
            let _ = this.update_in(cx, |view, _window, cx| view.report(key, result, cx));
        })
        .detach();
    }

    // ----- About ----------------------------------------------------------

    /// Open the folder the database lives in, in the desktop's file manager.
    ///
    /// Only the About section draws the control that calls this, and only when
    /// the database *is* a file: there is no folder to open for one in memory.
    pub(super) fn open_data_folder(
        &mut self,
        folder: PathBuf,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = self.services.spawn(async move {
            std::process::Command::new("xdg-open")
                .arg(&folder)
                .spawn()
                .with_context(|| format!("cannot open {}", folder.display()))?;
            Ok::<_, anyhow::Error>(format!("Opened {}", folder.display()))
        });

        let key = StatusKey::Section(SettingsSection::About);
        cx.spawn(async move |this, cx| {
            let result = outcome(receiver).await;
            let _ = this.update(cx, |view, cx| view.report(key, result, cx));
        })
        .detach();
    }

    /// Report the outcome of an action on `key`.
    fn report(
        &mut self,
        key: StatusKey,
        result: std::result::Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        let status = match result {
            Ok(message) => Status::Done(message),
            Err(error) => Status::Failed(error),
        };
        self.set_status(key, status, cx);
    }
}

/// The secret a Test button runs with: what the user typed and has not saved
/// yet, or what the store holds.
///
/// `None` is "there is no key": the button then refuses to run, in its own
/// words, because a check without a key would only report the missing key.
async fn key_for(store: &dyn Secrets, typed: Option<String>, name: &str) -> Result<Option<String>> {
    let key = match typed {
        Some(typed) => Some(typed),
        None => store.get(name).await?,
    };
    Ok(key.filter(|key| !key.trim().is_empty()))
}

/// Await a task's result; an error keeps its whole chain, on one line
/// (`docs/spec/12` §4).
async fn outcome<T>(receiver: oneshot::Receiver<Result<T>>) -> std::result::Result<T, String> {
    match receiver.await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(one_line(&format!("{error:#}"), 400)),
        Err(_) => Err("the task stopped before it reported".to_owned()),
    }
}

/// "Connected as Rémy (user-me)".
fn connected(name: &str, id: &str) -> String {
    if name.trim().is_empty() {
        format!("Connected as {id}")
    } else {
        format!("Connected as {name} ({id})")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_connected_message_names_the_user_when_the_service_reported_one() {
        assert_eq!(connected("Rémy", "user-me"), "Connected as Rémy (user-me)");
        assert_eq!(connected("", "42"), "Connected as 42");
    }

    #[tokio::test]
    async fn a_key_is_what_the_form_holds_or_what_the_store_has() {
        let store = autosched_db::secrets::MemorySecrets::new();
        store.set("linear/1", "stored-key").await.unwrap();

        // The typed key wins: a Test button tests what the user sees.
        assert_eq!(
            key_for(&store, Some("typed-key".to_owned()), "linear/1")
                .await
                .unwrap(),
            Some("typed-key".to_owned())
        );
        assert_eq!(
            key_for(&store, None, "linear/1").await.unwrap(),
            Some("stored-key".to_owned())
        );
        // Blank text is not a key, and a name without a secret is not one
        // either.
        assert_eq!(
            key_for(&store, Some("   ".to_owned()), "linear/1")
                .await
                .unwrap(),
            None
        );
        assert_eq!(key_for(&store, None, "linear/2").await.unwrap(), None);
    }
}
