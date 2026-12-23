//! The "Start worker" and "Continue in…" sheets. They dispatch the same `StartWorker` and
//! `StartHandoff` actions as the `/worker` and `/handoff` commands. The commands stay as
//! shortcuts; these sheets show the same choices as fields.
mod hosts;
use super::handoff_sheet::{self, HandoffDraft};
use super::model_picker::{ModelPicker, ModelPickerEvent};
use super::workbench::Workbench;
use crate::appearance::Palette;
use crate::appearance::Step;
use crate::kit::{
    button, choice_button, col, field as kit_field, icon_button, input as kit_input, row, small,
    toolbar_button,
};
use gpui::*;
use gpui_component::input::{InputState, Textarea, TextareaState};
use gpui_component::scroll::ScrollableElement;
pub(super) use hosts::OpenWorkerHosts;
use ox_desk_core::actions::Action as DeskAction;
use ox_desk_core::host_protocol::WorktreeInfo;
use ox_desk_core::modes::{Level, ModeRequest};
use ox_desk_core::origin::{WorkerMode, WorkerStart};
use ox_desk_core::runtime::{Billing, Route, Runtime};
use ox_desk_core::store::Connection;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LaunchKind {
    Worker,
    Handoff,
}

/// The fields both sheets share: the session launched from, the target runtime and billing,
/// the permission ceiling, and the last validation message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub owner: String,
    pub runtime: Runtime,
    /// An OX API alias, or none for the runtime's subscription.
    pub model: Option<String>,
    pub permission: ModeRequest,
    pub error: Option<String>,
}

impl Choice {
    /// Starts from the route the session is on, so the common case needs no edits.
    fn new(owner: String, route: &Route) -> Self {
        Self {
            owner,
            runtime: route.runtime,
            model: match &route.billing {
                Billing::Api(alias) => Some(alias.clone()),
                Billing::Subscription => None,
            },
            permission: ModeRequest::Inherit,
            error: None,
        }
    }
}

pub(super) struct WorkerDraft {
    pub choice: Choice,
    pub mode: WorkerMode,
    pub task: Entity<TextareaState>,
    pub checkout: Entity<InputState>,
    pub worktrees: Vec<WorktreeInfo>,
    pub max_minutes: Entity<InputState>,
    pub subscription_model: Entity<InputState>,
    hosts: hosts::Picker,
    /// The project's guardrails, shown and not applied: they limit agents, not this sheet.
    rules_note: Option<String>,
}

pub(super) enum Launch {
    Worker(Box<WorkerDraft>),
    Handoff(Box<HandoffDraft>),
}

impl Launch {
    pub(super) fn kind(&self) -> LaunchKind {
        match self {
            Self::Worker(_) => LaunchKind::Worker,
            Self::Handoff(_) => LaunchKind::Handoff,
        }
    }
    pub(super) fn choice(&self) -> &Choice {
        match self {
            Self::Worker(draft) => &draft.choice,
            Self::Handoff(draft) => &draft.choice,
        }
    }
    fn choice_mut(&mut self) -> &mut Choice {
        match self {
            Self::Worker(draft) => &mut draft.choice,
            Self::Handoff(draft) => &mut draft.choice,
        }
    }
}

/// Modes a runtime can run: Goal runs on Codex and Antigravity, Workflow is Claude Code's, Session runs anywhere.
pub(super) fn mode_allowed(runtime: Runtime, mode: WorkerMode) -> bool {
    match mode {
        WorkerMode::Session => true,
        WorkerMode::Goal => matches!(runtime, Runtime::Codex | Runtime::Antigravity),
        WorkerMode::Workflow => runtime == Runtime::Claude,
    }
}

/// Inherit is sent as an absent field, the same as a command without `--mode`.
pub(super) fn permission_field(request: ModeRequest) -> Option<ModeRequest> {
    (request != ModeRequest::Inherit).then_some(request)
}

/// The one-line consequence shown under the permission choices.
pub(super) fn permission_note(request: ModeRequest, runtime: Runtime) -> String {
    match request {
        ModeRequest::Inherit => {
            "Uses the session's own permission mode and cannot exceed it.".into()
        }
        ModeRequest::Level(Level::Yolo) if runtime == Runtime::Antigravity => {
            "Antigravity skips its standard permission prompts. Protected actions may still require review.".into()
        }
        ModeRequest::Level(Level::Yolo) => {
            format!(
                "{} runs with no review of its actions. Only choose it for work you trust.",
                runtime.name()
            )
        }
        ModeRequest::Level(level) => {
            format!("The new session cannot go above {}.", level.label(runtime))
        }
    }
}

/// What a handoff does when no mode is chosen for it. The host resolves it,
/// from the settings of the host the new session starts on.
pub(super) fn handoff_inherit_note(runtime: Runtime) -> String {
    format!(
        "Starts in the mode saved for new {} sessions in Settings. With none saved, it uses this session's mode.",
        runtime.name()
    )
}

/// Trims a model alias and treats an empty one as the subscription.
pub(super) fn model_or_none(model: Option<&str>) -> Option<String> {
    model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
}

/// Whether a start counts as YOLO-confirmed. A human choosing YOLO in the clearly labelled
/// control is the consent (the consequence line stays under it); only an agent asking for YOLO
/// needs a human tap, and that path does not come through these sheets.
pub(super) fn yolo_confirmed(permission: ModeRequest) -> bool {
    permission == ModeRequest::Level(Level::Yolo)
}

/// Sets the permission and clears any validation message.
pub(super) fn set_permission(choice: &mut Choice, permission: ModeRequest) {
    choice.permission = permission;
    choice.error = None;
}

/// Whether a worker launch supports pinning a runtime account model (`subscription_model`).
pub(super) fn supports_subscription_model(runtime: Runtime, api_model: Option<&str>) -> bool {
    api_model.is_none() && matches!(runtime, Runtime::Claude | Runtime::Antigravity)
}

/// Applies optional checkout, time limit, and subscription model fields and validates `start`.
pub(super) fn apply_worker_options(
    start: &mut WorkerStart,
    checkout: &str,
    max_minutes: &str,
    subscription_model: &str,
) -> Result<(), String> {
    let checkout = checkout.trim();
    start.checkout = (!checkout.is_empty()).then(|| PathBuf::from(checkout));
    let max_minutes = max_minutes.trim();
    start.max_minutes = if max_minutes.is_empty() {
        None
    } else {
        let parsed = max_minutes
            .parse::<u32>()
            .ok()
            .filter(|&minutes| (1..=7 * 24 * 60).contains(&minutes))
            .ok_or_else(|| "Time limit must be between 1 and 10080 minutes.".to_owned())?;
        Some(parsed)
    };
    let subscription_model = subscription_model.trim();
    start.subscription_model = if subscription_model.is_empty()
        || !supports_subscription_model(start.runtime, start.model.as_deref())
    {
        None
    } else {
        Some(subscription_model.to_owned())
    };
    start.validate()
}

/// Builds the start the worker sheet sends. It applies the same checks as `/worker`.
pub(super) fn worker_start(
    owner: &str,
    runtime: Runtime,
    mode: WorkerMode,
    permission: ModeRequest,
    model: Option<&str>,
    task: &str,
) -> Result<WorkerStart, String> {
    let task = task.trim();
    if task.is_empty() {
        return Err("Write the task for the worker.".into());
    }
    let yolo = yolo_confirmed(permission);
    let start = WorkerStart {
        host: None,
        needs: None,
        placement: None,
        parent: owner.to_owned(),
        runtime,
        model: model_or_none(model),
        mode,
        task: task.to_owned(),
        write: None,
        permission: permission_field(permission),
        checkout: None,
        yolo_confirmed: yolo,
        max_minutes: None,
        subscription_model: None,
    };
    start.validate()?;
    Ok(start)
}

fn mode_label(mode: WorkerMode) -> &'static str {
    match mode {
        WorkerMode::Session => "Session",
        WorkerMode::Goal => "Goal",
        WorkerMode::Workflow => "Workflow",
    }
}

fn mode_note(mode: WorkerMode) -> &'static str {
    match mode {
        WorkerMode::Session => "The task starts a new session under this one.",
        WorkerMode::Goal => "The agent keeps working toward the task as an objective.",
        WorkerMode::Workflow => "Claude Code runs the task with its Workflow tool.",
    }
}

fn permission_label(request: ModeRequest, runtime: Runtime) -> String {
    match request {
        ModeRequest::Inherit => "Inherit".into(),
        ModeRequest::Level(level) => level.label(runtime).to_owned(),
    }
}

/// "Claude subscription", with the runtime's default model when this session's runtime reports it.
fn subscription_label(runtime: Runtime, default: Option<String>) -> String {
    let account = runtime.route(None).label();
    match default {
        Some(name) => format!("{account} · {name}"),
        None => account,
    }
}

fn field(p: Palette, label: &'static str, control: impl IntoElement) -> Div {
    col().gap_1().child(small(p, label)).child(control)
}

impl Workbench {
    pub(super) fn start_worker_button(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui_component::button::Button> {
        let store = self.store.as_ref()?;
        let owner = store.selected()?;
        (store.state() == &Connection::Ready
            && store.profile().route.runtime.supports_workers()
            && !store.in_terminal(owner))
        .then(|| {
            crate::kit::toolbar_button(
                p,
                "start-worker",
                "Start worker…",
                true,
                cx.listener(|s, _, _, cx| s.request_launch(LaunchKind::Worker, cx)),
            )
            .tooltip("Choose a task and where the worker runs")
        })
    }

    pub(super) fn request_launch(&mut self, kind: LaunchKind, cx: &mut Context<Self>) {
        if self
            .launch
            .as_ref()
            .is_some_and(|launch| launch.kind() == kind)
        {
            return;
        }
        self.launch_request = Some(kind);
        cx.notify();
    }

    /// Opens a sheet for the selected session. It needs the window, so the request is taken in draw.
    pub(super) fn open_launch(
        &mut self,
        kind: LaunchKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_request = None;
        let Some(store) = &self.store else { return };
        let Some(owner) = store.selected().map(str::to_owned) else {
            return;
        };
        // Say why nothing opened. The thread menu hides its item in these states,
        // but the palette and the model list still ask.
        let blocked = if store.in_terminal(&owner) {
            Some("This session is open in a terminal. Finish it there before starting from it.")
        } else if store.state() != &Connection::Ready {
            Some("Wait for this session to connect, then try again.")
        } else {
            None
        };
        if let Some(reason) = blocked {
            self.launch_error = Some(reason.into());
            cx.notify();
            return;
        }
        // The sheet starts from the route this session is on, not the window's route.
        let route = store.thread_route(Some(&owner));
        if kind == LaunchKind::Worker && !route.runtime.supports_workers() {
            return;
        }
        let host = self.link.remote().map(|h| h.id.clone());
        let found = crate::defined::rules_for(cx, &host, &self.project);
        let rules = found.as_ref().map(|(w, routes)| (w, *routes));
        let rules_note = rules.and_then(|(w, _)| crate::defined::guardrail_note(w));
        let choice = match kind {
            LaunchKind::Worker => Choice::new(owner, &crate::defined::sheet_route(&route, rules)),
            LaunchKind::Handoff => Choice::new(owner, &route),
        };
        let launch = match kind {
            LaunchKind::Worker => {
                let task = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(3, 8)
                        .placeholder("What should the worker do?")
                });
                task.read(cx).focus_handle(cx).focus(window, cx);
                let checkout = kit_field(
                    "",
                    "Current project folder (or pick a worktree)",
                    false,
                    window,
                    cx,
                );
                let max_minutes = kit_field("", "No limit (1 to 10080)", false, window, cx);
                let subscription_model = kit_field(
                    "",
                    "Account default (e.g. claude-sonnet-4-6)",
                    false,
                    window,
                    cx,
                );
                let hosts = hosts::Picker::new(self.link.clone(), self.project.clone(), window, cx);
                let link = self.link.clone();
                let project = self.project.clone();
                let worktrees_task = cx.background_spawn(async move { link.worktrees(&project) });
                cx.spawn(async move |this, cx| {
                    if let Ok(worktrees) = worktrees_task.await {
                        let _ = this.update(cx, |s, cx| {
                            if let Some(Launch::Worker(draft)) = &mut s.launch {
                                draft.worktrees = worktrees;
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
                Launch::Worker(Box::new(WorkerDraft {
                    hosts,
                    choice,
                    mode: WorkerMode::Session,
                    task,
                    checkout,
                    worktrees: Vec::new(),
                    max_minutes,
                    subscription_model,
                    rules_note,
                }))
            }
            LaunchKind::Handoff => {
                let request = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(3, 8)
                        .placeholder("What should the new session do?")
                });
                request.read(cx).focus_handle(cx).focus(window, cx);
                Launch::Handoff(Box::new(HandoffDraft {
                    choice,
                    request,
                    destination: None,
                }))
            }
        };
        self.launch = Some(launch);
        self.launch_picker = None;
        self.model_picker = None;
        cx.notify();
    }

    pub(super) fn close_launch(&mut self, cx: &mut Context<Self>) {
        self.launch = None;
        self.launch_picker = None;
        cx.notify();
    }

    fn set_launch_choice(&mut self, edit: impl FnOnce(&mut Choice), cx: &mut Context<Self>) {
        if let Some(launch) = self.launch.as_mut() {
            let choice = launch.choice_mut();
            edit(choice);
            choice.error = None;
        }
        cx.notify();
    }

    /// Point the open sheet at a runtime and API alias (none: its subscription).
    pub(super) fn set_launch_route(
        &mut self,
        runtime: Runtime,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.set_launch_runtime(runtime, cx);
        self.set_launch_choice(|c| c.model = model.filter(|_| runtime.supports_api()), cx);
    }

    pub(super) fn set_launch_runtime(&mut self, runtime: Runtime, cx: &mut Context<Self>) {
        self.launch_picker = None;
        self.set_launch_choice(
            |c| {
                c.runtime = runtime;
                if !runtime.supports_api() {
                    c.model = None;
                }
                if let ModeRequest::Level(level) = c.permission
                    && level != level.for_runtime(runtime)
                {
                    c.permission = ModeRequest::Inherit;
                }
            },
            cx,
        );
        if let Some(Launch::Worker(draft)) = self.launch.as_mut()
            && !mode_allowed(runtime, draft.mode)
        {
            draft.mode = WorkerMode::Session;
        }
    }

    pub(super) fn set_launch_permission(&mut self, request: ModeRequest, cx: &mut Context<Self>) {
        self.set_launch_choice(|c| set_permission(c, request), cx);
    }

    pub(super) fn set_launch_mode(&mut self, mode: WorkerMode, cx: &mut Context<Self>) {
        if let Some(Launch::Worker(draft)) = self.launch.as_mut()
            && mode_allowed(draft.choice.runtime, mode)
        {
            draft.mode = mode;
            draft.choice.error = None;
        }
        cx.notify();
    }

    /// `None` chooses the runtime's subscription.
    pub(super) fn choose_launch_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        self.set_launch_choice(|c| c.model = model, cx);
        self.launch_picker = None;
        cx.notify();
    }

    pub(super) fn toggle_launch_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(launch) = &self.launch else { return };
        if !launch.choice().runtime.supports_api() {
            return;
        }
        let kind = launch.kind();
        if self
            .launch_picker
            .as_ref()
            .is_some_and(|(open, _, _)| *open == kind)
        {
            self.launch_picker = None;
            cx.notify();
            return;
        }
        // The target is an OX API alias, so the source session's own native command models
        // (subscription names like "default") are not candidates. Any catalog model may be
        // chosen, starred or not: the picker lists settings and the discovered catalog.
        let aliases = match launch {
            Launch::Worker(draft) => draft.hosts.aliases(draft.choice.runtime),
            Launch::Handoff(draft) => draft.destination.as_ref().map(|h| {
                h.routes
                    .iter()
                    .filter(|r| r.runtime == draft.choice.runtime)
                    .filter_map(|r| match &r.billing {
                        Billing::Api(alias) => Some(alias.clone()),
                        _ => None,
                    })
                    .collect()
            }),
        };
        let link = match launch {
            Launch::Handoff(d) => d.destination.as_ref().map(|h| h.link.clone()),
            Launch::Worker(_) => None,
        }
        .unwrap_or_else(|| self.link.clone());
        let picker = cx.new(|cx| {
            let picker = ModelPicker::new(link, vec![], window, cx);
            match aliases {
                Some(aliases) => picker.with_target_aliases(aliases),
                None => picker.with_catalog(cx),
            }
        });
        let subscription = cx.subscribe_in(
            &picker,
            window,
            |s: &mut Workbench, _, event: &ModelPickerEvent, _, cx| match event {
                ModelPickerEvent::Choose(id) => {
                    s.choose_launch_model(Some(super::model_picker::bare(id).to_owned()), cx)
                }
                ModelPickerEvent::Close => {
                    s.launch_picker = None;
                    cx.notify();
                }
                ModelPickerEvent::Starred(_) | ModelPickerEvent::HandOff(_) => {}
                ModelPickerEvent::AddProvider => cx.emit(super::route_chip::OpenProviders),
            },
        );
        self.launch_picker = Some((kind, picker, subscription));
        cx.notify();
    }

    /// Dispatches the same action the command would, or shows why the fields cannot start it.
    pub(super) fn submit_launch(&mut self, cx: &mut Context<Self>) {
        let source_is_yolo = |owner: &str| {
            self.store.as_ref().is_some_and(|store| {
                store.applied_ceiling(Some(owner)) == Some(Level::Yolo)
                    || store
                        .displayed_access(Some(owner))
                        .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
            })
        };
        let result = match self.launch.as_ref() {
            Some(Launch::Worker(draft)) => {
                let task = draft.task.read(cx).value().to_string();
                let checkout = draft.checkout.read(cx).value().to_string();
                let max_minutes = draft.max_minutes.read(cx).value().to_string();
                let subscription_model = draft.subscription_model.read(cx).value().to_string();
                let c = &draft.choice;
                let inherit_yolo = c.permission == ModeRequest::Inherit
                    && draft.hosts.same_as_parent()
                    && source_is_yolo(&c.owner);
                worker_start(
                    &c.owner,
                    c.runtime,
                    draft.mode,
                    c.permission,
                    c.model.as_deref(),
                    &task,
                )
                .and_then(|mut start| {
                    if inherit_yolo {
                        start.yolo_confirmed = true;
                    }
                    apply_worker_options(&mut start, &checkout, &max_minutes, &subscription_model)?;
                    draft.hosts.apply(&mut start, cx)?;
                    Ok(DeskAction::StartWorker(start))
                })
            }
            Some(Launch::Handoff(draft)) => {
                let request = draft.request.read(cx).value().to_string();
                let same_host_yolo =
                    draft.destination.is_none() && source_is_yolo(&draft.choice.owner);
                handoff_sheet::handoff_start(&draft.choice, &request, same_host_yolo)
                    .map(DeskAction::StartHandoff)
            }
            None => return,
        };
        if let (Ok(DeskAction::StartHandoff(start)), Some(Launch::Handoff(draft))) =
            (&result, &self.launch)
            && let Some(target) = draft.destination.clone()
        {
            self.send_handoff(start.clone(), target, cx);
            return;
        }
        match result {
            Ok(action) => {
                self.close_launch(cx);
                self.action(cx, action);
            }
            Err(message) => {
                if let Some(launch) = self.launch.as_mut() {
                    launch.choice_mut().error = Some(message);
                }
                cx.notify();
            }
        }
    }

    fn runtime_row(&self, p: Palette, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let mut chips = row().gap_2().flex_wrap();
        for (id, runtime) in [
            ("launch-runtime-codex", Runtime::Codex),
            ("launch-runtime-claude", Runtime::Claude),
            ("launch-runtime-antigravity", Runtime::Antigravity),
            ("launch-runtime-opencode", Runtime::OpenCode),
        ] {
            if !runtime.supports_workers() && !matches!(&self.launch, Some(Launch::Handoff(_))) {
                continue;
            }
            chips = chips.child(choice_button(
                p,
                id,
                runtime.name(),
                choice.runtime == runtime,
                true,
                cx.listener(move |s, _, _, cx| s.set_launch_runtime(runtime, cx)),
            ));
        }
        crate::preferences::layout::field(p, "Runtime", chips)
    }

    fn model_row(&self, p: Palette, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let subscription_ok = !matches!(&self.launch, Some(Launch::Worker(d)) if !d.hosts.offers_subscription(choice.runtime));
        let model_label = match &choice.model {
            Some(model) => format!(
                "{} · {}",
                choice.runtime.name(),
                ox_desk_core::slash::readable_model(model)
            ),
            None => "Choose a model…".into(),
        };
        let default = self
            .store
            .as_ref()
            .filter(|s| {
                s.profile().route.runtime == choice.runtime
                    && !matches!(&self.launch, Some(Launch::Worker(d)) if !d.hosts.same_as_parent())
            })
            .and_then(|store| {
                let caps = store.command_caps(Some(&choice.owner));
                let id = caps.default_model()?.to_owned();
                Some(caps.model_display(&id))
            });
        let mut chips = row().gap_2().flex_wrap();
        // OpenCode runs on OX API models only and has no subscription to offer.
        if choice.runtime != Runtime::OpenCode {
            chips = chips.child(choice_button(
                p,
                "launch-subscription",
                subscription_label(choice.runtime, default),
                choice.model.is_none(),
                subscription_ok,
                cx.listener(|s, _, _, cx| s.choose_launch_model(None, cx)),
            ));
        }
        if choice.runtime.supports_api() {
            chips = chips.child(choice_button(
                p,
                "launch-model",
                model_label,
                choice.model.is_some(),
                true,
                cx.listener(|s, _, window, cx| s.toggle_launch_picker(window, cx)),
            ));
        }
        crate::preferences::layout::field(p, "Model", chips)
    }

    fn permission_row(&self, p: Palette, choice: &Choice, cx: &mut Context<Self>) -> Div {
        let runtime = choice.runtime;
        // A handoff with no mode chosen follows the saved start mode before the source's.
        let handoff = matches!(&self.launch, Some(Launch::Handoff(_)));
        let mut chips = row().gap_2().flex_wrap().child(choice_button(
            p,
            "launch-permission-inherit",
            if handoff {
                "Default".into()
            } else {
                permission_label(ModeRequest::Inherit, runtime)
            },
            choice.permission == ModeRequest::Inherit,
            true,
            cx.listener(|s, _, _, cx| s.set_launch_permission(ModeRequest::Inherit, cx)),
        ));
        for (i, level) in Level::ALL.into_iter().enumerate() {
            if level != level.for_runtime(runtime) {
                continue;
            }
            let request = ModeRequest::Level(level);
            chips = chips.child(choice_button(
                p,
                ("launch-permission", i),
                permission_label(request, runtime),
                choice.permission == request,
                true,
                cx.listener(move |s, _, _, cx| s.set_launch_permission(request, cx)),
            ));
        }
        let source_is_yolo = self.store.as_ref().is_some_and(|store| {
            store.applied_ceiling(Some(&choice.owner)) == Some(Level::Yolo)
                || store
                    .displayed_access(Some(&choice.owner))
                    .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
        });
        let inherits_yolo = choice.permission == ModeRequest::Inherit
            && source_is_yolo
            && match &self.launch {
                Some(Launch::Handoff(draft)) => draft.destination.is_none(),
                Some(Launch::Worker(draft)) => draft.hosts.same_as_parent(),
                None => false,
            };
        let note_color = if choice.permission == ModeRequest::Level(Level::Yolo) || inherits_yolo {
            p.warning
        } else {
            p.muted
        };
        crate::preferences::layout::field(
            p,
            "Permission mode",
            col().gap_1().child(chips).child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(note_color))
                    .child(if choice.permission == ModeRequest::Inherit && handoff {
                        handoff_inherit_note(runtime)
                    } else {
                        permission_note(choice.permission, runtime)
                    }),
            ),
        )
    }

    fn mode_row(&self, p: Palette, draft: &WorkerDraft, cx: &mut Context<Self>) -> Div {
        let mut chips = row().gap_2().flex_wrap();
        for (i, mode) in [WorkerMode::Session, WorkerMode::Goal, WorkerMode::Workflow]
            .into_iter()
            .enumerate()
        {
            chips = chips.child(choice_button(
                p,
                ("launch-mode", i),
                mode_label(mode),
                draft.mode == mode,
                mode_allowed(draft.choice.runtime, mode),
                cx.listener(move |s, _, _, cx| s.set_launch_mode(mode, cx)),
            ));
        }
        crate::preferences::layout::field(
            p,
            "Mode",
            col()
                .gap_1()
                .child(chips)
                .child(small(p, mode_note(draft.mode))),
        )
    }

    fn worker_options_rows(
        &self,
        p: Palette,
        draft: &WorkerDraft,
        choice: &Choice,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut options = col().gap_2();
        let current_checkout = draft.checkout.read(cx).value().trim().to_owned();
        let mut checkout_body = col().gap_1();
        if !draft.worktrees.is_empty() {
            let mut chips = row().flex_wrap().gap_1().child(choice_button(
                p,
                "launch-checkout-default",
                "Current folder",
                current_checkout.is_empty(),
                true,
                cx.listener(|s, _, window, cx| {
                    if let Some(Launch::Worker(draft)) = &mut s.launch {
                        draft
                            .checkout
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        draft.choice.error = None;
                        cx.notify();
                    }
                }),
            ));
            for (index, worktree) in draft.worktrees.iter().enumerate() {
                let path_str = worktree.path.display().to_string();
                let name = worktree
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path_str.clone());
                let label = match &worktree.branch {
                    Some(branch) => format!("{name} · {branch}"),
                    None => name,
                };
                let selected = current_checkout == path_str;
                let value = path_str;
                chips = chips.child(choice_button(
                    p,
                    ("launch-checkout-worktree", index),
                    label,
                    selected,
                    true,
                    cx.listener(move |s, _, window, cx| {
                        if let Some(Launch::Worker(draft)) = &mut s.launch {
                            draft
                                .checkout
                                .update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                            draft.choice.error = None;
                            cx.notify();
                        }
                    }),
                ));
            }
            checkout_body = checkout_body.child(chips);
        }
        checkout_body = checkout_body.child(kit_input(&draft.checkout));
        options = options
            .child(crate::preferences::layout::field(
                p,
                "Checkout / worktree (optional)",
                checkout_body,
            ))
            .child(crate::preferences::layout::field(
                p,
                "Time limit (minutes, optional)",
                kit_input(&draft.max_minutes),
            ));
        if supports_subscription_model(choice.runtime, choice.model.as_deref()) {
            options = options.child(crate::preferences::layout::field(
                p,
                "Subscription model (optional)",
                col()
                    .gap_1()
                    .child(kit_input(&draft.subscription_model))
                    .child(small(
                        p,
                        "Pin an exact account model ID (e.g. claude-sonnet-4-6 or gemini-2.5-pro), or leave blank for the account default.",
                    )),
            ));
        }
        options
    }

    /// The sheet above the composer, for whichever launch is open on the selected session.
    pub(super) fn launch_sheet(
        &self,
        max_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = Palette::get(cx);
        let launch = self.launch.as_ref()?;
        let kind = launch.kind();
        let choice = launch.choice().clone();
        let picker = self
            .launch_picker
            .as_ref()
            .filter(|(open, _, _)| *open == kind)
            .map(|(_, picker, _)| picker.clone());
        let parent = self
            .store
            .as_ref()
            .and_then(|store| store.catalog_row(&choice.owner))
            .map(|row| row.title().to_owned())
            .unwrap_or_else(|| "this session".into());
        let (heading, submit, context) = match kind {
            LaunchKind::Worker => (
                "Start worker",
                "Start worker",
                format!("Runs as a child of {parent}."),
            ),
            LaunchKind::Handoff => (
                "Continue in…",
                "Continue",
                format!("Starts a new session from {parent} on another runtime or model."),
            ),
        };
        let source_host = self
            .host_caption
            .as_deref()
            .or_else(|| self.link.remote().map(|host| host.name.as_str()))
            .unwrap_or("This computer");
        let header = row()
            .justify_between()
            .gap_2()
            .child(
                col()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_size(p.text(Step::Body))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(heading),
                    )
                    .child(small(p, context))
                    .child(small(p, format!("Source host · {source_host}"))),
            )
            .child(icon_button(
                p,
                "launch-close",
                "×",
                "Close",
                cx.listener(|s, _, _, cx| s.close_launch(cx)),
            ));

        let mut body = crate::preferences::layout::measure().gap_3();
        match launch {
            Launch::Worker(draft) => {
                body = body
                    .child(self.host_row(p, draft, cx))
                    .child(field(p, "Task", Textarea::new(&draft.task)))
                    .child(self.runtime_row(p, &choice, cx))
                    .child(self.mode_row(p, draft, cx))
                    .child(self.model_row(p, &choice, cx))
                    .child(self.worker_options_rows(p, draft, &choice, cx));
                if let Some(note) = &draft.rules_note {
                    body = body.child(small(p, note.clone()));
                }
            }
            Launch::Handoff(draft) => {
                // The request is the one field every handoff needs, so it leads.
                // Below a long list of destination checkouts it was off screen.
                body = body
                    .child(field(p, "Request", Textarea::new(&draft.request)))
                    .child(self.runtime_row(p, &choice, cx));
                let targets = self.handoff_destinations(cx);
                if !targets.is_empty() || draft.destination.is_some() {
                    let mut chips = row().flex_wrap().gap_1().child(choice_button(
                        p,
                        "handoff-same-host",
                        source_host.to_owned(),
                        draft.destination.is_none(),
                        true,
                        cx.listener(|s, _, _, cx| {
                            if let Some(Launch::Handoff(d)) = &mut s.launch
                                && d.destination.is_some()
                            {
                                d.destination = None;
                                d.choice.model = None;
                                d.choice.error = None;
                            }
                            cx.notify();
                        }),
                    ));
                    for (index, target) in targets.into_iter().enumerate() {
                        let chosen = draft
                            .destination
                            .as_ref()
                            .is_some_and(|d| d.id == target.id && d.project == target.project);
                        let label = format!("{} · {}", target.name, target.project.display());
                        chips = chips.child(choice_button(
                            p,
                            ("handoff-host", index),
                            label,
                            chosen,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                if let Some(Launch::Handoff(d)) = &mut s.launch {
                                    if let Some(model) = &d.choice.model
                                        && !target
                                            .routes
                                            .contains(&d.choice.runtime.route(Some(model.clone())))
                                    {
                                        d.choice.model = None;
                                    }
                                    d.choice.error = None;
                                    d.destination = Some(target.clone());
                                }
                                s.launch_picker = None;
                                cx.notify();
                            }),
                        ));
                    }
                    // A host with many checkouts of this repository must not push
                    // the model and permission fields out of the sheet.
                    body = body.child(field(
                        p,
                        "Destination host",
                        div()
                            .id("handoff-hosts")
                            .max_h(px(132.))
                            .overflow_y_scrollbar()
                            .child(chips),
                    ));
                } else {
                    body = body.child(field(
                        p,
                        "Destination host",
                        div().child(source_host.to_owned()),
                    ));
                }
                body = body.child(self.model_row(p, &choice, cx));
            }
        }
        if let Some(picker) = picker {
            body = body.child(
                col()
                    .p_2()
                    .border_1()
                    .border_color(rgb(p.line))
                    .bg(rgb(p.bg))
                    .child(picker),
            );
        }
        body = body.child(self.permission_row(p, &choice, cx));
        match launch {
            Launch::Worker(_) => {}
            Launch::Handoff(_) => {
                let route = choice.runtime.route(choice.model.clone());
                if let Some(notice) = self.store.as_ref().and_then(|store| {
                    let source = store.thread_route(Some(&choice.owner));
                    ox_desk_core::handoff::provider_notice(&source, &route)
                }) {
                    body = body.child(small(p, notice));
                }
            }
        }
        // The reason a start was refused stays beside the button that was pressed.
        // In the scrolling fields it can sit below the fold, and the button then
        // looks as if it did nothing.
        let refusal = choice.error.as_deref().map(|error| {
            let location = match kind {
                LaunchKind::Handoff => "Desktop → Continue in → Start",
                _ => "Desktop → Worker launch → Start",
            };
            crate::kit::error_banner_dismiss(
                p,
                ("launch-error", "Copy"),
                error,
                (location, Some(self.project.clone())),
                |_, report, _, cx| cx.emit(report),
                "launch-error-dismiss",
                cx.listener(|s, _, _, cx| s.set_launch_choice(|_| {}, cx)),
                cx,
            )
        });
        let footer = row()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .justify_end()
            .child(toolbar_button(
                p,
                "launch-cancel",
                "Cancel",
                true,
                cx.listener(|s, _, _, cx| s.close_launch(cx)),
            ))
            .child(button(
                p,
                "launch-submit",
                if self.handoff_pending.is_some() && kind == LaunchKind::Handoff {
                    "Starting…"
                } else {
                    submit
                },
                true,
                self.handoff_pending.is_none() || kind != LaunchKind::Handoff,
                cx.listener(|s, _, _, cx| s.submit_launch(cx)),
            ));
        let frame = col()
            .id("launch-sheet")
            .key_context(super::composer_keys::OWN_ESCAPE)
            .w_full()
            .flex_shrink_0()
            .max_h(max_height)
            .p_3()
            .gap_3()
            .border_t_1()
            .border_color(rgb(p.line))
            .bg(rgb(p.panel))
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    s.close_launch(cx);
                    cx.stop_propagation();
                }
            }));
        Some(
            frame
                .child(
                    crate::preferences::layout::measure()
                        .flex_shrink_0()
                        .child(header),
                )
                .child(
                    div()
                        .id("launch-fields")
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(body),
                )
                .children(refusal)
                .child(
                    crate::preferences::layout::measure()
                        .flex_shrink_0()
                        .child(footer),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Choice, Level, ModeRequest, WorkerMode, mode_allowed, permission_field, permission_note,
        set_permission, worker_start, yolo_confirmed,
    };
    use ox_desk_core::runtime::Runtime;

    #[test]
    fn goal_runs_on_codex_and_antigravity_and_workflow_is_claude_only() {
        assert!(mode_allowed(Runtime::Codex, WorkerMode::Goal));
        assert!(mode_allowed(Runtime::Antigravity, WorkerMode::Goal));
        assert!(!mode_allowed(Runtime::Claude, WorkerMode::Goal));
        assert!(mode_allowed(Runtime::Claude, WorkerMode::Workflow));
        assert!(!mode_allowed(Runtime::Codex, WorkerMode::Workflow));
        assert!(!mode_allowed(Runtime::Antigravity, WorkerMode::Workflow));
        for runtime in [Runtime::Codex, Runtime::Claude, Runtime::Antigravity] {
            assert!(mode_allowed(runtime, WorkerMode::Session));
        }
    }

    #[test]
    fn inherit_is_an_absent_permission_field() {
        assert_eq!(permission_field(ModeRequest::Inherit), None);
        assert_eq!(
            permission_field(ModeRequest::Level(Level::Read)),
            Some(ModeRequest::Level(Level::Read))
        );
    }

    #[test]
    fn empty_task_is_refused_before_anything_is_sent() {
        for task in ["", "   ", "\n\t"] {
            let error = worker_start(
                "s1",
                Runtime::Claude,
                WorkerMode::Session,
                ModeRequest::Inherit,
                None,
                task,
            )
            .unwrap_err();
            assert_eq!(error, "Write the task for the worker.");
        }
    }

    #[test]
    fn task_is_trimmed_and_choosing_yolo_is_the_confirmation() {
        let start = worker_start(
            "s1",
            Runtime::Claude,
            WorkerMode::Session,
            ModeRequest::Level(Level::Yolo),
            Some("  "),
            "  fix the build \n",
        )
        .unwrap();
        assert_eq!(start.task, "fix the build");
        assert_eq!(start.model, None);
        assert!(start.yolo_confirmed);
        assert_eq!(start.permission, Some(ModeRequest::Level(Level::Yolo)));
        assert_eq!(start.parent, "s1");
    }

    #[test]
    fn yolo_is_confirmed_only_when_yolo_is_chosen() {
        assert!(yolo_confirmed(ModeRequest::Level(Level::Yolo)));
        assert!(!yolo_confirmed(ModeRequest::Level(Level::Read)));
        assert!(!yolo_confirmed(ModeRequest::Inherit));
    }

    #[test]
    fn changing_permission_clears_the_error() {
        let mut choice = Choice {
            owner: "s1".into(),
            runtime: Runtime::Claude,
            model: None,
            permission: ModeRequest::Level(Level::Yolo),
            error: Some("old".into()),
        };
        set_permission(&mut choice, ModeRequest::Level(Level::Classifier));
        assert_eq!(choice.error, None);
    }

    #[test]
    fn codex_worker_accepts_its_subscription_and_goal_needs_codex() {
        let subscription = worker_start(
            "s1",
            Runtime::Codex,
            WorkerMode::Session,
            ModeRequest::Inherit,
            None,
            "task",
        );
        assert_eq!(subscription.unwrap().route(), Runtime::Codex.route(None));
        let goal_on_claude = worker_start(
            "s1",
            Runtime::Claude,
            WorkerMode::Goal,
            ModeRequest::Inherit,
            None,
            "task",
        );
        assert!(goal_on_claude.is_err());
        let goal_on_codex = worker_start(
            "s1",
            Runtime::Codex,
            WorkerMode::Goal,
            ModeRequest::Inherit,
            Some("gpt-x"),
            "task",
        )
        .unwrap();
        assert_eq!(goal_on_codex.mode, WorkerMode::Goal);
        assert_eq!(goal_on_codex.model.as_deref(), Some("gpt-x"));
    }

    #[test]
    fn a_handoff_without_a_chosen_mode_names_the_saved_start_mode() {
        let note = super::handoff_inherit_note(Runtime::Codex);
        assert!(note.contains("new Codex sessions") && note.contains("this session's mode"));
    }

    #[test]
    fn yolo_note_names_the_consequence() {
        assert!(
            permission_note(ModeRequest::Level(Level::Yolo), Runtime::Claude).contains("no review")
        );
    }

    #[test]
    fn worker_options_validate_checkout_time_limit_and_subscription_model() {
        let mut start = worker_start(
            "s1",
            Runtime::Claude,
            WorkerMode::Session,
            ModeRequest::Inherit,
            None,
            "Audit tests",
        )
        .unwrap();
        super::apply_worker_options(
            &mut start,
            " /repo/.worktrees/fix ",
            "90",
            "claude-sonnet-4-6",
        )
        .unwrap();
        assert_eq!(
            start.checkout.as_deref(),
            Some(std::path::Path::new("/repo/.worktrees/fix"))
        );
        assert_eq!(start.max_minutes, Some(90));
        assert_eq!(
            start.subscription_model.as_deref(),
            Some("claude-sonnet-4-6")
        );

        for bad_minutes in ["0", "10081", "-5", "abc"] {
            let mut copy = start.clone();
            assert!(super::apply_worker_options(&mut copy, "", bad_minutes, "").is_err());
        }
        let mut max_ok = start.clone();
        super::apply_worker_options(&mut max_ok, "", "10080", "").unwrap();
        assert_eq!(max_ok.max_minutes, Some(10080));

        // Codex and API-billed workers ignore subscription_model.
        let mut codex = worker_start(
            "s1",
            Runtime::Codex,
            WorkerMode::Session,
            ModeRequest::Inherit,
            None,
            "Audit tests",
        )
        .unwrap();
        super::apply_worker_options(&mut codex, "", "30", "claude-sonnet-4-6").unwrap();
        assert_eq!(codex.subscription_model, None);
        assert_eq!(codex.max_minutes, Some(30));

        // Invalid model ID on Claude subscription fails validation.
        let mut bad_model = start.clone();
        assert!(super::apply_worker_options(&mut bad_model, "", "", "bad model!").is_err());
    }
}
