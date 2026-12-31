//! What Back closes, in one place for the header button, the iOS edge swipe
//! and Android's system Back. The nearest layer goes first, so one Back never
//! skips a sheet, a paused game or the page behind it.

/// The layers that can cover the screen itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Layers {
    pub(crate) cabinet: bool,
    pub(crate) fleet: bool,
    pub(crate) evidence: bool,
    pub(crate) review_sheet: bool,
    pub(crate) planner_sheet: bool,
    pub(crate) portable_task_sheet: bool,
    pub(crate) session_actions: bool,
    pub(crate) access_picker: bool,
    pub(crate) file_preview: bool,
    pub(crate) conversation_tools: bool,
    pub(crate) composer: bool,
    pub(crate) secret_request: bool,
    /// Home's expanded More row.
    pub(crate) home_actions: bool,
    pub(crate) hook_approval: bool,
    pub(crate) project_settings: bool,
    /// Active inline review note / line selection inside Changes & plan.
    pub(crate) review_note: bool,
    pub(crate) checkpoint: bool,
    /// A form or catalog that covers the list of its own screen.
    pub(crate) form: bool,
    /// The menu, a bar or the key panel of the terminal on screen.
    pub(crate) terminal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// A request owns this screen, or an edit is open: Back stays in the app
    /// and changes nothing.
    Held,
    Cabinet,
    Fleet,
    Evidence,
    ReviewSheet,
    PlannerSheet,
    PortableTaskSheet,
    SessionActions,
    AccessPicker,
    FilePreview,
    ConversationTools,
    Composer,
    SecretRequest,
    HomeActions,
    HookApproval,
    ProjectSettings,
    ReviewNote,
    Checkpoint,
    Form,
    Terminal,
    /// Leave for the screen before this one.
    Screen,
}

/// The next thing Back does, or `None` at the root, where the phone decides.
/// `held` only matters where Back would otherwise do something.
pub(crate) fn next(layers: Layers, leaves_screen: bool, held: bool) -> Option<Step> {
    let step = [
        (layers.cabinet, Step::Cabinet),
        (layers.fleet, Step::Fleet),
        (layers.evidence, Step::Evidence),
        (layers.review_sheet, Step::ReviewSheet),
        (layers.planner_sheet, Step::PlannerSheet),
        (layers.portable_task_sheet, Step::PortableTaskSheet),
        (layers.session_actions, Step::SessionActions),
        (layers.access_picker, Step::AccessPicker),
        (layers.file_preview, Step::FilePreview),
        (layers.conversation_tools, Step::ConversationTools),
        (layers.composer, Step::Composer),
        (layers.secret_request, Step::SecretRequest),
        (layers.home_actions, Step::HomeActions),
        (layers.hook_approval, Step::HookApproval),
        (layers.project_settings, Step::ProjectSettings),
        (layers.review_note, Step::ReviewNote),
        (layers.checkpoint, Step::Checkpoint),
        (layers.form, Step::Form),
        (layers.terminal, Step::Terminal),
        (leaves_screen, Step::Screen),
    ]
    .into_iter()
    .find_map(|(open, step)| open.then_some(step))?;
    Some(if held { Step::Held } else { step })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_sheet_precedes_the_page_and_respects_navigation_lock() {
        let layers = Layers {
            review_sheet: true,
            review_note: true,
            ..Default::default()
        };
        assert_eq!(next(layers, true, true), Some(Step::Held));
        assert_eq!(next(layers, true, false), Some(Step::ReviewSheet));
    }

    #[test]
    fn the_root_leaves_back_to_the_phone() {
        assert_eq!(next(Layers::default(), false, false), None);
        assert_eq!(
            next(Layers::default(), false, true),
            None,
            "a pairing request at the root must not trap the user in the app"
        );
    }

    #[test]
    fn the_nearest_layer_closes_before_the_screen() {
        let mut layers = Layers {
            cabinet: true,
            conversation_tools: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::Cabinet));
        layers.cabinet = false;
        assert_eq!(next(layers, true, false), Some(Step::ConversationTools));
        layers.conversation_tools = false;
        assert_eq!(next(layers, true, false), Some(Step::Screen));
    }

    #[test]
    fn project_settings_returns_to_the_project() {
        let layers = Layers {
            project_settings: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::ProjectSettings));
    }

    #[test]
    fn a_form_closes_before_its_screen() {
        let layers = Layers {
            form: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::Form));
        assert_eq!(next(Layers::default(), true, false), Some(Step::Screen));
    }

    #[test]
    fn a_terminals_menu_closes_before_the_terminal_and_after_a_sheet() {
        let mut layers = Layers {
            conversation_tools: true,
            terminal: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::ConversationTools));
        layers.conversation_tools = false;
        assert_eq!(next(layers, true, false), Some(Step::Terminal));
        layers.terminal = false;
        assert_eq!(next(layers, true, false), Some(Step::Screen));
    }

    #[test]
    fn a_layer_on_a_root_screen_still_closes() {
        let layers = Layers {
            cabinet: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, false, false), Some(Step::Cabinet));
    }

    #[test]
    fn a_pending_reply_holds_back_inside_the_app() {
        assert_eq!(next(Layers::default(), true, true), Some(Step::Held));
    }

    #[test]
    fn an_active_review_note_dismisses_before_leaving_turn_review() {
        let mut layers = Layers {
            review_note: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::ReviewNote));
        layers.review_note = false;
        layers.checkpoint = true;
        assert_eq!(next(layers, true, false), Some(Step::Checkpoint));
        layers.checkpoint = false;
        assert_eq!(next(layers, true, false), Some(Step::Screen));
    }

    #[test]
    fn planner_and_portable_task_sheets_close_before_conversation_tools_or_screen() {
        let mut layers = Layers {
            planner_sheet: true,
            portable_task_sheet: true,
            conversation_tools: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::PlannerSheet));
        layers.planner_sheet = false;
        assert_eq!(next(layers, true, false), Some(Step::PortableTaskSheet));
        layers.portable_task_sheet = false;
        assert_eq!(next(layers, true, false), Some(Step::ConversationTools));
        layers.conversation_tools = false;
        assert_eq!(next(layers, true, false), Some(Step::Screen));
    }

    #[test]
    fn a_secret_request_sheet_closes_after_topmost_overlays_and_before_leaving_the_conversation() {
        let mut layers = Layers {
            cabinet: true,
            fleet: true,
            evidence: true,
            review_sheet: true,
            secret_request: true,
            session_actions: true,
            access_picker: true,
            file_preview: true,
            conversation_tools: true,
            composer: true,
            ..Layers::default()
        };
        assert_eq!(next(layers, true, false), Some(Step::Cabinet));
        layers.cabinet = false;
        assert_eq!(next(layers, true, false), Some(Step::Fleet));
        layers.fleet = false;
        assert_eq!(next(layers, true, false), Some(Step::Evidence));
        layers.evidence = false;
        assert_eq!(next(layers, true, false), Some(Step::ReviewSheet));
        layers.review_sheet = false;
        assert_eq!(next(layers, true, false), Some(Step::SessionActions));
        layers.session_actions = false;
        assert_eq!(next(layers, true, false), Some(Step::AccessPicker));
        layers.access_picker = false;
        assert_eq!(next(layers, true, false), Some(Step::FilePreview));
        layers.file_preview = false;
        assert_eq!(next(layers, true, false), Some(Step::ConversationTools));
        layers.conversation_tools = false;
        assert_eq!(next(layers, true, false), Some(Step::Composer));
        layers.composer = false;
        assert_eq!(next(layers, true, false), Some(Step::SecretRequest));
        layers.secret_request = false;
        assert_eq!(next(layers, true, false), Some(Step::Screen));
    }
}
