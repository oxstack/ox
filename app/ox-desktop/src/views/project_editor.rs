//! A window that defines a new project on a host or edits one: its name, repository,
//! folders, pin and worker rules. Every change is one request the host answers with all
//! of its projects; a refusal shows the host's sentence here.
use crate::{
    appearance::Palette,
    defined::workers::{Form, YOLO_WARNING, worker_routes},
    kit::{button, choice_button, col, danger_button, input, row, small},
    platform::HostLink,
};
use gpui::{prelude::*, *};
use gpui_component::{Root, input::InputState};
use ox_desk_core::{
    desktop_behavior::WorkerApprovals,
    host_protocol::{Project, ProjectEdit, ProjectResults, SessionStart},
    modes::Level,
    store::Route,
};
use std::{path::PathBuf, rc::Rc};

/// The host the project lives on.
pub(crate) struct Target {
    pub link: HostLink,
    pub host_name: String,
    /// The routes the host offers.
    pub routes: Vec<Route>,
    /// The host takes worker rules (`PROJECT_WORKER_RULES`).
    pub worker_rules: bool,
    pub read_worker_commands: bool,
    /// The host makes Git worktrees for sessions (`host_protocol::WORKTREES`).
    pub worktrees: bool,
    /// Every project the host defines, to name a folder's current owner.
    pub others: Vec<Project>,
    /// The revision of the host's projects those come from.
    pub revision: Option<u64>,
}
pub(crate) enum Mode {
    New(Vec<PathBuf>),
    Edit(Box<Project>),
}
type Saved = Rc<dyn Fn(&crate::defined::Edited, &mut App)>;

pub(crate) fn open(
    target: Target,
    mode: Mode,
    saved: impl Fn(&crate::defined::Edited, &mut App) + 'static,
    cx: &mut App,
) -> Result<(), String> {
    let title = match &mode {
        Mode::New(_) => format!("New project on {}", target.host_name),
        Mode::Edit(p) => format!("{} on {}", p.name, target.host_name),
    };
    let bounds = Bounds::centered(None, size(px(560.), px(640.)), cx);
    let saved: Saved = Rc::new(saved);
    cx.open_window(
        WindowOptions {
            // Tiling window managers float it over the window it was opened from.
            // On a Mac the same kind would stay above every other application.
            kind: if cfg!(target_os = "linux") {
                WindowKind::Floating
            } else {
                WindowKind::Normal
            },
            ..crate::chrome::window_options(
                title.clone(),
                bounds,
                Some(size(px(360.), px(360.))),
                Some("dev.ox.desktop"),
            )
        },
        move |w, cx| {
            crate::appearance::observe_window(w);
            crate::chrome::observe_window(w);
            let view = cx.new(|cx| Editor::new(title, target, mode, saved, w, cx));
            cx.new(|cx| Root::new(view, w, cx))
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

struct Fields {
    default: Entity<InputState>,
    os: Entity<InputState>,
    named: Entity<InputState>,
    background: Entity<InputState>,
    days: Entity<InputState>,
    minutes: Entity<InputState>,
    per_parent: Entity<InputState>,
}

impl Fields {
    fn all(&self) -> [&Entity<InputState>; 7] {
        [
            &self.default,
            &self.os,
            &self.named,
            &self.background,
            &self.days,
            &self.minutes,
            &self.per_parent,
        ]
    }
}

#[derive(Clone)]
enum PendingWorktreeHooks {
    Create {
        name: Option<String>,
        operation_id: String,
        prompts: Vec<ox_desk_core::host_protocol::HookApprovalPrompt>,
    },
    Remove {
        path: PathBuf,
        force: bool,
        operation_id: String,
        prompts: Vec<ox_desk_core::host_protocol::HookApprovalPrompt>,
    },
}

struct Editor {
    title: String,
    target: Target,
    session: crate::defined::Session,
    name: Entity<InputState>,
    repository: Entity<InputState>,
    form: Form,
    /// Where the project's new sessions start, as this window has it.
    new_session: SessionStart,
    /// That value as the editor opened it, so an unchanged choice is never sent.
    opened_new_session: SessionStart,
    /// A new project: the host creates it in its own folder, so the choice is hidden.
    creating: bool,
    /// The repository's worktrees, and what each holds.
    worktrees: Vec<ox_desk_core::host_protocol::WorktreeInfo>,
    /// Optional name for creating a new worktree (`ox/<name>`).
    worktree_name: Entity<InputState>,
    /// Why the listing failed; cleared by the next successful listing.
    worktrees_error: Option<String>,
    /// Why the last removal failed; kept until the next removal, so the reload
    /// that follows a failure does not wipe the explanation.
    worktree_action_error: Option<String>,
    /// A worktree the person asked to remove that holds files Git would delete with it.
    confirming: Option<PathBuf>,
    /// Ask before such a removal; the setting that turns this off is in Settings.
    confirm_worktree_removal: bool,
    pending_worktree_hooks: Option<PendingWorktreeHooks>,
    /// The folders as the editor opened them.
    opened_folders: Vec<PathBuf>,
    _escape: Option<Subscription>,
    /// The rules as the editor opened them, to tell what this person changed.
    opened: Form,
    fields: Fields,
    busy: bool,
    error: Option<String>,
    saved: Saved,
}

/// Trim an optional worktree name and delegate slug normalization and truncation to the host.
fn normalize_worktree_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn level_label(level: Level) -> &'static str {
    match level {
        Level::Read => "Read only",
        Level::Write => "Workspace",
        Level::Classifier => "Auto-review",
        Level::Yolo => "YOLO",
    }
}

impl Editor {
    fn new(
        title: String,
        target: Target,
        mode: Mode,
        saved: Saved,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (project, folders) = match mode {
            Mode::New(folders) => (None, folders),
            Mode::Edit(p) => {
                let folders = p.folders.clone();
                (Some(*p), folders)
            }
        };
        let form = Form::new(project.as_ref().and_then(|p| p.workers.as_ref()));
        let field = |text: &str, hint: &str, w: &mut Window, cx: &mut Context<Self>| {
            crate::kit::field(text, hint, false, w, cx)
        };
        let fields = Fields {
            default: field(
                &form.placement_default,
                "Not set · a host or label:NAME",
                w,
                cx,
            ),
            os: field(&form.placement_os, "Not set · linux or macos", w, cx),
            named: field(
                &form.placement_named,
                "Not set · gpu=studio, big=label:big",
                w,
                cx,
            ),
            background: field(&form.background_placement, "Named rule or off", w, cx),
            days: field(&form.result_max_age_days, "Not set", w, cx),
            minutes: field(&form.default_max_minutes, "Not set", w, cx),
            per_parent: field(&form.max_per_parent, "Not set", w, cx),
        };
        let mut editor = Self {
            title,
            name: field(
                project.as_ref().map_or("", |p| p.name.as_str()),
                "Name",
                w,
                cx,
            ),
            repository: field(
                project
                    .as_ref()
                    .and_then(|p| p.repository.as_deref())
                    .unwrap_or(""),
                "owner/repo or a Git URL (optional)",
                w,
                cx,
            ),
            new_session: project
                .as_ref()
                .and_then(|p| p.new_session)
                .unwrap_or_default(),
            opened_new_session: project
                .as_ref()
                .and_then(|p| p.new_session)
                .unwrap_or_default(),
            creating: project.is_none(),
            opened_folders: folders.clone(),
            _escape: None,
            session: crate::defined::Session {
                opened: project.clone(),
                project,
                folders,
                others: target.others.clone(),
                revision: target.revision,
            },
            target,
            opened: form.clone(),
            form,
            fields,
            busy: false,
            error: None,
            worktrees: Vec::new(),
            worktree_name: field("", "Optional name (creates ox/<name>)", w, cx),
            worktrees_error: None,
            worktree_action_error: None,
            confirming: None,
            confirm_worktree_removal: crate::workspace_state::confirm_worktree_removal(),
            pending_worktree_hooks: None,
            saved,
        };
        editor.reload_worktrees(w, cx);
        let name = editor.name.read(cx).focus_handle(cx);
        w.on_next_frame(move |w, cx| name.focus(w, cx));
        let window_id = w.window_handle().window_id();
        let view = cx.weak_entity();
        editor._escape = Some(cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != window_id
                || w.default_prevented()
                || event.keystroke.key != "escape"
                || event.keystroke.modifiers != Modifiers::default()
            {
                return;
            }
            if view.update(cx, |s, cx| s.escape(w, cx)).unwrap_or(false) {
                w.prevent_default();
                cx.stop_propagation();
            }
        }));
        editor
    }

    /// Escape closes the window, unless that would lose something typed here or the
    /// key belongs to an input method.
    fn escape(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let composing = [&self.name, &self.repository]
            .into_iter()
            .chain(self.fields.all())
            .chain([&self.worktree_name])
            .any(|field| field.update(cx, |f, cx| f.marked_text_range(w, cx).is_some()));
        if composing || self.busy {
            return false;
        }
        if self.edited(cx) {
            self.error =
                Some("Save this project, or close the window to discard the changes.".into());
            cx.notify();
        } else {
            w.remove_window();
        }
        true
    }

    /// Whether anything here differs from what the window opened with.
    fn edited(&self, cx: &App) -> bool {
        let opened = self.session.opened.as_ref();
        self.name.read(cx).value().trim() != opened.map_or("", |p| p.name.as_str())
            || self.repository.read(cx).value().trim()
                != opened.and_then(|p| p.repository.as_deref()).unwrap_or("")
            || self.session.folders != self.opened_folders
            || self.new_session != self.opened_new_session
            || self.read_form(cx) != self.opened
    }

    /// The checkout whose repository holds this project's worktrees.
    fn source(&self) -> Option<PathBuf> {
        self.session.folders.first().cloned()
    }

    fn reload_worktrees(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.target.worktrees {
            return;
        }
        let Some(source) = self.source() else {
            return;
        };
        let link = self.target.link.clone();
        let task = cx.background_spawn(async move { link.worktrees(&source) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, _, cx| {
                match result {
                    Ok(worktrees) => {
                        s.worktrees = worktrees;
                        s.worktrees_error = None;
                    }
                    Err(e) => s.worktrees_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_worktree(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let raw = self.worktree_name.read(cx).value().to_string();
        let name = normalize_worktree_name(&raw);
        let op_id = uuid::Uuid::new_v4().to_string();
        self.create_worktree_with_hooks(name, op_id, Vec::new(), false, w, cx);
    }

    fn create_worktree_with_hooks(
        &mut self,
        name: Option<String>,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.source() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.confirming = None;
        self.pending_worktree_hooks = None;
        self.worktree_action_error = None;
        let link = self.target.link.clone();
        let retry_name = name.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            link.new_worktree_with_hooks(
                &source,
                name.as_deref(),
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok(crate::platform::WorktreeCreateOutcome::Created(_)) => {
                        s.worktree_name
                            .update(cx, |input, cx| input.set_value("", w, cx));
                    }
                    Ok(crate::platform::WorktreeCreateOutcome::ApprovalRequired(prompts)) => {
                        s.pending_worktree_hooks = Some(PendingWorktreeHooks::Create {
                            name: retry_name,
                            operation_id: retry_op,
                            prompts,
                        });
                    }
                    Err(e) => s.worktree_action_error = Some(e.to_string()),
                }
                s.reload_worktrees(w, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove_worktree(
        &mut self,
        path: PathBuf,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op_id = uuid::Uuid::new_v4().to_string();
        self.remove_worktree_with_hooks(path, force, op_id, Vec::new(), false, w, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn remove_worktree_with_hooks(
        &mut self,
        path: PathBuf,
        force: bool,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.source() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.confirming = None;
        self.pending_worktree_hooks = None;
        self.worktree_action_error = None;
        let link = self.target.link.clone();
        let retry_path = path.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            link.remove_worktree_with_hooks(
                &source,
                &path,
                force,
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok(crate::platform::WorktreeRemoveOutcome::Removed) => {}
                    Ok(crate::platform::WorktreeRemoveOutcome::ApprovalRequired(prompts)) => {
                        s.pending_worktree_hooks = Some(PendingWorktreeHooks::Remove {
                            path: retry_path,
                            force,
                            operation_id: retry_op,
                            prompts,
                        });
                    }
                    Err(e) => s.worktree_action_error = Some(e.to_string()),
                }
                s.reload_worktrees(w, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The rules as the fields hold them now.
    fn read_form(&self, cx: &App) -> Form {
        let value = |f: &Entity<InputState>| f.read(cx).value().to_string();
        Form {
            placement_default: value(&self.fields.default),
            placement_os: value(&self.fields.os),
            placement_named: value(&self.fields.named),
            background_placement: value(&self.fields.background),
            result_max_age_days: value(&self.fields.days),
            default_max_minutes: value(&self.fields.minutes),
            max_per_parent: value(&self.fields.per_parent),
            ..self.form.clone()
        }
    }

    fn send(&mut self, edit: ProjectEdit, close: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let link = self.target.link.clone();
        let revision = self.session.revision;
        let task = cx.background_spawn(async move { link.edit_project(edit, revision) });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok(edited) => {
                        s.session.saved(&edited);
                        (s.saved)(&edited, cx);
                        if close {
                            w.remove_window();
                            return;
                        }
                    }
                    Err(e) => {
                        let message = e.to_string();
                        if crate::defined::Session::stale(&message) {
                            s.reread(cx);
                        }
                        s.error = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Read the host's projects again after a stale refusal. What the person typed stays,
    /// so Save retries against the current revision.
    fn reread(&mut self, cx: &mut Context<Self>) {
        let link = self.target.link.clone();
        let task = cx.background_spawn(async move { link.defined_projects() });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(fresh)) = task.await {
                let _ = this.update(cx, |s, cx| {
                    s.session.reread(&fresh);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().to_string();
        let repository = self.repository.read(cx).value().to_string();
        let edit = match (&self.session.opened, &self.session.project) {
            (Some(opened), Some(current)) => {
                // Apply onto the host's current copy only what this person changed since
                // the editor opened, so a change another device made meanwhile survives.
                let workers = if self.target.worker_rules {
                    match self
                        .read_form(cx)
                        .rebase(&self.opened, current.workers.as_ref())
                    {
                        Ok(w) => Some(w),
                        Err(e) => {
                            self.error = Some(e);
                            cx.notify();
                            return;
                        }
                    }
                } else {
                    None
                };
                match crate::defined::changes_with_sessions(
                    opened,
                    current,
                    &name,
                    &repository,
                    self.session.folders.clone(),
                    workers,
                    (self.new_session != self.opened_new_session).then_some(self.new_session),
                ) {
                    Ok(Some(edit)) => Ok(edit),
                    Ok(None) => {
                        w.remove_window();
                        return;
                    }
                    Err(e) => Err(e),
                }
            }
            _ => crate::defined::create(&name, &repository, self.session.folders.clone()),
        };
        match edit {
            Ok(edit) => self.send(edit, true, w, cx),
            Err(e) => {
                self.error = Some(e);
                cx.notify();
            }
        }
    }

    fn add_folders(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        if let Some(host) = self.target.link.remote().cloned() {
            let handle = w.window_handle();
            self.error = super::remote_project::open(
                host,
                None,
                move |path, _, cx| {
                    let _ = handle.update(cx, |_, _, cx| {
                        this.update(cx, |s, cx| s.take_folders(vec![path], cx))
                    });
                },
                cx,
            )
            .err();
            cx.notify();
            return;
        }
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = choice.await {
                let _ = this.update(cx, |s, cx| s.take_folders(paths, cx));
            }
        })
        .detach();
    }

    fn take_folders(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.session.folders.extend(paths);
        self.session.folders =
            ox_desk_core::projects::dedup_folders(std::mem::take(&mut self.session.folders));
        cx.notify();
    }

    fn choices<T: Clone + PartialEq + 'static>(
        &self,
        p: Palette,
        id: &'static str,
        current: Option<T>,
        options: Vec<(Option<T>, String)>,
        set: fn(&mut Form, Option<T>),
        cx: &mut Context<Self>,
    ) -> Div {
        let mut line = row().flex_wrap().gap_1();
        for (i, (value, label)) in options.into_iter().enumerate() {
            let chosen = value == current;
            line = line.child(choice_button(
                p,
                (id, i),
                label,
                chosen,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    set(&mut s.form, value.clone());
                    cx.notify();
                }),
            ));
        }
        line
    }

    fn worker_rules(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let routes = worker_routes(&self.target.routes);
        let route_options = || {
            std::iter::once((None, "Not set".to_owned()))
                .chain(routes.iter().map(|r| (Some(r.clone()), r.label())))
                .collect::<Vec<_>>()
        };
        let labelled = |label: &'static str, body: AnyElement| {
            col().gap_1().child(small(p, label)).child(body)
        };
        let mut section = col()
            .gap_2()
            .child(div().pt_2().child("Worker rules"))
            .child(small(
                p,
                "Blank or Not set inherits the rule from an enclosing project, if one sets it, else the host's own setting.",
            ))
            .child(labelled("Placement · default host", input(&self.fields.default).into_any_element()))
            .child(labelled("Placement · operating system", input(&self.fields.os).into_any_element()))
            .child(labelled("Placement · named rules", input(&self.fields.named).into_any_element()))
            .child(labelled("Background preference", input(&self.fields.background).into_any_element()))
            .child(small(p, "Suggest a named rule for long tasks that can run away from this host. Enter off to disable inherited advice."))
            .child(labelled(
                "Results kept on",
                self.choices(
                    p,
                    "results",
                    self.form.results,
                    vec![
                        (None, "Not set".into()),
                        (Some(ProjectResults::Branch), "A branch".into()),
                        (Some(ProjectResults::Ref), "A ref".into()),
                        (Some(ProjectResults::Direct), "Directly between hosts".into()),
                    ],
                    |f, v| f.results = v,
                    cx,
                )
                .into_any_element(),
            ))
            .child(labelled("Keep results for (days)", input(&self.fields.days).into_any_element()))
            .child(labelled(
                "Default route (advice for the agent)",
                self.choices(
                    p,
                    "default-route",
                    self.form.default_route.clone(),
                    route_options(),
                    |f, v| f.default_route = v,
                    cx,
                )
                .into_any_element(),
            ))
            .child(labelled(
                "Default time limit (minutes, 1 to 10080)",
                input(&self.fields.minutes).into_any_element(),
            ))
            .child(div().pt_2().child("Guardrails"))
            .child(small(
                p,
                "All off unless set. They bind workers an agent starts; a worker you start yourself is not limited, and the Start worker sheet lists every host and route.",
            ));
        let limited = self.form.allowed_routes.clone();
        let mut allowed = row().flex_wrap().gap_1().child(button(
            p,
            "limit-routes",
            if limited.is_some() {
                "✓ Limit routes"
            } else {
                "Limit routes"
            },
            false,
            !self.busy,
            cx.listener(move |s, _, _, cx| {
                let offered = worker_routes(&s.target.routes);
                let on = s.form.allowed_routes.is_none();
                s.form.limit_routes(on, &offered);
                cx.notify();
            }),
        ));
        if let Some(chosen) = &limited {
            for (i, route) in routes.iter().enumerate() {
                let on = chosen.contains(route);
                let r = route.clone();
                allowed = allowed.child(button(
                    p,
                    ("allowed-route", i),
                    if on {
                        format!("✓ {}", route.label())
                    } else {
                        route.label()
                    },
                    false,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.form.toggle_allowed(&r);
                        cx.notify();
                    }),
                ));
            }
        }
        section = section
            .child(labelled("Allowed routes", allowed.into_any_element()))
            .child(labelled(
                "Most permissive mode for agent workers",
                self.choices(
                    p,
                    "max-permission",
                    self.form.max_permission,
                    std::iter::once((None, "Not set".to_owned()))
                        .chain(Level::ALL.map(|l| (Some(l), level_label(l).to_owned())))
                        .collect(),
                    |f, v| f.max_permission = v,
                    cx,
                )
                .into_any_element(),
            ))
            .child(labelled(
                "Workers running at once per session",
                input(&self.fields.per_parent).into_any_element(),
            ))
            .child(labelled(
                "Who answers worker approvals",
                self.choices(
                    p,
                    "approvals",
                    self.form.approvals,
                    vec![
                        (None, "Not set".into()),
                        (Some(WorkerApprovals::Parent), "The parent agent".into()),
                        (Some(WorkerApprovals::Operator), "A person".into()),
                    ],
                    |f, v| f.approvals = v,
                    cx,
                )
                .into_any_element(),
            ))
            .when(self.target.read_worker_commands, |section| {
                section.child(labelled(
                    "One-time commands from read workers on this host",
                    self.choices(
                        p,
                        "parent-read-commands",
                        self.form.parent_read_commands,
                        vec![
                            (None, "Not set".into()),
                            (Some(true), "YOLO parent can answer".into()),
                            (Some(false), "A person".into()),
                        ],
                        |f, v| f.parent_read_commands = v,
                        cx,
                    )
                    .into_any_element(),
                ))
            })
            .child(labelled(
                "YOLO for workers and handoffs in every folder and subdirectory of this project",
                col()
                    .gap_1()
                    .child(self.choices(
                        p,
                        "yolo-grant",
                        self.form.yolo_grant,
                        vec![
                            (None, "Not set".into()),
                            (Some(true), "Granted".into()),
                            (Some(false), "Not granted".into()),
                        ],
                        |f, v| f.yolo_grant = v,
                        cx,
                    ))
                    .child(small(p, YOLO_WARNING))
                    .into_any_element(),
            ));
        if let Some(project) = &self.session.project
            && !project.yolo_grant_folders.is_empty()
        {
            section = section.child(small(
                p,
                format!(
                    "Also granted by codeox.toml: {}",
                    project
                        .yolo_grant_folders
                        .iter()
                        .map(|f| f.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        section
    }
}

impl Render for Editor {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut panel = col()
            .id("project-editor")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_2()
            .child(small(p, format!("On {}", self.target.host_name)))
            .child(crate::preferences::layout::field(
                p,
                "Project name",
                input(&self.name),
            ))
            .child(crate::preferences::layout::field(
                p,
                "Repository",
                input(&self.repository),
            ));
        if let Some(project) = &self.session.project
            && let Some(repo) = &project.repository
        {
            panel = panel.child(small(p, format!("Repository · {repo}")));
        }
        if self.target.worktrees && !self.creating {
            panel = panel
                .child(crate::preferences::layout::section(p, "New sessions"))
                .child(
                    row()
                        .gap_2()
                        .child(choice_button(
                            p,
                            "session-start-checkout",
                            "Project checkout",
                            self.new_session == SessionStart::Checkout,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.new_session = SessionStart::Checkout;
                                cx.notify();
                            }),
                        ))
                        .child(choice_button(
                            p,
                            "session-start-worktree",
                            "New worktree",
                            self.new_session == SessionStart::Worktree,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.new_session = SessionStart::Worktree;
                                cx.notify();
                            }),
                        )),
                )
                .child(small(
                    p,
                    "A worktree starts from HEAD on a branch ox/… under .worktrees/. Uncommitted changes are not copied into it.",
                ));
            let linked: Vec<_> = self.worktrees.iter().filter(|w| !w.main).cloned().collect();
            panel = panel
                .child(crate::preferences::layout::section(p, "Worktrees"))
                .child(
                    row()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(input(&self.worktree_name)))
                        .child(button(
                            p,
                            "worktree-create",
                            "New worktree",
                            false,
                            !self.busy && self.source().is_some(),
                            cx.listener(|s, _, w, cx| s.create_worktree(w, cx)),
                        )),
                );
            if let Some(error) = &self.worktree_action_error {
                panel = panel.child(div().text_color(rgb(p.error)).child(error.clone()));
            }
            if let Some(error) = &self.worktrees_error {
                panel = panel.child(div().text_color(rgb(p.error)).child(error.clone()));
            }
            for worktree in linked {
                let name = worktree
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| worktree.path.display().to_string());
                let branch = worktree.branch.clone().unwrap_or_else(|| "detached".into());
                let state = if worktree.submodules {
                    "submodules".to_owned()
                } else if worktree.unverified > 0 {
                    format!("{} hidden by Git", worktree.unverified)
                } else {
                    match (worktree.dirty, worktree.ignored) {
                        (0, 0) => "clean".to_owned(),
                        (dirty, 0) => format!("{dirty} uncommitted"),
                        (0, ignored) => format!("{ignored} ignored files"),
                        (dirty, ignored) => format!("{dirty} uncommitted, {ignored} ignored"),
                    }
                };
                // A worktree OX did not make needs force, and so does one holding
                // files Git status reports or ignores.
                let needs_confirmation = worktree.dirty > 0 || worktree.ignored > 0 || !worktree.ox;
                let confirming = self.confirming.as_deref() == Some(worktree.path.as_path());
                let confirm_setting = self.confirm_worktree_removal;
                let path = worktree.path.clone();
                let for_remove = path.clone();
                let for_force = path.clone();
                let line = row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{name} · {branch} · {state}")),
                    )
                    .when(!confirming && !self.busy, |r| {
                        r.child(button(
                            p,
                            SharedString::from(format!("worktree-remove-{name}")),
                            "Remove",
                            false,
                            true,
                            cx.listener(move |s, _, w, cx| {
                                if needs_confirmation && confirm_setting {
                                    s.confirming = Some(for_remove.clone());
                                    cx.notify();
                                } else {
                                    s.remove_worktree(
                                        for_remove.clone(),
                                        needs_confirmation,
                                        w,
                                        cx,
                                    );
                                }
                            }),
                        ))
                    })
                    .when(confirming, |r| {
                        r.child(danger_button(
                            p,
                            SharedString::from(format!("worktree-force-{name}")),
                            "Remove anyway",
                            !self.busy,
                            cx.listener(move |s, _, w, cx| {
                                s.remove_worktree(for_force.clone(), true, w, cx);
                            }),
                        ))
                        .child(button(
                            p,
                            SharedString::from(format!("worktree-keep-{name}")),
                            "Keep",
                            false,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.confirming = None;
                                cx.notify();
                            }),
                        ))
                    });
                panel = panel.child(line);
            }
        }
        if let Some(pending) = self.pending_worktree_hooks.clone() {
            let prompts = match &pending {
                PendingWorktreeHooks::Create { prompts, .. }
                | PendingWorktreeHooks::Remove { prompts, .. } => prompts,
            };
            let sha256s: Vec<String> = prompts.iter().map(|pr| pr.sha256.clone()).collect();
            let for_approve = pending.clone();
            let for_skip = pending.clone();
            let mut sheet = crate::kit::inline_sheet(p, "worktree-hook-approval")
                .border_color(rgb(p.warning))
                .child(crate::kit::micro_label(p, "WORKTREE HOOK APPROVAL"))
                .child(small(
                    p,
                    "Approve these exact SHA-256 script digests before running repository worktree hooks, or skip them once.",
                ));
            for pr in prompts {
                sheet = sheet
                    .child(
                        div()
                            .font_family(crate::appearance::LABEL_FONT)
                            .text_size(p.text(crate::appearance::Step::Meta))
                            .text_color(rgb(p.fg))
                            .child(format!("{} · {}", pr.label, pr.command_display)),
                    )
                    .child(
                        div()
                            .font_family(crate::appearance::LABEL_FONT)
                            .text_size(p.text(crate::appearance::Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(format!("SHA-256: {}", pr.sha256)),
                    )
                    .when_some(pr.script_excerpt.clone(), |s, excerpt| {
                        s.child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.line))
                                .font_family(crate::appearance::LABEL_FONT)
                                .text_size(p.text(crate::appearance::Step::Meta))
                                .text_color(rgb(p.muted))
                                .child(excerpt),
                        )
                    });
            }
            sheet = sheet.child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .pt_1()
                    .child(button(
                        p,
                        "approve-worktree-hooks",
                        "Approve SHA-256 & run",
                        false,
                        !self.busy,
                        cx.listener(move |s, _, w, cx| match &for_approve {
                            PendingWorktreeHooks::Create {
                                name, operation_id, ..
                            } => {
                                s.create_worktree_with_hooks(
                                    name.clone(),
                                    operation_id.clone(),
                                    sha256s.clone(),
                                    false,
                                    w,
                                    cx,
                                );
                            }
                            PendingWorktreeHooks::Remove {
                                path,
                                force,
                                operation_id,
                                ..
                            } => {
                                s.remove_worktree_with_hooks(
                                    path.clone(),
                                    *force,
                                    operation_id.clone(),
                                    sha256s.clone(),
                                    false,
                                    w,
                                    cx,
                                );
                            }
                        }),
                    ))
                    .child(button(
                        p,
                        "skip-worktree-hooks",
                        "Skip hooks",
                        false,
                        !self.busy,
                        cx.listener(move |s, _, w, cx| match &for_skip {
                            PendingWorktreeHooks::Create {
                                name, operation_id, ..
                            } => {
                                s.create_worktree_with_hooks(
                                    name.clone(),
                                    operation_id.clone(),
                                    Vec::new(),
                                    true,
                                    w,
                                    cx,
                                );
                            }
                            PendingWorktreeHooks::Remove {
                                path,
                                force,
                                operation_id,
                                ..
                            } => {
                                s.remove_worktree_with_hooks(
                                    path.clone(),
                                    *force,
                                    operation_id.clone(),
                                    Vec::new(),
                                    true,
                                    w,
                                    cx,
                                );
                            }
                        }),
                    ))
                    .child(button(
                        p,
                        "cancel-worktree-hooks",
                        "Cancel",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.pending_worktree_hooks = None;
                            cx.notify();
                        }),
                    )),
            );
            panel = panel.child(sheet);
        }
        panel = panel.child(crate::preferences::layout::section(p, "Folders"));
        if self.session.folders.is_empty() {
            panel = panel.child(small(p, "Add the folders this project covers."));
        }
        let sole = self.session.folders.len() == 1;
        for (i, folder) in self.session.folders.iter().enumerate() {
            let owner = ox_desk_core::projects::owner(&self.session.others, folder)
                .filter(|o| self.session.project.as_ref().is_none_or(|p| p.id != o.id))
                .map(|o| format!(" · now in {}", o.name))
                .unwrap_or_default();
            let path = folder.clone();
            panel = panel.child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{}{owner}", folder.display())),
                    )
                    .child(button(
                        p,
                        ("remove-folder", i),
                        "Remove",
                        false,
                        !self.busy && !sole,
                        cx.listener(move |s, _, _, cx| {
                            s.session.folders.retain(|f| *f != path);
                            cx.notify();
                        }),
                    )),
            );
        }
        panel = panel.child(button(
            p,
            "add-folder",
            "Add folder…",
            false,
            !self.busy,
            cx.listener(|s, _, w, cx| s.add_folders(w, cx)),
        ));
        if self.session.project.is_some() && self.target.worker_rules {
            panel = panel.child(self.worker_rules(p, cx));
        }
        if let Some(error) = &self.error {
            panel = panel.child(crate::kit::banner_tone_dismiss(
                p,
                "project-editor-error",
                "project-editor-error-dismiss",
                p.error,
                error.clone(),
                cx.listener(|s, _, _, cx| {
                    s.error = None;
                    cx.notify();
                }),
            ));
        }
        let mut actions = row().flex_wrap().gap_2().pt_2().child(button(
            p,
            "save-project",
            if self.session.project.is_some() {
                "Save"
            } else {
                "Create project"
            },
            true,
            !self.busy,
            cx.listener(|s, _, w, cx| s.save(w, cx)),
        ));
        if let Some(project) = &self.session.project {
            let pinned = project.pinned_at.is_some();
            let pin = crate::defined::pin(project, !pinned);
            let delete = crate::defined::delete(project);
            actions = actions
                .child(button(
                    p,
                    "pin-project",
                    if pinned { "Unpin" } else { "Pin" },
                    false,
                    !self.busy,
                    cx.listener(move |s, _, w, cx| s.send(pin.clone(), false, w, cx)),
                ))
                .child(danger_button(
                    p,
                    "delete-project",
                    "Delete project",
                    !self.busy,
                    cx.listener(move |s, _, w, cx| s.send(delete.clone(), true, w, cx)),
                ));
        }
        actions = actions.child(button(
            p,
            "cancel-project-edit",
            "Cancel",
            false,
            true,
            cx.listener(|_, _, w, _| w.remove_window()),
        ));
        panel = panel.child(actions);
        if self.session.project.is_some() {
            panel = panel.child(small(
                p,
                "Deleting removes only the project's definition. Its sessions and files stay.",
            ));
        }
        if self.busy {
            panel = panel.child(small(p, "Saving…"));
        }
        col()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .child(crate::chrome::secondary_titlebar(
                p,
                "project-editor-titlebar",
                self.title.clone(),
                None,
                w,
                cx,
            ))
            .child(panel)
    }
}

/// The projects-file notice of the Projects page and the sidebar.
pub(crate) fn repair_notice(
    p: Palette,
    id: &str,
    notice: &crate::defined::Notice,
    host_name: Option<&str>,
    repair: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let mut col = col().gap_1();
    if let Some(sentence) = &notice.sentence {
        col = col.child(small(
            p,
            match host_name {
                Some(name) => format!("{name}: {sentence}"),
                None => sentence.clone(),
            },
        ));
        if notice.offer_repair {
            col = col
                .child(small(p, crate::defined::REPAIR_COPY))
                .child(button(
                    p,
                    SharedString::from(format!("repair-projects-{id}")),
                    if notice.busy {
                        "Repairing…"
                    } else {
                        "Repair projects file"
                    },
                    false,
                    !notice.busy,
                    repair,
                ));
        } else {
            col = col.child(small(
                p,
                "Fix the file on the host, or update the host to repair it from here.",
            ));
        }
    }
    if let Some(error) = &notice.error {
        col = col.child(div().text_color(rgb(p.error)).child(error.clone()));
    }
    for note in &notice.notes {
        col = col.child(small(p, note.clone()));
    }
    if notice.dismissable() {
        col = col.child(button(
            p,
            SharedString::from(format!("dismiss-repair-{id}")),
            "Dismiss",
            false,
            true,
            dismiss,
        ));
    }
    col
}

#[cfg(test)]
mod tests {
    use super::normalize_worktree_name;

    #[::core::prelude::v1::test]
    fn worktree_name_trims_blank_and_forwards_long_names_to_host() {
        assert_eq!(normalize_worktree_name(""), None);
        assert_eq!(normalize_worktree_name("   "), None);
        assert_eq!(
            normalize_worktree_name(" fix-auth "),
            Some("fix-auth".into())
        );
        let long = "a".repeat(200);
        assert_eq!(normalize_worktree_name(&long), Some(long));
    }
}
