use super::*;
use ox_desk_core::keys::Command;

impl Host {
    /// Run a command from the menu bar or from a page over the workbench.
    pub(crate) fn run_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == Command::Palette {
            self.toggle_palette(window, cx);
        } else {
            self.shortcut(command, window, cx);
        }
    }

    /// Open a page of Settings from the menu bar.
    pub(crate) fn open_settings_at(
        &mut self,
        page: Option<crate::preferences::Page>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match page {
            Some(page) => self.show_settings_page(page, window, cx),
            None if self.preferences.is_none() => self.show_settings(window, cx),
            None => {}
        }
    }

    pub(crate) fn new_project(&mut self, cx: &mut Context<Self>) {
        self.open_project_editor(None, Vec::new(), cx);
    }

    fn step_fleet_row(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.link.remote().map(|host| host.id.clone());
        let pane = self.panes[self.active].read(cx);
        let selected = pane.store.as_ref().and_then(|store| store.selected());
        let next = self.fleet_tree.step(
            |target| {
                target.host == host
                    && target.thread.as_deref() == selected
                    && target.scope.as_ref().is_some_and(|scope| {
                        scope.project == pane.project && scope.route == pane.route
                    })
            },
            forward,
        );
        let (Some((index, target)), Some(workspace)) = (next, self.workspace.clone()) else {
            return;
        };
        let overview = self.fleet_tree.overview;
        if let Some(ws) = workspace.upgrade().filter(|_| overview) {
            ws.read(cx)
                .overview_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
        } else {
            self.list_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
        // Opening it can switch hosts, which updates this view.
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |ws, cx| {
                if overview {
                    ws.open_overview_row(&target, window, cx);
                } else {
                    ws.open_destination(&target, window, cx);
                }
            });
        });
    }

    pub(super) fn shortcut(
        &mut self,
        key: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if matches!(
            key,
            Command::Composer
                | Command::TerminalOrComposer
                | Command::New
                | Command::Changes
                | Command::Find
        ) {
            self.close_drawer(window, cx);
        }
        match key {
            Command::Palette => unreachable!("handled in the key interceptor"),
            Command::Settings => self.show_settings(window, cx),
            Command::New if self.preferences.is_none() => {
                if self.navigator.project.is_some() {
                    self.start_navigator_thread(window, cx);
                } else {
                    self.request_active_draft(window, cx);
                }
            }
            Command::Sidebar => self.toggle_sidebar(window, cx),
            Command::Shortcuts => self.toggle_shortcut_list(window, cx),
            // In Settings, Find looks for a setting.
            Command::Find if self.preferences.is_some() => {
                if let Some(view) = &self.preferences {
                    view.update(cx, |view, cx| view.focus_search(window, cx));
                }
            }
            _ if self.preferences.is_some() => return false,
            // All hosts lists other hosts' sessions too: the workspace opens them.
            Command::Previous | Command::Next if !self.fleet_tree.native => {
                self.step_fleet_row(key == Command::Next, window, cx)
            }
            Command::Previous | Command::Next => {
                self.index_catalog(cx);
                let active = self.panes[self.active].read(cx);
                let selected = active.store.as_ref().and_then(|s| s.selected());
                let current = self.catalog.iter().position(|e| {
                    self.located_entry(e, cx)
                        .is_some_and(|(r, project, scope)| {
                            project == active.project
                                && scope.matches(&active.route)
                                && Some(r.id.as_str()) == selected
                        })
                });
                let mut rows = self
                    .catalog
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| Some((i, self.located_entry(e, cx)?)));
                let choice = if key == Command::Next {
                    rows.find(|(i, _)| current.is_none_or(|pos| *i > pos))
                } else {
                    rows.rev().find(|(i, _)| current.is_none_or(|pos| *i < pos))
                };
                if let Some((i, (row, project, scope))) = choice {
                    self.activate_row(project.to_owned(), scope, row.clone(), window, cx);
                    self.list_scroll
                        .scroll_to_item(self.fleet_tree.rows.len() + i, ScrollStrategy::Nearest);
                }
            }
            _ => self.panes[self.active].update(cx, |pane, cx| {
                let Some(store) = &pane.store else {
                    return;
                };
                let owner = store.selected().map(str::to_owned);
                match key {
                    Command::Find => pane.find_in_transcript(window, cx),
                    Command::Composer => pane.focus_input(window, cx),
                    Command::TerminalOrComposer => pane.switch_input(window, cx),
                    Command::Changes => pane.toggle_review(window, cx),
                    Command::Stop => {
                        if let Some(id) = owner
                            && store
                                .transcript(&id)
                                .and_then(|t| t.active_turn())
                                .is_some()
                        {
                            pane.action(cx, DeskAction::Stop(id));
                        }
                    }
                    Command::Answer(choice) => {
                        if let Some(ask) = store.asks().get(pane.visible_ask_index(store))
                            && choice < ask.decisions().len()
                            && !store.answering_ask(&ask.id)
                        {
                            pane.action(cx, DeskAction::AnswerAsk(ask.id.clone(), choice));
                        }
                    }
                    Command::SubmitAnswers => {
                        if let Some(ask) = store.asks().get(pane.visible_ask_index(store))
                            && !store.answering_ask(&ask.id)
                        {
                            if ask.secret_prompt().is_some() {
                                pane.submit_secret_request(ask.id.clone(), window, cx);
                            } else {
                                pane.submit_question_answers(ask.id.clone(), cx);
                            }
                        }
                    }
                    _ => {}
                }
            }),
        }
        true
    }
}
