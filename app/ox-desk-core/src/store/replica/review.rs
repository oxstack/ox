//! Per-owner presentation. Late replies never re-open a dismissed question.
use super::*;
use crate::{host_protocol::GitDiffScope, review_guide::*, side_chat::*};

#[derive(Default)]
pub struct ReviewTools {
    pub boards: crate::fleet::BoardState,
    pending_board: Option<String>,
    board_mutations: std::collections::BTreeSet<String>,
    pub guide: Option<ReviewGuide>,
    pub chat: Option<SideChatSession>,
    pub step: usize,
    pub anchor: Option<SideChatAnchor>,
    pub route: Option<Route>,
    pub model: Option<String>,
    pub picking: bool,
    pub tour: bool,
    pub added: bool,
    pending_guide: Option<String>,
    pending_chat: Option<String>,
}
impl ReviewTools {
    pub(super) fn disconnected(&mut self) {
        if !self.board_mutations.is_empty() {
            self.board_mutations.clear();
            self.boards.error = Some("Connection lost. Check the host before retrying.".into());
        }
        for id in [
            self.pending_board.clone(),
            self.pending_chat.clone(),
            self.pending_guide.clone(),
        ]
        .into_iter()
        .flatten()
        {
            self.fail(
                &id,
                "Connection lost. The outcome is unknown. Check the host before retrying.",
            );
        }
    }
    pub fn label(&self) -> String {
        self.route.as_ref().map_or_else(
            || "Thread model".into(),
            |r| {
                format!(
                    "{} {}",
                    r.label(),
                    self.model.as_deref().unwrap_or_default()
                )
                .trim()
                .to_owned()
            },
        )
    }
    pub(super) fn receive(&mut self, id: &str, result: ReviewResult) {
        match result {
            ReviewResult::Fleet(runs, hosts)
                if self.board_mutations.remove(id) || self.pending_board.as_deref() == Some(id) =>
            {
                self.boards.runs = runs;
                self.boards.hosts = hosts;
                if self.pending_board.as_deref() == Some(id) {
                    self.pending_board = None;
                }
            }
            ReviewResult::Evidence(b) if self.pending_board.as_deref() == Some(id) => {
                self.boards.evidence = Some(*b);
                self.pending_board = None;
            }
            ReviewResult::Guide(g) if self.pending_guide.as_deref() == Some(id) => {
                self.guide = Some(g);
                self.pending_guide = None;
            }
            ReviewResult::Chat(s) if self.pending_chat.as_deref() == Some(id) => {
                self.chat = Some(s);
                self.pending_chat = None;
            }
            _ => {}
        }
    }
    pub(super) fn fail(&mut self, id: &str, error: &str) {
        if self.board_mutations.remove(id) {
            self.boards.error = Some(error.into());
        }
        if self.pending_board.as_deref() == Some(id) {
            self.boards.error = Some(error.into());
            self.pending_board = None;
        }
        if self.pending_guide.as_deref() == Some(id)
            && let Some(g) = &mut self.guide
        {
            g.status = ReviewGuideStatus::Failed;
            g.error = Some(error.into());
            self.pending_guide = None
        }
        if self.pending_chat.as_deref() == Some(id)
            && let Some(s) = &mut self.chat
        {
            s.status = SideChatStatus::Failed;
            s.error = Some(error.into());
            self.pending_chat = None
        }
    }
}
impl Store {
    pub fn review_tools(&self, owner: &str) -> Option<&ReviewTools> {
        self.remote()?.reviews.get(owner)
    }
    pub fn review_tools_mut(&mut self, owner: &str) -> &mut ReviewTools {
        self.remote_mut().reviews.entry(owner.into()).or_default()
    }
    pub fn set_review_routes(&mut self, routes: Vec<Route>) {
        self.remote_mut().review_routes = routes;
    }
    pub fn review_routes(&self) -> &[Route] {
        self.remote().map_or(&[], |r| r.review_routes.as_slice())
    }
    pub fn review_choices(&self, owner: &str, routes: Vec<Route>) -> Vec<(Route, Option<String>)> {
        let mut choices = Vec::new();
        let mut models = self
            .command_caps(Some(owner))
            .models
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        models.sort();
        for route in routes {
            if !crate::side_chat::valid_route(&route, true) {
                continue;
            }
            choices.push((route.clone(), None));
            if route == self.profile.route && !route.is_api() {
                choices.extend(models.iter().map(|m| (route.clone(), Some(m.clone()))))
            }
        }
        choices
    }
    pub fn back_to_fleet(&mut self, owner: &str) {
        let b = &mut self.review_tools_mut(owner).boards;
        b.panel = Some(crate::fleet::Panel::Fleet);
        b.candidate = None;
        self.refresh_board(owner);
    }
    pub fn candidate_evidence(&mut self, owner: &str, run: String, node: String) {
        let b = &mut self.review_tools_mut(owner).boards;
        b.candidate = Some((run, node));
        b.panel = Some(crate::fleet::Panel::Evidence);
        b.evidence = None;
        self.refresh_board(owner);
    }
    pub fn refresh_board(&mut self, owner: &str) {
        let t = self.review_tools_mut(owner);
        match t.boards.panel {
            Some(crate::fleet::Panel::Fleet) => {
                self.fleet_command(owner, crate::fleet::FleetAction::List);
            }
            Some(crate::fleet::Panel::Evidence) => {
                if let Some((run, node)) = t.boards.candidate.clone() {
                    self.fleet_command(owner, crate::fleet::FleetAction::Evidence { run, node });
                } else {
                    self.review_command(owner, Action::Evidence(owner.into()));
                }
            }
            None => {}
        }
    }
    pub fn fleet_command(&mut self, owner: &str, op: crate::fleet::FleetAction) {
        self.review_command(owner, Action::Fleet(owner.into(), Box::new(op)));
    }
    pub fn review_command(&mut self, owner: &str, action: Action) -> bool {
        if !action
            .review_capability()
            .is_some_and(|cap| self.has_capability(owner, cap))
        {
            return false;
        }
        let id = match self.forward_id(action.clone()) {
            Ok(id) => id,
            Err(e) => {
                self.post_notice(e.to_string());
                return false;
            }
        };
        let default_route = self.thread_route(Some(owner));
        let t = self.review_tools_mut(owner);
        match action {
            Action::Fleet(..) | Action::Evidence(_) => {
                if matches!(&action,Action::Fleet(_,op) if matches!(**op,crate::fleet::FleetAction::Start{..}))
                {
                    t.boards.picking = false;
                    t.boards.selected = None;
                    t.boards.paths.clear();
                    t.boards.run_id = None;
                }
                if matches!(&action,Action::Fleet(_,op) if !matches!(**op,crate::fleet::FleetAction::List|crate::fleet::FleetAction::Evidence{..}))
                {
                    t.board_mutations.insert(id);
                    t.boards.error = None;
                } else {
                    t.pending_board = Some(id);
                }
            }
            Action::GenerateReviewGuide(_, request) => {
                t.step = 0;
                t.tour = true;
                t.pending_guide = Some(id.clone());
                t.guide = Some(ReviewGuide {
                    id,
                    request: *request,
                    status: ReviewGuideStatus::Generating,
                    steps: vec![],
                    error: None,
                    stale: false,
                    snapshot_fingerprint: String::new(),
                });
            }
            Action::AskSideChat(_, r) => {
                t.added = false;
                t.pending_chat = Some(id.clone());
                let chat = t.chat.get_or_insert_with(|| SideChatSession {
                    id,
                    anchor: r.anchor.clone(),
                    status: SideChatStatus::Generating,
                    messages: vec![],
                    error: None,
                });
                chat.status = SideChatStatus::Generating;
                chat.error = None;
                chat.messages.push(SideChatMessage {
                    assistant: false,
                    route: r.route.unwrap_or(default_route),
                    model: r.model,
                    text: r.question,
                });
            }
            Action::CancelSideChat(_) => {
                t.pending_chat = None;
                if let Some(chat) = &mut t.chat {
                    chat.status = SideChatStatus::Cancelled;
                }
            }
            Action::CancelReviewGuide(_) => {
                t.pending_guide = None;
                if let Some(guide) = &mut t.guide {
                    guide.status = ReviewGuideStatus::Cancelled;
                }
            }
            Action::ClearSideChat(_) | Action::CloseSideChat(_) => {
                t.pending_chat = None;
                t.chat = None;
                t.added = false;
                t.picking = false;
                if matches!(action, Action::CloseSideChat(_)) {
                    t.anchor = None
                }
            }
            _ => {}
        }
        self.changed.mark(Changed::GIT_DIFF);
        true
    }
    pub fn guide_me(&mut self, owner: &str, scope: GitDiffScope, recorded_turn: bool) {
        let t = self.review_tools_mut(owner);
        let request = ReviewGuideRequest {
            scope: scope.clone(),
            recorded_turn,
            route: t.route.clone(),
            model: t.model.clone(),
        };
        if !recorded_turn {
            let _ = self.request_git_diff(Some(owner.into()), scope);
        }
        self.review_command(
            owner,
            Action::GenerateReviewGuide(owner.into(), Box::new(request)),
        );
    }
    pub fn open_side_chat(&mut self, owner: &str, mut anchor: SideChatAnchor) {
        anchor.bound_excerpt();
        if self
            .review_tools(owner)
            .and_then(|t| t.anchor.as_ref())
            .is_some_and(|a| a != &anchor)
        {
            self.review_command(owner, Action::ClearSideChat(owner.into()));
        }
        self.review_tools_mut(owner).anchor = Some(anchor);
    }
    pub fn ask_side_chat(&mut self, owner: &str, question: String) -> bool {
        let t = self.review_tools_mut(owner);
        let Some(anchor) = t.anchor.clone() else {
            return false;
        };
        if question.trim().is_empty() {
            return false;
        }
        let request = SideChatRequest {
            session_id: t.chat.as_ref().map(|chat| chat.id.clone()),
            anchor,
            question,
            route: t.route.clone(),
            model: t.model.clone(),
        };
        self.review_command(owner, Action::AskSideChat(owner.into(), Box::new(request)))
    }
    /// Periodically re-read the active diff without hiding the previous page.
    pub fn recheck_guide(&mut self, owner: &str) {
        let Some(guide) = self
            .review_tools(owner)
            .and_then(|t| t.guide.as_ref())
            .filter(|g| g.status == ReviewGuideStatus::Ready && !g.stale)
        else {
            return;
        };
        if guide.request.recorded_turn {
            self.check_guide(owner);
            return;
        }
        let request = guide.request.scope.clone();
        if self.git_diff_state().is_some_and(|s| {
            s.request_id.is_none() && s.thread.as_deref() == Some(owner) && s.request == request
        }) && let Ok(id) = self.forward_id(Action::ReadGitDiff(Some(owner.into()), request))
            && let Some(state) = &mut self.remote_mut().git_diff
        {
            state.request_id = Some(id)
        }
    }
    pub(super) fn check_guide(&mut self, thread: &str) {
        let Some(g) = self
            .review_tools(thread)
            .and_then(|t| t.guide.as_ref())
            .filter(|g| g.status == ReviewGuideStatus::Ready)
        else {
            return;
        };
        let fingerprint = if g.request.recorded_turn {
            let GitDiffScope::Checkpoint { turn } = &g.request.scope else {
                return;
            };
            self.transcript(thread)
                .and_then(|t| t.reviews.get(turn))
                .map(|r| {
                    snapshot_fingerprint(&g.request.scope, &recorded_view(r, &self.profile.project))
                })
        } else {
            self.git_diff_state()
                .filter(|s| {
                    s.thread.as_deref() == Some(thread)
                        && s.request == g.request.scope
                        && !s.loading
                })
                .and_then(|s| s.view.as_ref())
                .map(|v| snapshot_fingerprint(&g.request.scope, v))
        };
        if let Some(fingerprint) = fingerprint
            && fingerprint != g.snapshot_fingerprint
        {
            self.review_tools_mut(thread).guide.as_mut().unwrap().stale = true
        }
    }
}

#[test]
fn fleet_conflict_survives_a_later_board_refresh() {
    let mut t = ReviewTools {
        pending_board: Some("refresh".into()),
        ..Default::default()
    };
    t.board_mutations.insert("apply".into());
    t.fail("apply", "Conflict");
    t.receive("refresh", ReviewResult::Fleet(vec![], vec![]));
    assert_eq!(t.boards.error.as_deref(), Some("Conflict"));
    assert!(t.board_mutations.is_empty() && t.pending_board.is_none());
}
