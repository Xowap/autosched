//! What the Settings window draws (`docs/spec/12-application.md` §2): the title
//! bar, the left list of sections, the form of the active one, and the status
//! line under it.
//!
//! The sections that edit a stored `config.<section>` value (General, Work
//! hours, Work reports, Estimation, Scheduling, Backup, Everhour) are rendered
//! from [`Field`]; the account lists and About have a render method of their
//! own.

use chrono::{DateTime, Datelike as _, Duration, Utc};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme as _, Collapsible, Sizable as _, StyledExt as _, TitleBar,
    button::{Button, ButtonVariants as _},
    form::{Field as FormField, v_form},
    h_flex,
    input::{Input, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    select::Select,
    sidebar::{Sidebar, SidebarCollapsible, SidebarItem, SidebarMenuItem},
    spinner::Spinner,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, base::TestSupportExt as _, div, prelude::FluentBuilder as _, rems,
};

use autosched_core::schedule::StrategyPreset;
use autosched_core::workhours::available_focus_hours;
use autosched_db::Settings;
use autosched_db::settings::Section;

use crate::machines::Machine;
use crate::settings::field::{Field, FieldKind};
use crate::settings::section::{SettingsSection, label_of};
use crate::settings::window::{
    ADD_REMOTE_ID, About, AccountKind, AccountRef, BACKUP_NOW_ID, CALL_PLAN_ID, DEMO_NOTE_ID,
    FORM_ID, IMPORT_HISTORY_ID, INSTALL_PLUGIN_ID, KEYRING_NOTICE_ID, LAST_IMPORT_ID, NAV_ID,
    OPEN_DATA_FOLDER_ID, PLUGIN_STATE_ID, PluginState, Plugins, RESTORE_ID, SETTINGS_WINDOW_ID,
    SettingsWindow, Status, StatusKey, TRAIN_ON_HISTORY_ID, account_button_id, account_card_id,
    account_input_id, account_key, add_id, install_plugin_id, one_line, plugin_state_id,
    remote_error_id, remote_key, remove_remote_id, test_id, test_remote_id,
};
use crate::shell::{ago, space};

/// Element id of the resizable sections | form split (spec 08 §Layout &
/// balance).
const SPLIT_ID: &str = "settings-split";

/// Element id of the Work hours preview line (spec 12 §2: "live preview").
const FOCUS_PREVIEW_ID: &str = "settings-focus-preview";

/// How much of a store's message the keyring notice shows: a notice band is not
/// a log viewer, and the cause comes first.
const KEYRING_NOTICE_CHARS: usize = 240;

/// What a **demo** shows where the Work reports section's machine groups would
/// be: `--demo` runs no command on the machine it is shown on
/// (`docs/spec/09-testing.md` §Demo dataset), so it installs no plugin and
/// imports no machine's history — the section says so instead of drawing the
/// two controls.
const DEMO_NOTE: &str = "A demo runs no command on a machine: its work reports are the dataset it \
                          was seeded with, and it neither installs the plugin nor imports a machine's \
                          history.";

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that shrank below what the panes hold gives them back the
        // room (spec 08 §Layout & balance).
        self.panes.refit(window, cx);
        let title_bar = self.render_title_bar();
        let nav = self.render_nav(cx);
        let body = self.render_active_section(cx);
        let scroll = self.form_scroll.clone();
        let sections = self.panes.panel(0, window).child(nav);
        let form = self.panes.panel(1, window).child(
            div()
                .id(FORM_ID)
                .test_support()
                .w_full()
                .min_w_0()
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .vertical_scrollbar(&scroll)
                .child(body),
        );

        div()
            .id(SETTINGS_WINDOW_ID)
            // The window's body is its main region: the focused element needs
            // a role of its own, or assistive technology announces the whole
            // window.
            .role(Role::Main)
            .test_support()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(title_bar)
            // The split takes what is left of the window, so a section longer
            // than the window scrolls instead of running off the bottom edge
            // (spec 08 §Layout & balance).
            .child(self.panes.group(SPLIT_ID, vec![sections, form]))
    }
}

/// The sidebar row of one section: the kit's own [`SidebarMenuItem`] under the
/// id the left list needs.
#[derive(Clone)]
struct NavRow {
    section: SettingsSection,
    active: bool,
    view: WeakEntity<SettingsWindow>,
}

impl Collapsible for NavRow {
    fn collapsed(self, _collapsed: bool) -> Self {
        self
    }

    fn is_collapsed(&self) -> bool {
        false
    }
}

impl SidebarItem for NavRow {
    fn render(
        self,
        _id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let section = self.section;
        let view = self.view;
        let row = SidebarMenuItem::new(label_of(section))
            .active(self.active)
            .click_to_open(true)
            .on_click(move |_, _, cx| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |view, cx| view.select_section(section, cx));
                }
            });
        SidebarItem::render(row, section.nav_id(), window, cx)
    }
}

impl SettingsWindow {
    /// The window's title bar (spec 12 §2: the settings are a window of their
    /// own).
    fn render_title_bar(&self) -> impl IntoElement + use<> {
        TitleBar::new().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .font_medium()
                .child(SharedString::from("Settings")),
        )
    }

    /// The left list: one row per section.
    fn render_nav(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        Sidebar::new(NAV_ID)
            // Nothing collapses the list: it carries labels and no icons to
            // fall back on.
            .collapsible(SidebarCollapsible::None)
            // The list fills the pane that holds it: its width is the user's to
            // drag (spec 08 §Layout & balance).
            .w_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .children(SettingsSection::ALL.map(|section| NavRow {
                section,
                active: section == self.section,
                view: view.clone(),
            }))
    }

    /// The header band and the form of the active section.
    fn render_active_section(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let body: AnyElement = match self.section {
            SettingsSection::Linear => self.render_accounts(AccountKind::Linear, cx),
            SettingsSection::Everhour => v_flex()
                .gap(rems(space::SECTION_GAP))
                .w_full()
                .child(self.render_accounts(AccountKind::Everhour, cx))
                .child(self.render_stored_section(Section::Everhour, cx))
                .into_any_element(),
            SettingsSection::About => self.render_about(cx),
            section => self
                .render_stored_section(
                    section
                        .stored()
                        .expect("the account and About sections have no stored settings"),
                    cx,
                )
                .into_any_element(),
        };

        v_flex()
            .id(self.section.body_id())
            .test_support()
            .w_full()
            .min_h_0()
            .child(self.render_header(cx))
            .child(self.render_keyring_notice(cx))
            .child(div().p(rems(space::PAGE_PAD)).w_full().child(body))
    }

    /// The band with the section's name and, when it edits stored settings,
    /// its Save button (spec 12 §2: "validated on save").
    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let section = self.section;
        h_flex()
            .flex_none()
            .items_center()
            .gap(rems(space::BLOCK_GAP))
            .px(rems(space::PAGE_PAD))
            .py(rems(space::BLOCK_GAP))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().font_medium().child(section.label()))
            .child(div().flex_1())
            .when_some(section.stored(), |this, _| {
                this.child(
                    Button::new(section.save_id())
                        .label("Save")
                        .disabled(self.working(StatusKey::Section(section)))
                        .on_click(
                            cx.listener(move |view: &mut SettingsWindow, _, window, cx| {
                                view.save_section(section, window, cx);
                            }),
                        ),
                )
            })
    }

    /// The notice a session without a usable keyring gets
    /// (`docs/spec/12-application.md` §2: the API keys live in the OS keyring).
    ///
    /// It states the cause the store reported and disappears when the keyring
    /// answers: no control is hidden, and nothing pretends a key is stored.
    fn render_keyring_notice(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let message = match &self.keyring {
            Ok(()) => None,
            // The store's own words: it knows whether the service is missing,
            // locked or down.
            Err(error) => Some(one_line(error, KEYRING_NOTICE_CHARS)),
        };
        div()
            .id(KEYRING_NOTICE_ID)
            .test_support()
            .when_some(message, |this, message| {
                this.w_full()
                    .px(rems(space::PAGE_PAD))
                    .py(rems(space::BLOCK_GAP))
                    .text_sm()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_color(cx.theme().warning)
                    .child(message)
            })
    }

    /// The status line of one Save or Test.
    fn render_status(&self, key: StatusKey, cx: &Context<Self>) -> impl IntoElement + use<> {
        let line = match self.status.get(&key) {
            Some(Status::Working(message)) => h_flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(Spinner::new().xsmall())
                .child(message.clone())
                .into_any_element(),
            Some(Status::Done(message)) => div()
                .text_sm()
                .text_color(cx.theme().success)
                .child(message.clone())
                .into_any_element(),
            Some(Status::Failed(message)) => div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(message.clone())
                .into_any_element(),
            None => div().into_any_element(),
        };
        div()
            .id(status_id_of(key))
            .test_support()
            .pt_1()
            .child(line)
    }

    /// One stored settings section, as a form of its fields, with the section's
    /// own actions (spec 12 §2).
    ///
    /// The **Backup** section is the one whose actions come before its fields:
    /// they are what the user opens the section for, and a configured bucket
    /// carries seven fields — at the default 960×680 window a row under them
    /// sits below the fold of a form that scrolls, which is a button nobody
    /// reaches.
    fn render_stored_section(
        &self,
        section: Section,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let backup_off = section == Section::Backup && !self.draft.backup.enabled;
        let key = StatusKey::Section(SettingsSection::from(section));
        // `large` is the form's own rhythm: 4 px between a label and the
        // control it names, 12 px between fields (GPUI Kit, `Form::with_size`).
        let mut form = v_form().large().w_full();
        for field in Field::of(section) {
            form = form.child(self.render_field(field, cx));
        }
        let fields = v_flex()
            .gap(rems(space::SECTION_GAP))
            .w_full()
            .child(form)
            .when(section == Section::WorkHours, |this| {
                this.child(self.render_focus_preview(cx))
            })
            .when(section == Section::Estimation, |this| {
                this.child(self.render_cache(cx))
            })
            .when(section == Section::WorkReports, |this| {
                // A demo runs no command on a machine (spec 09 §Demo dataset):
                // its plugin and its history are not machine facts but the
                // fixture it was seeded with, and the actions that would ask the
                // machine are not drawn (AGENTS.md, "No fake UI").
                match self.services.is_demo() {
                    true => this.child(
                        div()
                            .id(DEMO_NOTE_ID)
                            .test_support()
                            .aria_label(SharedString::from(DEMO_NOTE))
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(DEMO_NOTE)),
                    ),
                    false => this
                        .child(self.render_plugin(cx))
                        .child(self.render_history(cx))
                        .child(self.render_remote_machines(cx)),
                }
            });

        // Backup is the one section whose actions come before its fields (see
        // the doc above): for every other section they close the form.
        let actions_first = section == Section::Backup;
        v_flex()
            .gap(rems(space::SECTION_GAP))
            .w_full()
            .when(actions_first, |this| {
                this.child(self.render_section_actions(section, cx))
                    .child(self.render_status(key, cx))
            })
            .when(backup_off, |this| {
                this.child(
                    Label::new(
                        "The backup is off: nothing is shipped to the bucket, and the \
                         credentials are not needed yet.",
                    )
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
                )
            })
            .child(fields)
            .when(!actions_first, |this| {
                this.child(self.render_section_actions(section, cx))
                    .child(self.render_status(key, cx))
            })
    }

    /// The live preview of the working week (spec 12 §2, Work hours): how many
    /// focus hours are left in the current week.
    fn render_focus_preview(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let preview = focus_hours_left_this_week(&self.draft, self.services.now())
            .map(|hours| format!("focus hours this week: {hours:.1} h"));

        div()
            .id(FOCUS_PREVIEW_ID)
            .test_support()
            .when_some(preview, |this, preview| {
                this.child(
                    Label::new(preview)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
            })
    }

    /// What the estimation pipeline has cached (spec 12 §2).
    fn render_cache(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let rows = match &self.cache {
            Some(cache) => {
                let mut rows = vec![
                    ("Aspects".to_owned(), cache.aspects.to_string()),
                    ("Embeddings".to_owned(), cache.embeddings.to_string()),
                ];
                rows.push(match &cache.model {
                    Some(model) => (
                        "Model".to_owned(),
                        format!("{} · {} samples", model.version, model.samples),
                    ),
                    None => ("Model".to_owned(), "none trained yet".to_owned()),
                });
                if let Some(report) = cache.model.as_ref().and_then(|model| model.report.as_ref())
                    && let Some(method) = report
                        .methods
                        .iter()
                        .find(|metrics| metrics.method == report.selected)
                {
                    rows.push((
                        "Cross-validation".to_owned(),
                        format!(
                            "{} · MAE(ln) {:.3} · median APE {:.1}%",
                            report.n,
                            method.mae_ln,
                            method.median_ape * 100.0
                        ),
                    ));
                }
                rows
            }
            None => vec![("Cache".to_owned(), "loading…".to_owned())],
        };
        v_flex()
            .gap(rems(space::BLOCK_GAP))
            .w_full()
            .child(div().font_medium().child("Cache"))
            .children(rows.into_iter().map(|(label, value)| {
                h_flex()
                    .gap(rems(space::SECTION_GAP))
                    .text_sm()
                    .child(
                        // One lane for the labels, so the values share a column
                        // (Design Guides §Alignment details).
                        div()
                            .w(rems(14.))
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(div().child(value))
            }))
    }

    /// The plugin group of the Work reports section (spec 05 §3): what this
    /// machine holds, and the button that puts it there.
    fn render_plugin(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let name = self.draft.work_reports.machine_name.trim();
        let restart_on = match name.is_empty() {
            true => "this machine".to_owned(),
            false => name.to_owned(),
        };
        let state = plugin_state_text(
            self.plugins.get(Plugins::LOCAL),
            &restart_on,
            self.services.now(),
        );
        let machine = match name.is_empty() {
            true => "This machine".to_owned(),
            false => format!("This machine ({name})"),
        };

        v_flex()
            .gap(rems(space::BLOCK_GAP))
            .w_full()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_medium().child("Plugin"))
                    .child(
                        Button::new(INSTALL_PLUGIN_ID)
                            .outline()
                            .label("Install plugin")
                            .disabled(
                                self.working(StatusKey::Section(SettingsSection::WorkReports)),
                            )
                            .on_click(cx.listener(|view: &mut SettingsWindow, _, _, cx| {
                                view.install_plugin(&Machine::Local, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id(PLUGIN_STATE_ID)
                    .test_support()
                    .aria_label(SharedString::from(format!("{machine}: {state}")))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{machine}: {state}")),
            )
    }

    /// The history group of the Work reports section (spec 05 §4): the
    /// backfill of every machine, then ingestion.
    fn render_history(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let last = match &self.last_import {
            Some((at, summary)) if !summary.is_empty() => format!(
                "Last import {}: {summary}",
                crate::shell::ago(*at, self.services.now())
            ),
            Some((at, _)) => format!(
                "Last import {}",
                crate::shell::ago(*at, self.services.now())
            ),
            None => "No history has been imported yet.".to_owned(),
        };
        let remotes = self.draft.work_reports.remote.len();

        v_flex()
            .gap(rems(space::BLOCK_GAP))
            .w_full()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_medium().child("History"))
                    .child(
                        Button::new(IMPORT_HISTORY_ID)
                            .outline()
                            .label("Import history")
                            .disabled(
                                self.working(StatusKey::Section(SettingsSection::WorkReports)),
                            )
                            .on_click(cx.listener(|view: &mut SettingsWindow, _, _, cx| {
                                view.import_history(cx);
                            })),
                    ),
            )
            .child(
                Label::new(format!(
                    "Rebuilds the work reports from OpenCode's database on {}, \
                     then re-reads the sessions they cover — what an older import \
                     recorded for them does not stay behind.",
                    match remotes {
                        0 => "this machine".to_owned(),
                        1 => "this machine and the remote machine".to_owned(),
                        remotes => format!("this machine and {remotes} remote machines"),
                    }
                ))
                .text_sm()
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .id(LAST_IMPORT_ID)
                    .test_support()
                    .aria_label(SharedString::from(last.clone()))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(last),
            )
    }

    /// The actions of a section: its **Test** button, and the two backup
    /// actions of spec 12 §2 when the backup is on.
    fn render_section_actions(
        &self,
        section: Section,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let backup_off = section == Section::Backup && !self.draft.backup.enabled;
        // A plan bigger than the budget is the one thing the user has to fix
        // before pressing **Train on history** (spec 06 §0): it is flagged, not
        // only worded.
        let over_budget = matches!(
            &self.call_plan,
            Some(Ok(plan)) if plan.budget_exceeded
        );
        h_flex()
            .gap_2()
            .when(section == Section::Estimation, |this| {
                this.child(
                    Button::new(test_id("estimation"))
                        .outline()
                        .label("Test connection")
                        .disabled(self.working(StatusKey::Section(SettingsSection::from(section))))
                        .on_click(cx.listener(|view: &mut SettingsWindow, _, window, cx| {
                            view.test_estimation(window, cx);
                        })),
                )
                // **Train on history** (spec 06 §7), with what the run would
                // cost before it is pressed (spec 06 §0).
                .child(
                    Button::new(TRAIN_ON_HISTORY_ID)
                        .outline()
                        .label("Train on history")
                        .disabled(self.working(StatusKey::Section(SettingsSection::from(section))))
                        .on_click(cx.listener(|view: &mut SettingsWindow, _, _, cx| {
                            view.train_on_history(cx);
                        })),
                )
                .child(
                    div()
                        .id(CALL_PLAN_ID)
                        .test_support()
                        .aria_label(SharedString::from(call_plan_text(self.call_plan.as_ref())))
                        .text_sm()
                        .when(over_budget, |this| this.text_color(cx.theme().warning))
                        .child(call_plan_short(self.call_plan.as_ref())),
                )
            })
            .when(section == Section::Backup, |this| {
                this.child(
                    Button::new(test_id("backup"))
                        .outline()
                        .label("Test connection")
                        .disabled(self.working(StatusKey::Section(SettingsSection::from(section))))
                        .on_click(cx.listener(|view: &mut SettingsWindow, _, window, cx| {
                            view.test_backup(window, cx);
                        })),
                )
            })
            // **Back up now** and **Restore…** need a configured shipper: with
            // the backup off there is nothing to ship from and nothing to
            // restore into, so the actions are not drawn (AGENTS.md, "No fake
            // UI": a control that cannot work does not exist). **Restore…** is
            // also not drawn in a demo, whose database is a throwaway file the
            // process has no reason to reopen (`--demo` seeds a fresh one, spec
            // 09 §Demo dataset).
            .when(section == Section::Backup && !backup_off, |this| {
                this.child(
                    Button::new(BACKUP_NOW_ID)
                        .outline()
                        .label("Back up now")
                        .disabled(self.working(StatusKey::Section(SettingsSection::from(section))))
                        .on_click(cx.listener(|view: &mut SettingsWindow, _, _, cx| {
                            view.back_up_now(cx);
                        })),
                )
                .when(!self.services.is_demo(), |this| {
                    this.child(
                        Button::new(RESTORE_ID)
                            .outline()
                            .label("Restore…")
                            .disabled(
                                self.working(StatusKey::Section(SettingsSection::from(section))),
                            )
                            .on_click(cx.listener(|view: &mut SettingsWindow, _, window, cx| {
                                view.open_restore(window, cx);
                            })),
                    )
                })
            })
    }

    /// One labelled field: its control, its help text and any error under it.
    fn render_field(&self, field: Field, cx: &Context<Self>) -> FormField {
        let error = self.validation_errors.get(field.path()).cloned();
        let mut row = FormField::new().label(field.label());

        match error {
            Some(error) => {
                row = row.description_fn(move |_, cx| {
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone())
                });
            }
            None => {
                if let Some(help) = field.help() {
                    row = row.description(help);
                }
            }
        }

        match field.kind() {
            FieldKind::Select => return row.child(self.render_strategy(cx)),
            FieldKind::Switch => {
                let enabled = self.draft.backup.enabled;
                return row.child(Switch::new(field.input_id()).checked(enabled).on_click(
                    cx.listener(move |view: &mut SettingsWindow, checked, _, cx| {
                        view.set_backup_enabled(*checked, cx);
                    }),
                ));
            }
            _ => {}
        }

        // The id lives on the input itself, the way the kit's own controls
        // carry theirs: a click on it focuses the control.
        let control = match self.inputs.get(field.path()).cloned() {
            Some(input) => Input::new(&input)
                .id(field.input_id())
                .w_full()
                .into_any_element(),
            None => div().into_any_element(),
        };
        let mut row = row.child(control);

        if field.kind() == FieldKind::Secret
            && field
                .secret_name()
                .is_some_and(|name| self.keyring_keys.contains(name))
        {
            row = row.child(
                Button::new((field.input_id(), "clear"))
                    .ghost()
                    .xsmall()
                    .label("Remove key")
                    .on_click(
                        cx.listener(move |view: &mut SettingsWindow, _, window, cx| {
                            view.clear_secret(field, window, cx);
                        }),
                    ),
            );
        }
        row
    }

    /// The default-strategy control: the presets of spec 04 §Strategies.
    fn render_strategy(&self, _cx: &Context<Self>) -> AnyElement {
        match &self.strategy {
            Some(state) => div()
                .id(Field::DefaultStrategy.input_id())
                .test_support()
                .w_full()
                .child(
                    Select::new(state)
                        .accessibility_label("Default strategy")
                        .w_full(),
                )
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// The accounts of one kind, one card each.
    fn render_accounts(&self, kind: AccountKind, cx: &Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = self
            .accounts
            .of_kind(kind)
            .to_vec()
            .into_iter()
            .map(|account| self.render_account(account, cx))
            .collect();
        let empty = cards.is_empty();

        v_flex()
            .gap(rems(space::SECTION_GAP))
            .w_full()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .font_medium()
                            .child(format!("{} accounts", kind.label())),
                    )
                    .child(
                        Button::new(add_id(kind))
                            .label(format!("Add {} account", kind.label()))
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.add_account(kind, window, cx);
                                },
                            )),
                    ),
            )
            .when(empty, |this| {
                this.child(
                    Label::new(format!(
                        "No {} account yet. Add one, paste its API key, then test the connection.",
                        kind.label()
                    ))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
                )
            })
            .children(cards)
            .child(self.render_status(StatusKey::Section(kind.section()), cx))
            .into_any_element()
    }

    /// One account: its name, endpoint, key, detected user and actions.
    fn render_account(&self, account: AccountRef, cx: &Context<Self>) -> AnyElement {
        let Some(draft) = self.accounts.draft(account).cloned() else {
            return div().into_any_element();
        };

        let name = self.account_input(account, "name");
        let endpoint = self.account_input(account, "base_url");
        let key = self.account_input(account, "key");
        let detected = match &draft.detected {
            Some(detected) => format!("Detected user: {detected}"),
            None => "Detected user: none yet — run Test connection".to_owned(),
        };
        let key_state = if draft.has_key {
            "API key: stored in the keyring"
        } else {
            "API key: not set"
        };
        // What the service reported about itself (spec 12 §2: the detected
        // workspace and user are read-only). Everhour has no workspace, so its
        // card says nothing about one.
        let mut facts = vec![key_state.to_owned()];
        if let Some(workspace) = &draft.workspace {
            facts.push(format!("Detected workspace: {workspace}"));
        } else if account.kind == AccountKind::Linear {
            facts.push("Detected workspace: none yet — run Test connection".to_owned());
        }
        facts.push(detected);

        v_flex()
            .id(account_card_id(account))
            .test_support()
            .gap(rems(space::BLOCK_GAP))
            .p(rems(space::PANE_PAD))
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .child(
                h_flex()
                    .gap(rems(space::BLOCK_GAP))
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&name)
                                .id(account_input_id(account, "name"))
                                .w_full(),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Label::new("Enabled")
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Switch::new(account_input_id(account, "enabled"))
                                    .checked(draft.enabled)
                                    .on_click(cx.listener(
                                        move |view: &mut SettingsWindow, checked, _, cx| {
                                            view.toggle_account(account, *checked, cx);
                                        },
                                    )),
                            ),
                    )
                    .child(
                        Button::new(account_button_id(account, "test"))
                            .outline()
                            .label("Test connection")
                            .disabled(self.working(StatusKey::Account(account)))
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.test_account(account, window, cx);
                                },
                            )),
                    )
                    .child(
                        Button::new(account_button_id(account, "save"))
                            .label("Save")
                            .disabled(self.working(StatusKey::Account(account)))
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.save_account(account, window, cx);
                                },
                            )),
                    )
                    .child(
                        Button::new(account_button_id(account, "remove"))
                            .ghost()
                            .label("Delete")
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.confirm_remove_account(account, window, cx);
                                },
                            )),
                    ),
            )
            .child(self.render_account_row(
                account,
                "base_url",
                &endpoint,
                "Endpoint",
                &format!("The {} API of this account", account.kind.label()),
                cx,
            ))
            .child(
                h_flex()
                    .gap(rems(space::BLOCK_GAP))
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(rems(space::LABEL_GAP))
                            .child(
                                Label::new("API key")
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Input::new(&key)
                                    .id(account_input_id(account, "key"))
                                    .w_full(),
                            ),
                    )
                    .when(draft.has_key, |this| {
                        this.child(
                            Button::new(account_button_id(account, "clear-key"))
                                .ghost()
                                .small()
                                .label("Remove key")
                                .on_click(cx.listener(
                                    move |view: &mut SettingsWindow, _, window, cx| {
                                        view.clear_account_key(account, window, cx);
                                    },
                                )),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(rems(space::SECTION_GAP))
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .children(facts.into_iter().map(Label::new)),
            )
            .child(self.render_status(StatusKey::Account(account), cx))
            .into_any_element()
    }

    /// One labelled control of an account card.
    fn render_account_row(
        &self,
        account: AccountRef,
        part: &'static str,
        input: &Entity<InputState>,
        label: &'static str,
        help: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        v_flex()
            .gap(rems(space::LABEL_GAP))
            .w_full()
            .child(
                Label::new(label)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Input::new(input)
                    .id(account_input_id(account, part))
                    .w_full(),
            )
            .child(
                Label::new(help.to_owned())
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .into_any_element()
    }

    /// The remote machines of the Work reports section.
    fn render_remote_machines(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let count = self.draft.work_reports.remote.len();
        v_flex()
            .gap(rems(space::SECTION_GAP))
            .w_full()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().font_medium().child("Remote machines"))
                    .child(
                        Button::new(ADD_REMOTE_ID)
                            .label("Add machine")
                            .on_click(cx.listener(|view: &mut SettingsWindow, _, window, cx| {
                                view.add_remote(window, cx);
                            })),
                    ),
            )
            .when(count == 0, |this| {
                this.child(
                    Label::new("Work reports are read from this machine only.")
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
            })
            .children((0..count).map(|index| self.render_remote_machine(index, cx)))
    }

    /// One remote machine: where it is, how to reach it, its actions (Test,
    /// Install plugin, Remove) and its plugin state.
    fn render_remote_machine(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        if self.draft.work_reports.remote.get(index).is_none() {
            return div().into_any_element();
        }

        v_flex()
            .gap(rems(space::BLOCK_GAP))
            .p(rems(space::PANE_PAD))
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().group_box)
            .child(
                h_flex()
                    .gap(rems(space::BLOCK_GAP))
                    .items_end()
                    .child(self.remote_field(index, "name", "Name", "Names its report folder", cx))
                    .child(self.remote_field(
                        index,
                        "ssh",
                        "ssh destination",
                        "user@host, passed to ssh",
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap(rems(space::BLOCK_GAP))
                    .items_end()
                    .child(self.remote_field(
                        index,
                        "path",
                        "Reports path",
                        "Holds the reports on that machine",
                        cx,
                    ))
                    .child(self.remote_field(
                        index,
                        "ssh_args",
                        "ssh args",
                        "Extra ssh arguments as shell words, e.g. -p 2222",
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .gap(rems(space::GROUP_GAP))
                    .child(
                        Button::new(test_remote_id(index))
                            .outline()
                            .label("Test")
                            .disabled(self.working(StatusKey::Remote(index)))
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.test_remote(index, window, cx);
                                },
                            )),
                    )
                    .child(
                        Button::new(install_plugin_id(index))
                            .outline()
                            .label("Install plugin")
                            .disabled(
                                self.working(StatusKey::Section(SettingsSection::WorkReports)),
                            )
                            .on_click(cx.listener(move |view: &mut SettingsWindow, _, _, cx| {
                                if let Some(machine) =
                                    view.draft.work_reports.remote.get(index).cloned()
                                {
                                    view.install_plugin(&Machine::Remote(machine), cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(remove_remote_id(index))
                            .ghost()
                            .label("Remove")
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.remove_remote(index, window, cx);
                                },
                            )),
                    ),
            )
            .child(self.render_remote_plugin(index, cx))
            .child(self.render_status(StatusKey::Remote(index), cx))
            .into_any_element()
    }

    /// What remote machine `index` holds as a plugin (spec 05 §3); its
    /// **Install plugin** button sits with the card's other actions, so a long
    /// state wraps instead of pushing the button out of the card.
    fn render_remote_plugin(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let Some(remote) = self.draft.work_reports.remote.get(index) else {
            return div().into_any_element();
        };
        let state = plugin_state_text(
            self.plugins.get(Plugins::remote(index)),
            &remote.name,
            self.services.now(),
        );
        let line = format!("Plugin: {state}");
        div()
            .id(plugin_state_id(index))
            .test_support()
            .aria_label(SharedString::from(line.clone()))
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(line)
            .into_any_element()
    }

    /// One labelled control of a remote machine.
    fn remote_field(
        &self,
        index: usize,
        part: &'static str,
        label: &'static str,
        help: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let input = self.inputs.get(&remote_key(index, part)).cloned();
        v_flex()
            .gap(rems(space::LABEL_GAP))
            .flex_1()
            .min_w_0()
            .child(
                Label::new(label)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().w_full().when_some(input, |this, input| {
                this.child(
                    Input::new(&input)
                        .id((
                            ElementId::from("settings-remote-field"),
                            format!("{index}.{part}"),
                        ))
                        .w_full(),
                )
            }))
            .child(
                Label::new(help.to_owned())
                    .text_sm()
                    .text_color(cx.theme().muted_foreground),
            )
            .when(part == "ssh_args", |this| {
                match self.remote_errors.get(&index) {
                    Some(error) => this.child(
                        div()
                            .id(remote_error_id(index))
                            .test_support()
                            .aria_label(SharedString::from(error.clone()))
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    ),
                    None => this,
                }
            })
            .into_any_element()
    }

    /// The About section: what the open database is and what is in it.
    fn render_about(&self, cx: &Context<Self>) -> AnyElement {
        let Some(about) = self.about.clone() else {
            // The first load has not answered yet; nothing is claimed.
            return Label::new("Loading…")
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .into_any_element();
        };

        v_flex()
            .gap(rems(space::SECTION_GAP))
            .w_full()
            .child(facts(
                "Database",
                database_facts(&about),
                // A database in memory has no folder to open (and neither has a
                // path with no parent): the action is not drawn rather than
                // drawn and failing (AGENTS.md, "No fake UI"; the tests run on
                // an in-memory database, so this is the branch they see).
                about
                    .path
                    .as_ref()
                    .and_then(|path| path.parent())
                    .map(std::path::Path::to_path_buf)
                    .map(|folder| {
                        Button::new(OPEN_DATA_FOLDER_ID)
                            .outline()
                            .label("Open data folder")
                            .on_click(cx.listener(
                                move |view: &mut SettingsWindow, _, window, cx| {
                                    view.open_data_folder(folder.clone(), window, cx);
                                },
                            ))
                    }),
                cx,
            ))
            .child(facts("Data", data_facts(&about), None, cx))
            .child(self.render_status(StatusKey::Section(SettingsSection::About), cx))
            .into_any_element()
    }

    /// Whether `key` is running a Save or a Test right now (spec 12 §2: the
    /// buttons of an action that is running are disabled until it answers, so a
    /// second press cannot start a second run of it).
    pub(super) fn working(&self, key: StatusKey) -> bool {
        matches!(self.status.get(&key), Some(Status::Working(_)))
    }

    /// The input entity of one account control.
    ///
    /// The controls are built with the list ([`SettingsWindow::rebuild_inputs`]),
    /// so a missing one is a bug in that construction and not a state to
    /// render around.
    fn account_input(&self, account: AccountRef, part: &str) -> Entity<InputState> {
        self.inputs
            .get(&account_key(account, part))
            .cloned()
            .unwrap_or_else(|| {
                panic!(
                    "the {part:?} control of the {} account {} is built with its list",
                    account.kind.label(),
                    account.id
                )
            })
    }
}

/// What one machine's plugin state reads as (`docs/spec/05-work-reports.md`
/// §3): the truth about the two files and the process they name, in the words
/// of what to do about it.
///
/// `None` is a machine nothing is known about yet — one whose read has not come
/// back, or a remote the form grew after the last read. `machine` is the name a
/// restart has to happen on, `now` ages the last report.
fn plugin_state_text(state: Option<&PluginState>, machine: &str, now: DateTime<Utc>) -> String {
    let status = match state {
        None => return "not checked yet".to_owned(),
        Some(PluginState::Unreachable(error)) => return format!("cannot be read: {error}"),
        Some(PluginState::Reported(status)) => status,
    };
    if status.configured.is_none() {
        // The old installer copied the plugin into OpenCode's auto-discovered
        // directory; it still captures until the config entry replaces it.
        let Some(legacy) = &status.legacy else {
            return "not configured".to_owned();
        };
        let mut text = format!(
            "installed the old way (v{legacy}) — press Install plugin to switch it to the \
             GitHub package"
        );
        if let Some(loaded) = &status.loaded {
            text.push_str(&format!(
                "; loaded {} · v{}",
                ago(loaded.heartbeat.last_seen, now),
                loaded.heartbeat.version
            ));
        }
        return text;
    }
    // Configured, and no OpenCode has loaded it: the entry landed while the
    // running `opencode serve` had already discovered its plugins, which is the
    // only time the two answers disagree (spec 05 §3).
    let Some(loaded) = &status.loaded else {
        return format!(
            "configured, not loaded by OpenCode yet — restart OpenCode on {machine} \
             (a running `opencode serve` only discovers plugins when it starts)"
        );
    };
    let heartbeat = &loaded.heartbeat;
    let seen = ago(heartbeat.last_seen, now);
    let upload = upload_suffix(heartbeat.upload.as_ref(), now);
    // The OpenCode that loaded it is gone: nothing captures until it runs
    // again, so the row says that and not "restart".
    if !loaded.running {
        return format!(
            "OpenCode is not running — loaded {seen} · v{}{upload}",
            heartbeat.version
        );
    }
    format!("loaded {seen} · v{}{upload}", heartbeat.version)
}

/// What the heartbeat's `upload` block adds to the plugin row (spec 05 §3a):
/// `· uploaded <ago>` when the last upload succeeded, `· uploads failing:
/// <error> (<n> waiting)` when it failed. A plugin that writes no block appends
/// nothing (it is older than 0.2.0).
fn upload_suffix(upload: Option<&autosched_worklog::UploadStatus>, now: DateTime<Utc>) -> String {
    let Some(upload) = upload else {
        return String::new();
    };
    if let Some(error) = &upload.last_error {
        return format!(" · uploads failing: {error} ({} waiting)", upload.pending);
    }
    match upload.last_ok {
        Some(at) => format!(" · uploaded {}", ago(at, now)),
        None => String::new(),
    }
}

/// The full sentence of the plan of the next estimation run
/// (`docs/spec/06-estimation.md` §0, §7): what the **Train on history** row
/// says to a screen reader, whatever the window is wide.
fn call_plan_text(
    plan: Option<&std::result::Result<autosched_estimate::CallPlan, String>>,
) -> String {
    let Some(plan) = plan else {
        return "Counting the paid calls a run would make…".to_owned();
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => return format!("The run cannot be planned: {error}"),
    };
    format!(
        "Plan: {} paid calls ({} extractions and {} embeddings), {} of {} issues and {} aspect \
         vectors already cached, out of the {} calls one run may make.",
        plan.planned_calls,
        plan.chat_calls,
        plan.embedding_calls,
        plan.chat_calls_cached,
        plan.chat_calls + plan.chat_calls_cached,
        plan.embeddings_cached,
        plan.max_calls
    )
}

/// The same plan, short enough to sit next to the buttons that read it.
fn call_plan_short(
    plan: Option<&std::result::Result<autosched_estimate::CallPlan, String>>,
) -> String {
    let Some(Ok(plan)) = plan else {
        return match plan {
            Some(Err(error)) => format!("cannot be planned: {error}"),
            _ => "counting…".to_owned(),
        };
    };
    match plan.budget_exceeded {
        true => format!(
            "Plan: {} paid calls — above the {}-call budget",
            plan.planned_calls, plan.max_calls
        ),
        false => format!(
            "Plan: {} paid calls (max {})",
            plan.planned_calls, plan.max_calls
        ),
    }
}

/// The facts of the Database group of About.
fn database_facts(about: &About) -> Vec<(String, String)> {
    vec![
        (
            "File".to_owned(),
            about
                .path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "in memory".to_owned()),
        ),
        (
            "Size".to_owned(),
            match about.bytes {
                Some(bytes) => format!("{} kB", bytes / 1024),
                None => "not a file".to_owned(),
            },
        ),
        (
            "Application".to_owned(),
            format!("autosched {}", env!("CARGO_PKG_VERSION")),
        ),
    ]
}

/// The facts of the Data group of About.
fn data_facts(about: &About) -> Vec<(String, String)> {
    vec![
        ("Issues".to_owned(), about.issues.to_string()),
        ("Buckets".to_owned(), about.buckets.to_string()),
        ("Placements".to_owned(), about.placements.to_string()),
        ("Work intervals".to_owned(), about.intervals.to_string()),
        (
            "Linear accounts".to_owned(),
            about.linear_accounts.to_string(),
        ),
        (
            "Everhour accounts".to_owned(),
            about.everhour_accounts.to_string(),
        ),
    ]
}

/// A titled group of facts, with an optional action at its trailing edge.
fn facts(
    title: &'static str,
    rows: Vec<(String, String)>,
    action: Option<Button>,
    cx: &App,
) -> impl IntoElement + use<> {
    v_flex()
        .gap(rems(space::BLOCK_GAP))
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(div().font_medium().child(title))
                .children(action),
        )
        .children(rows.into_iter().map(|(label, value)| {
            h_flex()
                .gap(rems(space::SECTION_GAP))
                .text_sm()
                .child(
                    div()
                        .w(rems(14.))
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(div().child(value))
        }))
}

/// The focus hours left in the current week (Monday–Sunday), from `now`, in
/// the working week `settings` describes.
///
/// `None` when the settings cannot describe a working week: the field errors
/// say why, and a preview would be a guess.
pub(super) fn focus_hours_left_this_week(
    settings: &Settings,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<f64> {
    let schedule = settings.work_schedule().ok()?;
    let today = now.with_timezone(&schedule.tz).date_naive();
    let to_sunday = 6 - i64::from(today.weekday().num_days_from_monday());
    Some(available_focus_hours(
        now,
        today + Duration::days(to_sunday),
        &schedule,
    ))
}

/// The strategy presets, as the Select's items (spec 04 §Strategies).
pub(super) fn strategy_labels() -> Vec<&'static str> {
    StrategyPreset::ALL
        .into_iter()
        .map(StrategyPreset::label)
        .collect()
}

/// The id of the status line of one Save or Test.
fn status_id_of(key: StatusKey) -> ElementId {
    match key {
        StatusKey::Section(section) => section.status_id(),
        StatusKey::Account(account) => (
            ElementId::from("settings-status"),
            format!("{}.{}", account.kind.key(), account.id),
        )
            .into(),
        StatusKey::Remote(index) => (
            ElementId::from("settings-status"),
            format!("remote.{index}"),
        )
            .into(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use autosched_worklog::{Heartbeat, LoadedPlugin, PluginStatus, UploadStatus};

    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn loaded(upload: Option<UploadStatus>) -> PluginState {
        PluginState::Reported(PluginStatus {
            configured: Some(autosched_worklog::PLUGIN_PACKAGE.to_owned()),
            legacy: None,
            loaded: Some(LoadedPlugin {
                heartbeat: Heartbeat {
                    version: "0.2.0".to_owned(),
                    loaded_at: at("2026-10-28T08:51:00Z"),
                    last_seen: at("2026-10-28T09:12:03Z"),
                    pid: 1,
                    upload,
                },
                running: true,
            }),
        })
    }

    #[test]
    fn the_plugin_row_appends_what_the_upload_block_says() {
        let now = at("2026-10-28T09:13:00Z");

        let state = loaded(Some(UploadStatus {
            last_ok: Some(at("2026-10-28T09:12:00Z")),
            last_error: None,
            pending: 0,
        }));
        let text = plugin_state_text(Some(&state), "zbook", now);
        assert!(text.contains("uploaded 1 min ago"), "{text}");

        let state = loaded(Some(UploadStatus {
            last_ok: Some(at("2026-10-28T09:10:00Z")),
            last_error: Some("403 Forbidden".to_owned()),
            pending: 3,
        }));
        let text = plugin_state_text(Some(&state), "zbook", now);
        assert!(
            text.contains("uploads failing: 403 Forbidden (3 waiting)"),
            "{text}"
        );

        // A plugin older than 0.2.0 writes no block: nothing is appended.
        let text = plugin_state_text(Some(&loaded(None)), "zbook", now);
        assert!(!text.contains("upload"), "{text}");
    }
}
