//! Every workbench action declares who owns its effect. The schema contract checks
//! the same Method values that the pipe writer uses.
use crate::{
    runtime::{Access, RequestId},
    store::Store,
};
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    OpenCatalogRow,
    SelectThread,
    RenameThread,
    ArchiveThread,
    ForkThread,
    LoadOlder,
    SearchThreads,
    MoreThreads,
    ExecuteCommand,
    PaletteCommand,
    Submit,
    Stop,
    ModelOptions,
    ReadAccountLimits,
    SetAccess,
    ResumeHere,
}

#[derive(Clone, Copy, Debug)]
pub enum Target {
    Local,
    /// The session host performs it across scopes.
    Host,
    Runtime(Operation),
    ServerReply,
    NativeCli,
    Terminal,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MoveSession {
    pub thread: String,
    pub destination: String,
    pub operation: String,
    pub after_turn: bool,
}

macro_rules! actions {
    ($($name:ident $(($($arg:ty),+))? => $target:expr),+ $(,)?) => {
        #[derive(Clone,Debug,serde::Serialize,serde::Deserialize)]
        #[cfg_attr(feature="schema",derive(schemars::JsonSchema))]
        #[serde(rename_all="snake_case")]
        pub enum Action { $($name $(($($arg),+))?),+ }
        pub const ACTION_TARGETS:&[(&str, Target)]=&[$((stringify!($name),$target)),+];
    }
}
// `YoloGrant` stores or revokes a session's grant for its workers and handoffs.
// `LinkedShellGrant` lets a session, and the workers it starts, use shells on
// linked hosts without asking, or turns that off.
// `InjectHandoff` is host-internal: it opens a session with carried handoff
// context. Clients cannot send it; the host builds it from a validated handoff.
actions! {
    OpenCatalogRow(Box<crate::store::ThreadRow>)=>Target::Runtime(Operation::OpenCatalogRow),
    ConfirmAliasAndResume(Box<crate::store::ThreadRow>)=>Target::Runtime(Operation::OpenCatalogRow),
    SelectThread(String)=>Target::Runtime(Operation::SelectThread),
    NewDraft=>Target::Local,
    GenerateTitle(String)=>Target::NativeCli,
    RenameThread(String,String)=>Target::Runtime(Operation::RenameThread),
    ArchiveThread(String)=>Target::Runtime(Operation::ArchiveThread),
    ForkThread(String)=>Target::Runtime(Operation::ForkThread),
    DraftEdit(Option<String>,String)=>Target::Local,
    Mention(Option<String>,Option<String>)=>Target::Runtime(Operation::SearchThreads),
    PaletteSearch(String)=>Target::Runtime(Operation::SearchThreads),
    PaletteMore=>Target::Runtime(Operation::MoreThreads),
    LoadOlder(String)=>Target::Runtime(Operation::LoadOlder),
    // A replica asks the session host for a thread's last items, or with an item
    // (turn, id) for the page before it. The host answers that connection alone.
    ReadItems(String,Option<(String,String)>)=>Target::Host,
    Checkpoint(String,String,crate::host_protocol::CheckpointOperation)=>Target::Host,
    ReadGitDiff(Option<String>,crate::host_protocol::GitDiffScope)=>Target::Host,
Fleet(String,Box<crate::fleet::FleetAction>)=>Target::Host,
Evidence(String)=>Target::Host,
GenerateReviewGuide(String,Box<crate::review_guide::ReviewGuideRequest>)=>Target::Host,
CancelReviewGuide(String)=>Target::Host,
AskSideChat(String,Box<crate::side_chat::SideChatRequest>)=>Target::Host,
CancelSideChat(String)=>Target::Host,
ClearSideChat(String)=>Target::Host,
CloseSideChat(String)=>Target::Host,
    WatchPr(String,crate::pr_watch::PrWatchSpec)=>Target::Host,
    StopWatchingPr(String,Option<u64>)=>Target::Host,
    InvestigatePr(String)=>Target::Host,
    ArmQuotaResume(String,Option<i64>)=>Target::Host,
    CancelQuotaResume(String)=>Target::Host,
    CompactThread(String)=>Target::Host,
    BuildExecutionPlan(crate::planner::ExecutionPlanRequest)=>Target::Host,
    PreflightPortableTask(Box<crate::portable_task::PortablePreflightRequest>)=>Target::Host,
    ManageMemoryLifecycle(Option<String>,crate::portable_task::MemoryLifecycleAction)=>Target::Host,
    SearchThreads(String)=>Target::Runtime(Operation::SearchThreads),
    MoreThreads=>Target::Runtime(Operation::MoreThreads),
    ExecuteCommand(Option<String>)=>Target::Runtime(Operation::ExecuteCommand),
    NativeCommand(Option<String>,String)=>Target::Runtime(Operation::PaletteCommand),
    PaletteCommand(Option<String>,String)=>Target::Runtime(Operation::PaletteCommand),
    StartWorker(crate::origin::WorkerStart)=>Target::Host,
    StartHandoff(crate::handoff::HandoffStart)=>Target::Host,
    MoveSession(MoveSession)=>Target::Host,
    CancelMove(String)=>Target::Host,
    CheckMove(String)=>Target::Host,
    RetryMove(String)=>Target::Host,
    YoloGrant(String,bool)=>Target::Host,
    LinkedShellGrant(String,bool)=>Target::Host,
    InjectHandoff(String,Vec<serde_json::Value>)=>Target::Runtime(Operation::Submit),
    DismissNotice=>Target::Local,
    DismissError(String)=>Target::Local,
    TerminalText(Option<String>,String)=>Target::Terminal,
    SendImages(Option<String>,String,Vec<crate::mentions::ImageInput>)=>Target::Runtime(Operation::Submit),
    QueuePrompt(String,crate::mentions::QueuedPrompt)=>Target::Host,
    EditQueuedPrompt(String,String,String)=>Target::Host,
    ReorderQueuedPrompt(String,String,usize)=>Target::Host,
    PromoteQueuedPrompt(String,String)=>Target::Host,
    RemoveQueuedPrompt(String,String)=>Target::Host,
    SendText(Option<String>,String)=>Target::Runtime(Operation::Submit),
    Submit(Option<String>)=>Target::Runtime(Operation::Submit),
    Stop(String)=>Target::Runtime(Operation::Stop),
    EndSession(String)=>Target::Host,
    ForceEndSession(String)=>Target::Host,
    AnswerAsk(RequestId,usize)=>Target::ServerReply,
    AnswerQuestions(RequestId,Vec<String>)=>Target::ServerReply,
    AnswerOpenCodeQuestions(RequestId,Vec<Vec<String>>)=>Target::ServerReply,
    SetNextAccess(Access)=>Target::Local,
    ModelOptions(Option<String>,crate::store::routes_thread::Choice)=>Target::Runtime(Operation::ModelOptions),
    ReadAccountLimits=>Target::Runtime(Operation::ReadAccountLimits),
    SetAccess(String,Access)=>Target::Runtime(Operation::SetAccess),
    Terminal(Option<String>)=>Target::Terminal,
    ResumeHere(String)=>Target::Runtime(Operation::ResumeHere),
}
pub enum Effect {
    Applied,

    FocusSearch,
}
impl Store {
    pub fn dispatch(&mut self, action: Action) -> io::Result<Effect> {
        if self.remote().is_some() {
            return self.dispatch_remote(action);
        }
        if self.is_opencode()
            && !matches!(
                action,
                Action::SetAccess(..)
                    | Action::Checkpoint(..)
                    | Action::ExecuteCommand(_)
                    | Action::NativeCommand(..)
                    | Action::PaletteCommand(..)
            )
        {
            return self.opencode_dispatch(action).map(|()| Effect::Applied);
        }
        match action {
            Action::ConfirmAliasAndResume(row) => self.select_catalog_origin(*row, true)?,
            Action::OpenCatalogRow(row) => self.select_from_catalog(*row)?,
            Action::SelectThread(id) => self.select(&id)?,
            Action::GenerateTitle(id) => self.generate_thread_title(&id)?,
            Action::NewDraft => self.new_session(),
            Action::RenameThread(id, name) => {
                self.manage_thread(&id, super::store::ThreadOperation::Rename(name))?
            }
            Action::ArchiveThread(id) => {
                self.manage_thread(&id, super::store::ThreadOperation::Archive)?
            }
            Action::ForkThread(id) => {
                self.manage_thread(&id, super::store::ThreadOperation::Fork)?
            }

            Action::DraftEdit(id, text) => self.edit(id.as_deref(), text),
            Action::Mention(id, query) => self.find_mention(id.as_deref(), query.as_deref())?,
            Action::PaletteSearch(query) => self.palette_search(&query)?,
            Action::PaletteMore => self.palette_more()?,
            Action::LoadOlder(id) => self.load_older(&id)?,
            Action::SearchThreads(query) => self.search(query)?,
            Action::MoreThreads => {
                // A replica may request another page before it sees the last reply.
                if self.has_more() {
                    self.list_more()?;
                }
            }
            Action::ExecuteCommand(id) => return self.run_command(id.as_deref(), None),
            Action::NativeCommand(id, text) => {
                // This action can never fall through to a terminal on the host. Check the
                // current route schema immediately before applying the native command.
                match self.parse_command(id.as_deref(), &text) {
                    Some(crate::slash::Action::DiscoverClaudeCommand) => {
                        self.defer_claude_command(id.as_deref(), &text, false)?;
                    }
                    Some(
                        crate::slash::Action::Native(_) | crate::slash::Action::SessionCommand,
                    ) => return self.run_command(id.as_deref(), Some(&text)),
                    Some(crate::slash::Action::Hint(message)) => {
                        return Err(io::Error::other(message));
                    }
                    _ => {
                        let name = text.split_whitespace().next().unwrap_or("This command");
                        return Err(io::Error::other(format!(
                            "{name} is not available on this model route. Type /status to see what this session supports."
                        )));
                    }
                }
            }
            Action::PaletteCommand(id, text) => {
                return self.run_command(id.as_deref(), Some(&text));
            }
            Action::QueuePrompt(..)
            | Action::EditQueuedPrompt(..)
            | Action::ReorderQueuedPrompt(..)
            | Action::PromoteQueuedPrompt(..)
            | Action::RemoveQueuedPrompt(..)
            | Action::StartWorker(_)
            | Action::StartHandoff(_)
            | Action::YoloGrant(..)
            | Action::LinkedShellGrant(..) => {
                return Err(io::Error::other(
                    "Workers and handoffs start through the OX session host.",
                ));
            }
            Action::ReadItems(..) => {
                return Err(io::Error::other(
                    "Only the OX session host sends a thread's items.",
                ));
            }
            Action::Checkpoint(..) => {
                return Err(io::Error::other(
                    "Turn checkpoints require the OX session host.",
                ));
            }
            Action::Fleet(..)
            | Action::Evidence(_)
            | Action::GenerateReviewGuide(..)
            | Action::CancelReviewGuide(_)
            | Action::AskSideChat(..)
            | Action::CancelSideChat(_)
            | Action::ClearSideChat(_)
            | Action::CloseSideChat(_) => {
                return Err(io::Error::other("Review tools require a session host."));
            }
            Action::ReadGitDiff(..) => {
                return Err(io::Error::other(
                    "Git diff scopes require the OX session host.",
                ));
            }
            Action::WatchPr(..) | Action::StopWatchingPr(..) | Action::InvestigatePr(_) => {
                return Err(io::Error::other(
                    "Pull request watching requires the OX session host.",
                ));
            }
            Action::ArmQuotaResume(..)
            | Action::CancelQuotaResume(_)
            | Action::CompactThread(_) => {
                return Err(io::Error::other(
                    "Quota auto-resume and idle compaction require the OX session host.",
                ));
            }
            Action::BuildExecutionPlan(_)
            | Action::PreflightPortableTask(_)
            | Action::ManageMemoryLifecycle(..) => {
                return Err(io::Error::other(
                    "Execution planner and portable tasks require the OX session host.",
                ));
            }
            Action::MoveSession(_)
            | Action::CancelMove(_)
            | Action::CheckMove(_)
            | Action::RetryMove(_) => {
                return Err(io::Error::other(
                    "Session moves require the OX session host.",
                ));
            }
            Action::InjectHandoff(text, items) => self.start_handoff(text, items)?,
            Action::DismissNotice => self.dismiss_notice(),
            Action::DismissError(id) => self.dismiss_error(&id),
            Action::TerminalText(id, text) => self.handoff_text(id, text)?,
            Action::SendImages(owner, text, images) => {
                self.send_client_message(owner, text, images)?
            }
            Action::SendText(owner, text) => self.send_client_message(owner, text, vec![])?,
            Action::Submit(id) => self.submit(id.as_deref())?,
            Action::Stop(id) => self.stop(&id)?,
            Action::EndSession(id) | Action::ForceEndSession(id) => self.end_session(&id)?,
            Action::AnswerAsk(id, choice) => self.answer(&id, choice)?,
            Action::AnswerQuestions(id, answers) => self.answer_questions(&id, &answers)?,
            Action::AnswerOpenCodeQuestions(..) => {
                return Err(io::Error::other(
                    "OpenCode questions require the OX session host.",
                ));
            }
            Action::SetNextAccess(preset) => self.set_next_access(preset),
            Action::ModelOptions(id, choice) => self.choose(id.as_deref(), choice)?,
            Action::ReadAccountLimits => self.read_limits()?,
            Action::SetAccess(id, preset) => self.set_access(&id, preset)?,
            Action::Terminal(id) => {
                if id.as_deref() != self.selected() {
                    return Err(io::Error::other("The selected thread changed"));
                }
                self.handoff(id)?;
            }
            Action::ResumeHere(id) => self.resume_here(&id)?,
        }
        Ok(Effect::Applied)
    }
}

impl Action {
    pub fn valid_review_request(
        &self,
        listed: impl Fn(&crate::runtime::Route) -> bool,
        git: bool,
        checkpoints: bool,
    ) -> bool {
        use crate::{
            host_protocol::GitDiffScope,
            side_chat::{valid_model, valid_route},
        };
        let (route, model) = match self {
            Self::Fleet(_, r) => return r.valid(listed),
            Self::GenerateReviewGuide(_, r) => {
                let checkpoint = matches!(r.scope, GitDiffScope::Checkpoint { .. });
                if !git
                    || !r.scope.is_valid()
                    || (checkpoint && !checkpoints)
                    || (r.recorded_turn && !checkpoint)
                {
                    return false;
                }
                (&r.route, &r.model)
            }
            Self::AskSideChat(_, r) => {
                if !r.valid() {
                    return false;
                }
                (&r.route, &r.model)
            }
            _ => return true,
        };
        route.as_ref().is_none_or(|r| valid_route(r, listed(r)))
            && model.as_deref().is_none_or(valid_model)
    }
    pub fn review_capability(&self) -> Option<&'static str> {
        match self {
            Self::Fleet(..) => Some(crate::host_protocol::FLEET_CAPABILITY),
            Self::Evidence(_) => Some(crate::host_protocol::EVIDENCE_BOARD_CAPABILITY),
            Self::GenerateReviewGuide(..) | Self::CancelReviewGuide(_) => {
                Some(crate::host_protocol::REVIEW_GUIDE_CAPABILITY)
            }
            Self::AskSideChat(..)
            | Self::CancelSideChat(_)
            | Self::ClearSideChat(_)
            | Self::CloseSideChat(_) => Some(crate::host_protocol::SIDE_CHAT_CAPABILITY),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn review_requests_validate_routes_models_scopes_and_wire_bounds() {
        use crate::{
            host_protocol::GitDiffScope, review_guide::ReviewGuideRequest, runtime::Runtime,
            side_chat::*,
        };
        let guide = |scope, route, model| {
            Action::GenerateReviewGuide(
                "lead".into(),
                Box::new(ReviewGuideRequest {
                    scope,
                    route,
                    model,
                    recorded_turn: false,
                }),
            )
        };
        let valid = |action: Action| action.valid_review_request(|_| false, true, true);
        assert!(!valid(guide(
            GitDiffScope::Uncommitted,
            Some(Runtime::Codex.route(None)),
            None
        )));
        assert!(!valid(guide(
            GitDiffScope::Uncommitted,
            Some(Runtime::Codex.route(Some("-bad".into()))),
            None
        )));
        for model in ["-x", "two words", "abc\u{7f}", &"x".repeat(257)] {
            assert!(!valid(guide(
                GitDiffScope::Uncommitted,
                None,
                Some(model.into())
            )));
        }
        assert!(!valid(guide(
            GitDiffScope::Branch {
                base: Some("--bad".into())
            },
            None,
            None
        )));
        let checkpoint = guide(
            GitDiffScope::Checkpoint {
                turn: "turn".into(),
            },
            None,
            None,
        );
        assert!(!checkpoint.valid_review_request(|_| true, true, false));
        assert!(!checkpoint.valid_review_request(|_| true, false, true));
        assert!(valid(checkpoint));
        let mut chat = SideChatRequest {
            session_id: None,
            anchor: SideChatAnchor::General,
            question: "why".into(),
            route: None,
            model: None,
        };
        assert!(chat.valid());
        chat.question = " ".into();
        assert!(!chat.valid());
        chat.question = "why".into();
        chat.session_id = Some("x".repeat(257));
        assert!(!chat.valid());
        chat.session_id = None;
        chat.anchor = SideChatAnchor::Message {
            turn_id: "turn".into(),
            excerpt: "x".repeat(16385),
        };
        assert!(!chat.valid());
    }
    #[test]
    fn open_code_answers_preserve_each_group_without_changing_legacy_serialization() {
        let request = RequestId::Text("que_test".into());
        let answers = vec![vec!["North, East".into(), "South".into()], vec![]];
        let typed = json!({"answer_open_code_questions": ["que_test", answers]});
        assert_eq!(
            serde_json::to_value(Action::AnswerOpenCodeQuestions(
                request.clone(),
                answers.clone()
            ))
            .unwrap(),
            typed
        );
        assert!(matches!(serde_json::from_value::<Action>(typed).unwrap(),
                         Action::AnswerOpenCodeQuestions(id, values) if id == request && values == answers));
        assert_eq!(
            serde_json::to_value(Action::AnswerQuestions(request, vec!["North, East".into()]))
                .unwrap(),
            json!({"answer_questions": ["que_test", ["North, East"]]})
        );
    }
}
