//! A reviewed tool command runs in an inline terminal only after the user chooses Run.
//! A paired approval is reviewed and claimed by the host that owns it.
use super::workbench::Workbench;
use crate::{
    appearance::Palette,
    kit::{button, col, danger_button, row, small},
    terminal::{self, TerminalCommand},
};
use gpui::{prelude::FluentBuilder, *};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Scope, Server},
    links::LinkEvent,
    runtime::RequestId,
    store::Store,
    transcript::{Entry, ItemKey, item::Item},
};
use ox_host_web::terminal_protocol::OpenTerminal;
use std::path::{Path, PathBuf};

/// Accept one literal argv invocation. Leave shell expansions, pipelines and multi-step
/// scripts to the user in a blank terminal: replaying them could repeat earlier effects.
fn words(script: &str) -> Option<Vec<String>> {
    let mut quoted = None;
    let mut escaped = false;
    for c in script.chars() {
        if c.is_control() {
            return None;
        }
        if escaped {
            escaped = false;
        } else if c == '\\' && quoted != Some('\'') {
            escaped = true;
        } else if Some(c) == quoted {
            quoted = None;
        } else if quoted.is_none() && matches!(c, '\'' | '"') {
            quoted = Some(c);
        } else if (quoted != Some('\'') && matches!(c, '$' | '`'))
            || (quoted.is_none() && ";&|<>*?()[]{}~#".contains(c))
        {
            return None;
        }
    }
    if quoted.is_some() || escaped {
        return None;
    }
    shlex::split(script).filter(|argv| !argv.is_empty())
}

fn invocation(script: &str) -> Option<Vec<String>> {
    let argv = words(script)?;
    let name = Path::new(&argv[0]).file_name()?.to_str()?;
    if matches!(name, "bash" | "zsh" | "sh" | "fish") {
        let [_, option, body] = argv.as_slice() else {
            return None;
        };
        if !matches!(option.as_str(), "-c" | "-lc") {
            return None;
        }
        return words(body);
    }
    Some(argv)
}

fn interactive_sudo(argv: &[String]) -> bool {
    if !argv
        .first()
        .is_some_and(|p| Path::new(p).file_name().is_some_and(|n| n == "sudo"))
    {
        return false;
    }
    let mut args = argv[1..].iter();
    let mut standalone = false;
    while let Some(word) = args.next() {
        if word == "--" {
            return args.next().is_some() || standalone;
        }
        if !word.starts_with('-') {
            return true;
        }
        if let Some(option) = word.strip_prefix("--") {
            let (name, value) = option
                .split_once('=')
                .map_or((option, None), |(k, v)| (k, Some(v)));
            match name {
                "non-interactive" | "stdin" | "askpass" | "help" | "version"
                | "remove-timestamp" => return false,
                "validate" | "list" | "shell" | "login" => standalone = true,
                "user" | "group" | "prompt" | "host" | "chdir" | "chroot" | "close-from"
                | "command-timeout" | "role" | "type" | "other-user" => {
                    if value.is_none() && args.next().is_none() {
                        return false;
                    }
                }
                "reset-timestamp" | "background" | "bell" | "edit" | "set-home"
                | "preserve-env" | "preserve-groups" => (),
                _ => return false,
            }
        } else {
            let mut options = word[1..].chars();
            while let Some(flag) = options.next() {
                match flag {
                    'n' | 'S' | 'A' | 'V' | 'K' => return false,
                    'v' | 'l' | 's' | 'i' => standalone = true,
                    'u' | 'g' | 'p' | 'h' | 'D' | 'R' | 'C' | 'T' | 'U' | 'r' | 't' => {
                        if options.as_str().is_empty() && args.next().is_none() {
                            return false;
                        }
                        break;
                    }
                    'k' | 'B' | 'b' | 'e' | 'E' | 'H' | 'P' => (),
                    _ => return false,
                }
            }
        }
    }
    standalone
}

fn tty_diagnostic(argv: &[String], output: &str) -> bool {
    let Some(name) = Path::new(&argv[0]).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if matches!(name, "printf" | "echo" | "cat") {
        return false;
    }
    let sudo = name == "sudo";
    if sudo && !interactive_sudo(argv) {
        return false;
    }
    output.lines().any(|line| {
        let msg = line.trim().to_ascii_lowercase();
        let prefix = format!("{name}:");
        let Some(text) = msg.strip_prefix(&prefix) else {
            return matches!(name, "docker" | "podman") && msg == "the input device is not a tty";
        };
        [
            "a terminal is required",
            "no tty present",
            "must have a tty",
            "must be run from a terminal",
            "requires a tty",
            "requires a terminal",
            "not a tty",
            "inappropriate ioctl for device",
            "cannot open /dev/tty",
            "can't open /dev/tty",
            "cannot open '/dev/tty'",
        ]
        .iter()
        .any(|s| text.contains(s))
            || (sudo && text.trim() == "a password is required")
    })
}

#[derive(Clone)]
pub(super) struct Review {
    command: String,
    argv: Vec<String>,
    directory: PathBuf,
    from_tool: bool,
    cancels_turn: bool,
}

impl Review {
    fn new(command: &str, argv: Vec<String>, cwd: Option<&Path>, project: &Path) -> Self {
        Self {
            command: command.to_owned(),
            argv,
            directory: cwd.unwrap_or(project).to_owned(),
            from_tool: cwd.is_some(),
            cancels_turn: false,
        }
    }
    pub(super) fn approval(command: &ox_desk_core::asks::CommandApproval) -> Option<Self> {
        let (cwd, argv) = ox_host_web::terminal_command::approved_sudo(command)?;
        let mut review = Self::new(&command.command, argv, Some(cwd), cwd);
        review.cancels_turn = command
            .codex_execution
            .as_ref()
            .is_some_and(|execution| execution.cancels_turn);
        Some(review)
    }
    pub(super) fn failed(entry: &Entry, project: &Path) -> Option<Self> {
        Self::failed_item(&entry.item, &entry.output, project)
    }
    fn failed_item(item: &Item, output: &str, project: &Path) -> Option<Self> {
        let Item::CommandExecution {
            command,
            status,
            exit_code,
            aggregated_output,
            cwd,
        } = item
        else {
            return None;
        };
        if *exit_code == Some(0)
            || !(matches!(status.as_str(), "failed" | "error")
                || (matches!(status.as_str(), "completed" | "success")
                    && exit_code.is_some_and(|c| c != 0)))
        {
            return None;
        }
        let argv = invocation(command)?;
        let diagnostic = aggregated_output
            .as_deref()
            .is_some_and(|s| tty_diagnostic(&argv, s))
            || tty_diagnostic(&argv, output);
        diagnostic.then(|| Self::new(command, argv, cwd.as_deref(), project))
    }
    pub(super) fn directory_label(&self) -> String {
        let source = if self.from_tool {
            "Tool directory"
        } else {
            "Session project (tool directory unavailable)"
        };
        format!("{source} · {}", self.directory.display())
    }
    fn valid_directory(&self) -> Result<(), String> {
        if self.directory.is_absolute() && self.directory.is_dir() {
            Ok(())
        } else {
            Err(format!(
                "The command working directory is unavailable: {}",
                self.directory.display()
            ))
        }
    }
    pub(super) fn local_available(&self) -> bool {
        !self.uses_sudo() || system_sudo(&self.argv[0], &self.directory).is_some()
    }

    fn uses_sudo(&self) -> bool {
        Path::new(&self.argv[0])
            .file_name()
            .is_some_and(|name| name == "sudo")
    }

    fn panel(
        &self,
        request_approval: Option<terminal::RequestApproval>,
        cx: &mut App,
    ) -> Result<Entity<terminal::Panel>, String> {
        self.valid_directory()?;
        let name = &self.argv[0];
        let program = if self.uses_sudo() {
            system_sudo(name, &self.directory)
                .ok_or("The command does not resolve to the system sudo executable.")?
        } else if name.contains('/') {
            self.directory.join(name)
        } else {
            crate::platform::find(name, &crate::platform::child_path())
                .ok_or_else(|| format!("Cannot find {name} on the desktop's executable path."))?
        };
        let command = TerminalCommand {
            program,
            args: self.argv[1..].iter().map(Into::into).collect(),
        };
        terminal::inline(
            self.directory.clone(),
            command,
            request_approval,
            self.cancels_turn,
            cx,
        )
    }
}

fn system_sudo(name: &str, directory: &Path) -> Option<PathBuf> {
    let program = if name.contains('/') {
        directory.join(name)
    } else {
        crate::platform::find(name, &crate::platform::child_path())?
    };
    ox_host_web::terminal_command::system_sudo_path(&program)
}

#[derive(Clone)]
pub(super) enum Source {
    Failed {
        thread: String,
        item: ItemKey,
    },
    Approval {
        id: RequestId,
        token: String,
        thread: String,
    },
}

enum InlinePanel {
    Local(Entity<terminal::Panel>),
    Paired(Entity<terminal::PairedPanel>),
}

pub(super) struct InlineTerminal {
    panel: InlinePanel,
    host: String,
    /// A shell the user opened, as opposed to one reviewed command.
    shell: bool,
    expanded: bool,
    show_composer: bool,
}

/// The key context of the inline terminal card, for asking where the keyboard is.
pub(super) const INLINE_TERMINAL: &str = "InlineTerminal";

impl InlineTerminal {
    /// Whether its process is over. Its output stays, but it takes no more input.
    fn finished(&self, cx: &App) -> bool {
        match &self.panel {
            InlinePanel::Local(panel) => panel.read(cx).is_finished(),
            InlinePanel::Paired(panel) => panel.read(cx).is_finished(),
        }
    }

    fn entity_id(&self) -> EntityId {
        match &self.panel {
            InlinePanel::Local(panel) => panel.entity_id(),
            InlinePanel::Paired(panel) => panel.entity_id(),
        }
    }

    fn screen_focused(&self, window: &Window, cx: &App) -> bool {
        match &self.panel {
            InlinePanel::Local(panel) => panel.read(cx).screen_focus().is_focused(window),
            InlinePanel::Paired(panel) => panel.read(cx).screen_focus().is_focused(window),
        }
    }

    /// A shell that can still take a suggested command.
    fn open_shell(&self, cx: &App) -> Option<Entity<terminal::PairedPanel>> {
        match &self.panel {
            InlinePanel::Paired(panel) if self.shell && !panel.read(cx).is_finished() => {
                Some(panel.clone())
            }
            _ => None,
        }
    }
}

pub(super) struct Pending {
    thread: String,
    receipt: String,
}
impl Pending {
    fn outcome(&self, batch: &[LinkEvent]) -> Option<bool> {
        batch.iter().find_map(|event| match event {
            LinkEvent::Host(f) => match f.as_ref() {
                Server::Ack { id } if id == &self.receipt => Some(true),
                Server::Error { id: Some(id), .. } if id == &self.receipt => Some(false),
                _ => None,
            },
            LinkEvent::Closed { .. } => Some(false),
            _ => None,
        })
    }
}
impl Workbench {
    pub(super) fn review_tool_command(
        &mut self,
        source: Source,
        review: Review,
        cx: &mut Context<Self>,
    ) {
        let (Some(store), None) = (self.store.as_ref(), self.link.remote()) else {
            return;
        };
        let owner = match &source {
            Source::Failed { thread, .. } | Source::Approval { thread, .. } => thread,
        };
        if self.inline_terminals.contains_key(owner)
            || self
                .pending_local_command
                .as_ref()
                .is_some_and(|pending| pending.thread == *owner)
        {
            return;
        }
        let result = if let Err(error) = review.valid_directory() {
            Err(error)
        } else {
            match source {
                Source::Failed { thread, item } => {
                    let valid = store
                        .transcript(&thread)
                        .filter(|t| t.active_turn().is_none())
                        .and_then(|t| t.entry(&item))
                        .and_then(|e| Review::failed(e, &store.profile().project))
                        .is_some_and(|current| {
                            current.command == review.command
                                && current.directory == review.directory
                        });
                    if valid {
                        self.stage_inline_terminal(thread, &review, None, cx)
                    } else {
                        Err("This tool changed or the agent is still running.".into())
                    }
                }
                Source::Approval { id, token, thread } => self
                    .check_local_approval(&thread, &id, &token)
                    .and_then(|()| self.select_approval_owner(&thread, cx))
                    .and_then(|()| {
                        let owner = thread.clone();
                        let workbench = cx.weak_entity();
                        let request = Box::new(move |cx: &mut App| {
                            workbench
                                .update(cx, |view, _| {
                                    view.decline_local_approval(&owner, &id, &token)
                                })
                                .map_err(|error| error.to_string())?
                        });
                        self.stage_inline_terminal(thread, &review, Some(request), cx)
                    }),
            }
        };
        if let Err(e) = result {
            self.launch_error = Some(e);
        }
        cx.notify();
    }

    fn select_approval_owner(
        &mut self,
        thread: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let is_selected = |store: &Store| store.selected() == Some(thread);
        if !self.store.as_ref().is_some_and(is_selected) {
            self.action(cx, Action::SelectThread(thread.to_owned()));
        }
        if self.store.as_ref().is_some_and(is_selected) {
            Ok(())
        } else {
            Err(self
                .launch_error
                .clone()
                .unwrap_or_else(|| "Could not open the approval's conversation.".into()))
        }
    }

    fn check_local_approval(
        &self,
        thread: &str,
        id: &RequestId,
        token: &str,
    ) -> Result<(), String> {
        if self.link.remote().is_some()
            || !self.store.as_ref().is_some_and(|store| {
                store.command_review_token(id) == Some(token)
                    && store
                        .asks()
                        .iter()
                        .any(|ask| &ask.id == id && ask.thread.as_deref() == Some(thread))
            })
        {
            return Err("This command approval has changed.".into());
        }
        Ok(())
    }

    fn decline_local_approval(
        &mut self,
        thread: &str,
        id: &RequestId,
        token: &str,
    ) -> Result<(), String> {
        if self.pending_local_command.is_some() {
            return Err("Another terminal handoff is pending.".into());
        }
        self.check_local_approval(thread, id, token)?;
        let receipt = self
            .store
            .as_ref()
            .expect("checked local approval")
            .decline_reviewed_command(id, token)
            .map_err(|error| error.to_string())?;
        self.pending_local_command = Some(Pending {
            thread: thread.to_owned(),
            receipt,
        });
        Ok(())
    }

    fn stage_inline_terminal(
        &mut self,
        thread: String,
        review: &Review,
        request_approval: Option<terminal::RequestApproval>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let panel = review.panel(request_approval, cx)?;
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        self.inline_terminals.insert(
            thread,
            InlineTerminal {
                panel: InlinePanel::Local(panel),
                host: "This computer".into(),
                shell: false,
                expanded: false,
                show_composer: false,
            },
        );
        cx.notify();
        Ok(())
    }

    pub(super) fn review_paired_approval(
        &mut self,
        thread: String,
        id: RequestId,
        token: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(store), Some(host)) = (self.store.as_ref(), self.link.remote().cloned()) else {
            return;
        };
        if !self.inline_terminal_available(&thread) {
            return;
        }
        let valid = store.command_review_token(&id) == Some(token.as_str())
            && store.asks().iter().any(|ask| {
                ask.id == id
                    && ask.thread.as_ref() == Some(&thread)
                    && ask.questions.is_empty()
                    && ask.command.as_ref().is_some_and(|command| {
                        ox_host_web::terminal_command::approved_sudo(command).is_some()
                    })
            });
        if !valid {
            self.launch_error = Some("This command approval has changed.".into());
            cx.notify();
            return;
        }
        let request = OpenTerminal::ReviewedApproval {
            scope: Scope {
                project: store.profile().project.clone(),
                route: store.profile().route.clone(),
            },
            thread: thread.clone(),
            ask: id,
            token,
        };
        if let Err(error) = self.select_approval_owner(&thread, cx) {
            self.launch_error = Some(error);
            cx.notify();
            return;
        }
        let name = host.name.clone();
        let panel = terminal::inline_paired(host, request, window, cx);
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        self.inline_terminals.insert(
            thread,
            InlineTerminal {
                panel: InlinePanel::Paired(panel),
                host: name,
                shell: false,
                expanded: false,
                show_composer: false,
            },
        );
        cx.notify();
    }

    /// Open a shell in the conversation, in the directory its agent works in.
    /// `insert` waits at the prompt for the user's Enter. A shell that is
    /// already open takes the text. A draft has no conversation to hold the
    /// shell, so it opens the project's terminal workspace.
    pub(in crate::views) fn open_shell_terminal(
        &mut self,
        directory: PathBuf,
        insert: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self
            .store
            .as_ref()
            .and_then(|store| store.selected())
            .map(str::to_owned)
        else {
            self.launch_error = self.link.open_shell(directory, cx).err();
            cx.notify();
            return;
        };
        if self
            .pending_local_command
            .as_ref()
            .is_some_and(|pending| pending.thread == thread)
        {
            return;
        }
        if let Some(current) = self.inline_terminals.get_mut(&thread) {
            if let Some(panel) = current.open_shell(cx) {
                current.show_composer = false;
                panel.update(cx, |panel, cx| match &insert {
                    Some(text) => panel.insert(text, window, cx),
                    None => {
                        if let Some(focus) = panel.inline_focus() {
                            focus.focus(window, cx);
                        }
                    }
                });
                cx.notify();
                return;
            }
            if !current.shell {
                self.launch_error =
                    Some("Close the command review before opening a terminal.".into());
                cx.notify();
                return;
            }
        }
        let host = self.link.remote().cloned();
        let name = host
            .as_ref()
            .map_or_else(|| "This computer".into(), |host| host.name.clone());
        let label = format!("{name} · {}", directory.display());
        let panel = terminal::inline_shell(host, directory, insert, window, cx);
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        self.inline_terminals.insert(
            thread,
            InlineTerminal {
                panel: InlinePanel::Paired(panel),
                host: label,
                shell: true,
                expanded: false,
                show_composer: false,
            },
        );
        cx.notify();
    }

    pub(super) fn finish_local_command(
        &mut self,
        outcome: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(accepted) = outcome
            && let Some(pending) = self.pending_local_command.take()
            && let Some(InlineTerminal {
                panel: InlinePanel::Local(panel),
                ..
            }) = self.inline_terminals.get(&pending.thread)
        {
            let focus = self.front
                && self.store.as_ref().and_then(|store| store.selected()) == Some(&pending.thread);
            panel.update(cx, |panel, cx| {
                panel.finish_approval(accepted, focus, window, cx)
            });
            cx.notify();
        }
    }

    pub(super) fn inline_terminal_available(&self, thread: &str) -> bool {
        !self.inline_terminals.contains_key(thread)
            && self
                .pending_local_command
                .as_ref()
                .is_none_or(|pending| pending.thread != thread)
    }

    fn current_inline_terminal(&self) -> Option<&InlineTerminal> {
        self.inline_terminals.get(self.store.as_ref()?.selected()?)
    }

    /// Whether a running program in the conversation's terminal is reading the keyboard.
    pub(super) fn inline_screen_focused(&self, window: &Window, cx: &App) -> bool {
        self.current_inline_terminal()
            .is_some_and(|terminal| !terminal.finished(cx) && terminal.screen_focused(window, cx))
    }

    /// The composer shortcut: from the terminal it brings the composer back, and otherwise
    /// it goes to whichever of the two takes input.
    pub(super) fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self
            .store
            .as_ref()
            .and_then(|store| store.selected())
            .map(str::to_owned);
        if self.inline_screen_focused(window, cx) {
            if let Some(terminal) = owner
                .as_ref()
                .and_then(|id| self.inline_terminals.get_mut(id))
            {
                terminal.show_composer = true;
            }
            self.focus_editor_for = Some(owner);
            cx.notify();
        } else if !self.focus_inline_terminal(window, cx)
            && let Some(editor) = self.editors.get(&owner)
        {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// The switch shortcut: from a running terminal to the composer, and from anywhere else
    /// back to that terminal.
    pub(super) fn switch_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.inline_screen_focused(window, cx)
            && self
                .current_inline_terminal()
                .is_some_and(|terminal| !terminal.finished(cx))
            && let Some(thread) = self.store.as_ref().and_then(|store| store.selected())
            && let Some(terminal) = self.inline_terminals.get_mut(thread)
        {
            terminal.show_composer = false;
            self.focus_editor_for = None;
            cx.notify();
        }
        self.focus_input(window, cx);
    }

    fn add_terminal_context(&mut self, thread: &str, cx: &mut Context<Self>) {
        let Some(panel) = self.inline_terminals.get_mut(thread) else {
            return;
        };
        let Some(store) = &mut self.store else { return };
        let text = match &panel.panel {
            InlinePanel::Local(view) => view.read(cx).composer_excerpt(),
            InlinePanel::Paired(view) => view.read(cx).composer_excerpt(),
        };
        if let Some(excerpt) = text {
            store.contexts_mut(Some(thread)).push(
                ox_desk_core::mentions::ComposerContext::TerminalExcerpt {
                    command: None,
                    excerpt,
                    exit_code: None,
                },
            );
            panel.show_composer = true;
            self.focus_editor_for = Some(Some(thread.to_owned()));
            self.schedule_draft_save(cx);
        } else {
            store.post_notice("Select output or show the last two shell prompts.");
        }
        cx.notify();
    }

    pub(super) fn focus_inline_terminal(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(terminal) = self
            .current_inline_terminal()
            .filter(|terminal| !terminal.finished(cx))
        else {
            return false;
        };
        let focus = match &terminal.panel {
            InlinePanel::Local(view) => view.read(cx).inline_focus(),
            InlinePanel::Paired(view) => view.read(cx).inline_focus(),
        };
        if terminal.show_composer && !focus.as_ref().is_some_and(|focus| focus.is_focused(window)) {
            return false;
        }
        if let Some(focus) = focus {
            focus.focus(window, cx);
        } else {
            window.blur(cx);
        }
        true
    }

    pub(super) fn sync_inline_terminal_focus(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let current = self.current_inline_terminal();
        // A program that ended hands the keyboard back to the composer it replaced.
        let handed_back = current.is_some_and(|terminal| {
            !terminal.show_composer
                && terminal.finished(cx)
                && self.visible_inline_terminal == Some(terminal.entity_id())
                && (terminal.screen_focused(window, cx) || window.focused(cx).is_none())
        });
        let panel = current
            .filter(|terminal| !terminal.show_composer && !terminal.finished(cx))
            .map(InlineTerminal::entity_id);
        if handed_back {
            self.focus_editor_for = Some(
                self.store
                    .as_ref()
                    .and_then(|store| store.selected())
                    .map(str::to_owned),
            );
        } else if panel.is_some() {
            self.focus_editor_for = None;
            if panel != self.visible_inline_terminal {
                self.focus_inline_terminal(window, cx);
            }
        }
        self.visible_inline_terminal = panel;
        panel.is_some()
    }

    pub(super) fn inline_terminal_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let thread = self.store.as_ref()?.selected()?.to_owned();
        let panel = self.inline_terminals.get(&thread)?;
        let p = Palette::get(cx);
        let (running, element) = match &panel.panel {
            InlinePanel::Local(view) => {
                (view.read(cx).is_running(), view.clone().into_any_element())
            }
            InlinePanel::Paired(view) => {
                (view.read(cx).is_running(), view.clone().into_any_element())
            }
        };
        let expanded = panel.expanded;
        // A finished terminal no longer replaces the composer, so there is nothing to toggle.
        let finished = panel.finished(cx);
        let show_composer = panel.show_composer && !finished;
        let bounds = self.inline_terminal_bounds.clone();
        let add_thread = thread.clone();
        let compose_thread = thread.clone();
        let expand_thread = thread.clone();
        let close = cx.listener(move |view, _, _, cx| {
            if let Some(InlineTerminal {
                panel: InlinePanel::Paired(panel),
                shell: true,
                ..
            }) = view.inline_terminals.remove(&thread)
            {
                // The host keeps a project shell until it is told to end it.
                panel.update(cx, |panel, _| panel.end());
            }
            view.focus_editor_for = Some(Some(thread.clone()));
            cx.notify();
        });
        let close = if running {
            danger_button(p, "inline-terminal-close", "Stop and close", true, close)
        } else {
            button(
                p,
                "inline-terminal-close",
                "Close terminal",
                false,
                true,
                close,
            )
        };
        let rest = if panel.shell { px(340.) } else { px(255.) };
        let height = if expanded {
            px(440.).max(rest + px(120.))
        } else {
            rest
        }
        .min(window.viewport_size().height * if expanded { 0.63 } else { 0.43 });
        Some(
            col()
                .id("inline-command-terminal")
                .key_context(INLINE_TERMINAL)
                .relative()
                .child(
                    canvas(move |area, _, _| bounds.set(Some(area)), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
                .mx_3()
                .mb_2()
                .flex_shrink_0()
                .border_1()
                .border_color(rgb(p.line))
                .overflow_hidden()
                .child(
                    row()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .child(
                            small(p, format!("Terminal · {}", panel.host))
                                .flex_1()
                                .truncate(),
                        )
                        .child(crate::kit::toolbar_button(
                            p,
                            "terminal-add",
                            "Add to composer",
                            true,
                            cx.listener(move |view, _, _, cx| {
                                view.add_terminal_context(&add_thread, cx);
                            }),
                        ))
                        .when(running || show_composer, |header| {
                            header.child(button(
                                p,
                                "inline-terminal-composer",
                                if show_composer {
                                    "Focus terminal"
                                } else {
                                    "Show composer"
                                },
                                false,
                                true,
                                cx.listener(move |view, _, _, cx| {
                                    if let Some(panel) =
                                        view.inline_terminals.get_mut(&compose_thread)
                                    {
                                        panel.show_composer = !panel.show_composer;
                                        if panel.show_composer {
                                            view.focus_editor_for =
                                                Some(Some(compose_thread.clone()));
                                        }
                                        cx.notify();
                                    }
                                }),
                            ))
                        })
                        .child(button(
                            p,
                            "inline-terminal-expand",
                            if expanded { "Restore size" } else { "Expand" },
                            false,
                            true,
                            cx.listener(move |view, _, _, cx| {
                                if let Some(panel) = view.inline_terminals.get_mut(&expand_thread) {
                                    panel.expanded = !panel.expanded;
                                    cx.notify();
                                }
                            }),
                        ))
                        .child(close),
                )
                .child(div().h(height).overflow_hidden().child(element)),
        )
    }

    pub(super) fn local_command_outcome(&self, batch: &[LinkEvent]) -> Option<bool> {
        self.pending_local_command.as_ref()?.outcome(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, LinkEvent, Path, Pending, Review, Server, system_sudo};
    use ox_desk_core::asks::CommandApproval;
    const NEED_TTY: &str = "sudo: a terminal is required to read the password; either use the -S option to read from standard input or configure an askpass helper";
    fn candidate(text: &str) -> Option<Review> {
        Review::approval(&CommandApproval {
            command: text.to_owned(),
            cwd: Some("/demo".into()),
            decline: 1,
            allow_once: None,
            codex_execution: None,
        })
    }
    fn failed(command: &str, status: &str, code: Option<i32>, output: &str) -> Option<Review> {
        Review::failed_item(
            &Item::CommandExecution {
                command: command.into(),
                status: status.into(),
                cwd: None,
                aggregated_output: Some(output.into()),
                exit_code: code,
            },
            "",
            Path::new("/demo"),
        )
    }
    #[test]
    fn identifies_the_sudo_executable_and_option_boundary() {
        for text in [
            "sudo id",
            "/usr/bin/sudo -u root -- id -n",
            "sudo -k echo -S",
        ] {
            assert!(candidate(text).is_some(), "{text}");
        }
        for text in [
            "sudo",
            "sudo -k",
            "sudo --version",
            "sudo --help",
            "/usr/bin/sudo -An id",
            "sudo -Eu root -n id",
            "sudo -u root --stdin id",
            "sudo -AS id",
            "sudo --askpass id",
            "sudo --non-interactive id",
            "printf 'sudo id'",
            "echo \"sudo id\"",
            "rustc --help",
            "sudo-wrapper sudo id",
            "/bin/bash -lc 'sudo id'",
            "/bin/sh -c 'echo sudo id'",
            "true && sudo id",
            "echo pw | sudo -S cat",
            "sudo id; echo again",
            "sudo cat $HOME/file",
            "sudo id\ntrue",
        ] {
            assert!(candidate(text).is_none(), "{text}");
        }
        assert_eq!(
            candidate("sudo -u root printf '%s' 'two words' ';echo other' ''")
                .unwrap()
                .argv,
            [
                "sudo",
                "-u",
                "root",
                "printf",
                "%s",
                "two words",
                ";echo other",
                ""
            ]
        );
    }
    #[test]
    fn requires_a_terminal_failure_and_excludes_live_or_successful_commands() {
        assert!(failed("sudo id", "failed", Some(1), NEED_TTY).is_some());
        assert!(
            failed(
                "sudo id",
                "completed",
                Some(1),
                "sudo: no tty present and no askpass program specified"
            )
            .is_some()
        );
        assert!(
            failed(
                "stty -a",
                "failed",
                None,
                "stty: 'standard input': Inappropriate ioctl for device"
            )
            .is_some()
        );
        for (command, status, code, output) in [
            ("sudo id", "completed", Some(0), NEED_TTY),
            ("sudo id", "running", None, "[sudo] password for alice:"),
            ("sudo id", "inProgress", Some(1), NEED_TTY),
            ("sudo id", "failed", Some(0), NEED_TTY),
            (
                "sudo -n id",
                "failed",
                Some(1),
                "sudo: a password is required",
            ),
            ("sudo id", "failed", Some(1), "sudo: id: command not found"),
            (
                "sudo id",
                "failed",
                Some(1),
                "the user is not in the sudoers file",
            ),
            ("printf 'sudo id'", "failed", Some(1), NEED_TTY),
            ("sudo id", "declined", None, NEED_TTY),
            ("sudo id", "completed", None, NEED_TTY),
        ] {
            assert!(
                failed(command, status, code, output).is_none(),
                "{command} {status} {code:?}"
            );
        }
    }
    #[test]
    fn requires_native_cwd_for_an_approval_and_refuses_stale_paths() {
        let root = tempfile::tempdir().unwrap();
        let explicit = root.path().join("native tool directory");
        std::fs::create_dir(&explicit).unwrap();
        let mut command = CommandApproval {
            command: "sudo id".into(),
            cwd: Some(explicit.clone()),
            decline: 1,
            allow_once: None,
            codex_execution: None,
        };
        let review = Review::approval(&command).unwrap();
        assert_eq!(review.directory, explicit);
        assert!(review.from_tool && review.valid_directory().is_ok());
        std::fs::remove_dir(&explicit).unwrap();
        assert!(review.valid_directory().is_err());
        command.cwd = None;
        assert!(Review::approval(&command).is_none());
        command.cwd = Some("relative".into());
        assert!(Review::approval(&command).is_none());
    }
    #[test]
    fn a_sudo_lookalike_in_a_project_never_handles_a_local_approval() {
        let directory = tempfile::tempdir().unwrap();
        let fake = directory.path().join("sudo");
        std::fs::write(&fake, b"#!/bin/sh\n").unwrap();
        assert!(system_sudo("./sudo", directory.path()).is_none());
        assert!(system_sudo(fake.to_str().unwrap(), directory.path()).is_none());
    }

    #[test]
    fn only_the_local_refusal_receipt_unlocks_the_terminal_review() {
        let pending = Pending {
            thread: "fixture-thread".into(),
            receipt: "local-decline".into(),
        };
        let response = |s| LinkEvent::Host(Box::new(s));
        assert_eq!(
            pending.outcome(&[response(Server::Ack {
                id: "other-device".into()
            })]),
            None
        );
        assert_eq!(
            pending.outcome(&[response(Server::Error {
                id: Some("local-decline".into()),
                message: "already answered".into()
            })]),
            Some(false)
        );
        assert_eq!(
            pending.outcome(&[LinkEvent::Closed {
                reason: "lost".into(),
                stderr_tail: vec![]
            }]),
            Some(false)
        );
        assert_eq!(
            pending.outcome(&[response(Server::Ack {
                id: "local-decline".into()
            })]),
            Some(true)
        );
    }
}
