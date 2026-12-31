use super::{Connection, Pending, Route, Store};
use crate::runtime::Billing;
use crate::{
    changed::Changed,
    codex::{
        history::ResumedThread,
        reply::Reply,
        request::{Call, ThreadCommand},
    },
};
use std::io;

const UNCONFIRMED_INPUT: &str = "The session changed before Codex confirmed delivery.";

/// The durable queue owns the input until its native receipt arrives.
pub(super) enum Promotion {
    Resuming,
    Codex,
    Claude(String),
    Antigravity(i64),
    Finished(PromotionResult),
}

pub enum PromotionResult {
    Accepted,
    Rejected(String),
    Unknown,
}

#[derive(Default)]
pub(super) struct Draft {
    pub contexts: Vec<crate::mentions::ComposerContext>,
    pub text: String,
    pub(super) images: Vec<crate::mentions::ImageInput>,
    sent: Option<SentInput>,
    delivery: InputDelivery,
}

#[derive(Default)]
enum InputDelivery {
    #[default]
    Untracked,
    Waiting,
    Complete(Result<(), String>),
}

impl Draft {
    pub(super) fn payload(&self) -> crate::mentions::QueuedPrompt {
        crate::mentions::QueuedPrompt {
            text: self.text.clone(),
            contexts: self.contexts.clone(),
            attachments: self.images.clone(),
            ..Default::default()
        }
    }
    pub(super) fn rendered(&self) -> String {
        crate::mentions::attributed(&self.text, &self.contexts)
    }
    pub(super) fn has_inline_image(&self) -> bool {
        self.images
            .iter()
            .any(|image| matches!(image, crate::mentions::ImageInput::Clipboard(..)))
    }

    pub(super) fn has_unsent_or_pending(&self) -> bool {
        !self.contexts.is_empty()
            || !self.text.is_empty()
            || !self.images.is_empty()
            || matches!(self.delivery, InputDelivery::Waiting)
    }

    pub(super) fn with_input(text: String, images: Vec<crate::mentions::ImageInput>) -> Self {
        Self {
            text,
            images,
            ..Self::default()
        }
    }

    /// Text a relaunched client may put back in the composer. A submitted draft
    /// lives in the transport's pending list instead, and an unconfirmed send is
    /// filtered by `Store::unsent_drafts`. A draft with an attachment is left out
    /// rather than restored as different text without its attachment.
    pub(super) fn unsent_text(&self) -> Option<String> {
        (self.sent.is_none()
            && self.images.is_empty()
            && (!self.text.is_empty() || !self.contexts.is_empty()))
        .then(|| self.rendered())
    }

    fn complete_delivery(&mut self, result: Result<(), String>) {
        if matches!(self.delivery, InputDelivery::Waiting) {
            self.delivery = InputDelivery::Complete(result);
        }
    }

    /// What a delivered copy of this draft looks like in a transcript: trimmed text and
    /// its attachments. A pasted image has no identity the transcript echoes, so two
    /// different pastes look alike (`None`).
    pub(super) fn signature(&self) -> (String, Vec<Option<String>>) {
        signature(&self.rendered(), &self.images)
    }
    pub(super) fn restore_before(mut self, newer: &mut Draft) {
        if !self.text.is_empty() && !newer.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&newer.text);
        self.images.append(&mut newer.images);
        newer.text = self.text;
        newer.images = self.images;
        self.contexts.append(&mut newer.contexts);
        newer.contexts = self.contexts;
    }
}
enum SentInput {
    Draft(String, Vec<crate::mentions::ImageInput>),
    PaletteCommand,
    Question(Box<crate::asks::Ask>, String),
}
impl SentInput {
    fn text(&self) -> Option<&str> {
        match self {
            Self::Draft(text, _) | Self::Question(_, text) => Some(text),
            Self::PaletteCommand => None,
        }
    }
}
#[derive(Debug)]
pub(super) struct Submit {
    opening_preset: Option<crate::runtime::Access>,
    options: Option<super::routes_thread::Options>,
    owner: Option<String>,
    expected_turn: Option<String>,
    selection: u64,
    routine: bool,
    command: Option<ThreadCommand>,
    /// Handoff items injected after thread/start and before the first turn.
    inject: Vec<serde_json::Value>,
    /// The sender statement for this message, fixed when the host accepted it.
    context: Option<String>,
    memory_attachment: Option<crate::memory::Attachment>,
    worker_notice: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerNoticeReceipt {
    Accepted(u64),
    Rejected(u64),
    /// The turn changed during the account check, before any native send.
    Deferred(u64),
}

#[derive(Debug)]
pub(super) enum Operation {
    New(Submit),
    Account(Submit),
    Send(Submit),
    Inject(Submit),
    Stop(String),
}
impl Operation {
    pub(super) fn worker_notice(&self) -> Option<u64> {
        match self {
            Self::Send(s) | Self::Account(s) => s.worker_notice,
            _ => None,
        }
    }
    pub(super) fn thread(&self) -> Option<&str> {
        match self {
            Self::New(s) | Self::Account(s) | Self::Send(s) | Self::Inject(s) => s.owner.as_deref(),
            Self::Stop(id) => Some(id),
        }
    }
}
impl Store {
    /// Called immediately after dispatch, before another native event can arrive.
    pub fn track_promotion(&mut self, thread: &str) {
        let state = if self.resume_sends.contains(thread) {
            Promotion::Resuming
        } else if self.is_session_scoped() {
            self.claude_pending_message(thread)
                .map(Promotion::Claude)
                .unwrap_or(Promotion::Finished(PromotionResult::Unknown))
        } else if self.is_antigravity() {
            self.antigravity_pending_prompt(thread)
                .map(Promotion::Antigravity)
                .unwrap_or(Promotion::Finished(PromotionResult::Unknown))
        } else if self.track_codex_input(thread) {
            Promotion::Codex
        } else {
            Promotion::Finished(PromotionResult::Unknown)
        };
        self.promotions.insert(thread.into(), state);
    }

    pub fn take_promotion_result(&mut self, thread: &str) -> Option<PromotionResult> {
        match self.promotions.get(thread)? {
            Promotion::Resuming if !self.resume_sends.contains(thread) => {
                // A declined review or a failed resume never reached the turn writer.
                self.drafts.remove(&Some(thread.to_owned()));
                self.restored_drafts.remove(thread);
                self.promotions.remove(thread);
                Some(PromotionResult::Rejected(
                    "The session did not resume.".into(),
                ))
            }
            Promotion::Codex => {
                let result = self.take_codex_input_delivery(thread)?;
                self.promotions.remove(thread);
                Some(match result {
                    Ok(()) => PromotionResult::Accepted,
                    Err(error) => PromotionResult::Rejected(error),
                })
            }
            Promotion::Finished(_) => match self.promotions.remove(thread) {
                Some(Promotion::Finished(result)) => Some(result),
                _ => unreachable!(),
            },
            _ => None,
        }
    }

    /// Retire an input before transferring drafts to a replacement store.
    /// Use the same delivery evidence as ending the session: a queued first
    /// message or account check is unsent, but a lost native receipt is not.
    pub fn retire_input(&mut self, thread: &str) {
        match self.promotions.get(thread) {
            Some(Promotion::Resuming) => self.cancel_held_resume(thread),
            Some(Promotion::Claude(_)) => {
                // If the process is already gone, delivery remains unknown.
                let _ = self.claude_end(thread);
            }
            Some(Promotion::Codex) | None => self.cancel_tracked_codex_input(thread),
            _ => (),
        }
    }

    pub(super) fn forget_delivery(&mut self, pending: &Pending) {
        // Account checks and resume requests cannot have delivered a turn.
        if let Pending::Compose(Operation::Send(send)) = pending
            && let Some(thread) = &send.owner
            && let Some(state @ Promotion::Codex) = self.promotions.get_mut(thread)
        {
            *state = Promotion::Finished(PromotionResult::Unknown);
        }
    }

    /// Let the host reply to the submitting connection after Codex confirms this input.
    /// An existing thread that first needs to resume still uses the existing open flow.
    pub fn track_codex_input(&mut self, thread: &str) -> bool {
        if let Some(draft) = self.drafts.get_mut(&Some(thread.to_owned()))
            && matches!(draft.sent, Some(SentInput::Draft(..)))
        {
            draft.delivery = InputDelivery::Waiting;
            true
        } else {
            false
        }
    }

    pub fn take_codex_input_delivery(&mut self, thread: &str) -> Option<Result<(), String>> {
        match self.drafts.get_mut(&Some(thread.to_owned())) {
            Some(draft) => match std::mem::take(&mut draft.delivery) {
                InputDelivery::Waiting => {
                    draft.delivery = InputDelivery::Waiting;
                    None
                }
                InputDelivery::Complete(result) => Some(result),
                InputDelivery::Untracked => Some(Err(UNCONFIRMED_INPUT.into())),
            },
            None => Some(Err(UNCONFIRMED_INPUT.into())),
        }
    }

    pub(super) fn worker_notice_id(&self) -> Option<u64> {
        match self.sender {
            Some(
                crate::surface::Sender::WorkerNotice { id }
                | crate::surface::Sender::PeerNotice { id },
            ) => Some(id),
            _ => None,
        }
    }

    pub fn take_worker_notice_receipts(&mut self) -> Vec<WorkerNoticeReceipt> {
        std::mem::take(&mut self.worker_notice_receipts)
    }

    /// Dispatch an action the host accepted from `sender`. A message this submits, now or
    /// later from a queue or a deferred resume, carries that sender's statement.
    pub fn dispatch_as(
        &mut self,
        action: crate::actions::Action,
        sender: crate::surface::Sender,
    ) -> io::Result<crate::actions::Effect> {
        let previous = self.sender.replace(sender);
        let result = self.dispatch(action);
        self.sender = previous;
        result
    }
    /// Enable budgeted Tier-1 memory injection on the first turn of new sessions and workers.
    pub fn enable_memory(&mut self, store_path: std::path::PathBuf, host_id: String) {
        self.memory = Some(crate::memory::MemoryConfig {
            store_path,
            host_id,
            brief_override: None,
        });
    }
    /// Set or clear a pre-filtered Tier-1 brief override (used for remote worker jobs).
    pub fn set_memory_brief_override(&mut self, brief: Option<String>) {
        if let Some(cfg) = &mut self.memory {
            cfg.brief_override = brief;
        }
    }
    pub(super) fn routine_input(&self) -> bool {
        matches!(self.sender, Some(crate::surface::Sender::Routine))
    }

    /// The statement for a message submitted now, from the host's current stamp.
    pub(super) fn sender_context(&self) -> Option<String> {
        self.sender
            .as_ref()
            .map(|sender| sender.context(&self.profile.route))
    }
    /// Sender context plus the budgeted Tier-1 pinned memory brief, attached once on
    /// the first turn of a new session or worker so subsequent turns stay cache-stable.
    pub(super) fn first_turn_context(&self) -> (Option<String>, Option<crate::memory::Attachment>) {
        self.first_turn_context_with_tools(self.profile.route.runtime.supports_workers())
    }

    pub(super) fn first_turn_context_with_tools(
        &self,
        has_tools: bool,
    ) -> (Option<String>, Option<crate::memory::Attachment>) {
        let sender = self.sender_context();
        let (instructions, attachment) = self.first_turn_session_instructions(has_tools);
        let mut parts = Vec::new();
        if let Some(sender) = sender {
            parts.push(sender);
        }
        if let Some(instructions) = instructions {
            parts.push(instructions);
        }
        ((!parts.is_empty()).then(|| parts.join("\n\n")), attachment)
    }

    /// Session-scoped OX guidance and Tier-1 pinned memory brief (without per-turn
    /// sender context). Passed through ACP `_meta.antigravity.systemPrompt.append`
    /// when supported, or combined into the first turn context otherwise.
    pub(super) fn first_turn_session_instructions(
        &self,
        has_tools: bool,
    ) -> (Option<String>, Option<crate::memory::Attachment>) {
        let mut context: Vec<String> = Vec::new();
        let hosted = std::env::var_os("OX_HOST_LIFETIME_SOCKET").is_some();
        if has_tools && hosted {
            context.push("Use list_ox_hosts to discover paired worker hosts and their capabilities when choosing where to run a worker.".into());
        }
        if has_tools && self.memory.is_some() {
            context.push(ox_memory::agent_guidance().into());
            context.push(ox_memory::ROUTINE_DISCOVERY_HINT.into());
        }
        let sender_reserve = self.sender_context().map_or(0, |s| s.len() + 2);
        let attachment = self.memory.as_ref().and_then(|config| {
            let budget = crate::links::claude::context::CONTEXT_LIMIT.saturating_sub(
                sender_reserve + context.iter().map(|part| part.len() + 2).sum::<usize>(),
            );
            if budget < 8 {
                return None;
            }
            let brief = crate::memory::first_turn_brief(
                config,
                &self.profile.project,
                &self.profile.route,
            )?;
            let brief = crate::memory::fit_utf8_bytes(&brief, budget);
            let entries = brief.lines().filter(|line| line.starts_with("- [")).count();
            context.push(brief);
            (entries > 0).then(|| crate::memory::Attachment {
                entries,
                from_parent_host: config
                    .brief_override
                    .as_deref()
                    .is_some_and(|brief| !brief.trim().is_empty()),
            })
        });
        (
            (!context.is_empty()).then(|| context.join("\n\n")),
            attachment,
        )
    }

    /// Record an acknowledged startup brief or restore its saved metadata without opening a thread.
    pub fn remember_memory_attachment(&mut self, id: &str, attachment: crate::memory::Attachment) {
        self.memory_attachments.insert(id.to_owned(), attachment);
        self.changed.mark(Changed::THREADS);
    }

    pub fn restore_memory_activity(&mut self, id: &str, activity: Vec<crate::memory::Activity>) {
        self.memory_activity.insert(id.to_owned(), activity);
        self.changed.mark(Changed::THREADS);
    }

    pub fn record_memory_activity(&mut self, id: &str, activity: crate::memory::Activity) {
        let recent = self.memory_activity.entry(id.to_owned()).or_default();
        recent.push(activity);
        let excess = recent.len().saturating_sub(crate::memory::RECENT_ACTIVITY);
        recent.drain(..excess);
        self.changed.mark(Changed::THREADS);
    }

    pub fn new_session(&mut self) {
        if self.remote().is_some() {
            if let Err(e) = self.dispatch_remote(crate::actions::Action::NewDraft) {
                self.notice = Some(e.to_string());
            }
            return;
        }
        self.selection += 1;
        self.reset_composer_layers();
        self.selected = None;
    }
    pub fn draft(&self, id: Option<&str>) -> &str {
        self.drafts
            .get(&id.map(str::to_owned))
            .map_or("", |d| d.text.as_str())
    }
    pub fn image_model_warning(&self, id: Option<&str>) -> Option<&'static str> {
        if self
            .draft_images(id)
            .iter()
            .all(|input| matches!(input, crate::mentions::ImageInput::Document { .. }))
        {
            return None;
        }
        let chosen = self.options(id);
        self.command_caps(id).models.get(&chosen.model)?.input_modalities.as_ref()
            .filter(|modalities| !modalities.iter().any(|m| m=="image"))
            .map(|_| "This model accepts text only. Choose an image-capable model or remove the attachment.")
    }
    pub fn draft_images(&self, id: Option<&str>) -> &[crate::mentions::ImageInput] {
        self.drafts
            .get(&id.map(str::to_owned))
            .map_or(&[], |d| d.images.as_slice())
    }
    /// False leaves ordinary text to the platform editor at the current caret.
    pub fn attach_pasted_document(&mut self, owner: Option<&str>, text: &str) -> io::Result<bool> {
        if !self.replica_can_attach_file(owner) {
            return Ok(false);
        }
        if let Some(document) = crate::mentions::pasted_document(text, self.draft_images(owner))? {
            self.attach_image(owner, document);
            return Ok(true);
        }
        Ok(false)
    }
    pub fn attach_image(&mut self, id: Option<&str>, image: crate::mentions::ImageInput) {
        self.drafts
            .entry(id.map(str::to_owned))
            .or_default()
            .images
            .push(image);
    }
    pub fn remove_image(&mut self, id: Option<&str>, index: usize) {
        if let Some(d) = self.drafts.get_mut(&id.map(str::to_owned))
            && index < d.images.len()
        {
            d.images.remove(index);
        }
    }
    pub fn edit(&mut self, id: Option<&str>, text: String) {
        self.drafts.entry(id.map(str::to_owned)).or_default().text = text;
    }
    /// The exact composer texts a new app process may restore as drafts. Text
    /// with a send in flight, or a send the host never acknowledged, is not
    /// included: a prompt the host may have received must not be rehydrated and
    /// sent twice. Attachments are not included.
    pub fn unsent_drafts(&self) -> Vec<(Option<String>, String)> {
        let mut drafts: Vec<_> = self
            .drafts
            .iter()
            .filter_map(|(owner, draft)| {
                if self.pending_queue_copy(owner.as_deref(), draft) {
                    return None;
                }
                let text = draft.unsent_text()?;
                (!text.trim().is_empty()).then_some((owner.clone(), text))
            })
            .filter(|(owner, _)| !self.holds_unconfirmed(owner.as_deref()))
            .collect();
        drafts.sort_by(|left, right| left.0.cmp(&right.0));
        drafts
    }
    pub fn has_composer_input(&self) -> bool {
        self.drafts
            .values()
            .any(|d| !d.text.is_empty() || !d.images.is_empty() || !d.contexts.is_empty())
            || self.has_pending_turn()
    }
    pub fn has_unsent_images(&self) -> bool {
        self.drafts.values().any(|d| !d.images.is_empty())
    }
    pub(super) fn clear_sent_drafts(&mut self) {
        for draft in self.drafts.values_mut() {
            draft.sent = None;
        }
    }
    /// Includes the interval between accepting a send and receiving turn/started.
    pub fn has_pending_turn(&self) -> bool {
        self.opencode_pending_turn()
            || self.antigravity_opening()
            || !self.resume_sends.is_empty()
            || self.drafts.values().any(|d| d.sent.is_some())
            || self
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Compose(_)))
    }

    pub fn sending(&self, id: Option<&str>) -> bool {
        if self.is_opencode() {
            return self.opencode_sending(id);
        }
        if let Some(remote) = self.remote() {
            return remote.sending.contains(id.unwrap_or("")) || self.pending_input(id);
        }
        id.is_some_and(|id| self.resume_sends.contains(id))
            || self
                .drafts
                .get(&id.map(str::to_owned))
                .is_some_and(|d| d.sent.is_some())
    }
    pub fn can_send(&self, id: Option<&str>) -> bool {
        if self.is_opencode() {
            return self.opencode_can_send(id) && id.is_none_or(|id| !self.access_blocks_send(id));
        }
        if let Some(remote) = self.remote() {
            return match id {
                None => remote.scope_caps.iter().any(|s| s == "start"),
                Some(id) => remote.can(id, "send") || remote.can(id, "steer"),
            };
        }
        !self.sending(id) && self.ready_to_send(id)
    }
    pub(super) fn ready_to_send(&self, id: Option<&str>) -> bool {
        id.is_none_or(|id| !self.access_blocks_send(id)) && self.ready_to_send_runtime(id)
    }
    pub(super) fn ready_to_send_runtime(&self, id: Option<&str>) -> bool {
        self.state == Connection::Ready
            && (!self.is_antigravity() || self.antigravity_can_submit(id))
            && (!self.is_session_scoped() || self.claude_can_submit(id))
            && id.is_none_or(|thread| !self.changing_options(thread))
            && id.is_none_or(|id| {
                !self.in_terminal(id)
                    && !self.moving_threads.contains(id)
                    && !self.is_native_live(id)
                    && self
                        .transcripts
                        .get(id)
                        .is_some_and(|t| t.ready && t.verified)
            })
    }
    /// The composer is usable: the thread can take a message now, or it is ended and a
    /// send reopens it first. Ending or reaping a process never disables the composer.
    pub fn can_compose(&self, id: Option<&str>) -> bool {
        self.can_send(id) || id.is_some_and(|id| self.can_resume_send(id))
    }
    /// An ended thread (no live process) that a send can reopen. Local stores only; a
    /// remote client reads the host's `send` capability instead.
    pub(super) fn can_resume_send(&self, id: &str) -> bool {
        self.remote().is_none()
            && self.ended_threads.contains(id)
            && !self.moving_threads.contains(id)
            && !self.is_native_live(id)
            && matches!(self.state, Connection::Ready | Connection::Connecting)
            && !self.has_live_session(id)
            && !self.in_terminal(id)
            && !self.sending(Some(id))
            && self.catalog.get(id).is_some()
            // A Claude route still connecting can start the resumed process itself: it
            // never waits on the blank draft process, so a reaped route's first send works.
            && !(self.is_session_scoped() && id.contains('/'))
    }
    /// Reopen an ended thread and keep the draft to send once it is ready. Claude resumes
    /// with the message as the process's first input; Codex resumes, then `flush_resume_sends`
    /// submits the draft when the thread is verified.
    fn resume_and_send(&mut self, id: &str) -> io::Result<()> {
        let draft = self.drafts.get(&Some(id.to_owned()));
        let text = draft.map_or("", |d| d.text.as_str());
        let has_images = draft.is_some_and(|d| !d.images.is_empty());
        if text.trim().is_empty() && !has_images {
            return Err(io::Error::other("Enter a message"));
        }
        if self.is_session_scoped() {
            return self.claude_resume_send(id, None);
        }
        if !self.is_antigravity() && self.is_slash_input(Some(id), text) {
            return Err(io::Error::other("Open this command in stock Codex"));
        }
        self.ended_threads.remove(id);
        self.resume_sends.insert(id.into());
        if let Some(sender) = self.sender.clone() {
            self.resume_senders.insert(id.into(), sender);
        }
        let opened = if self.state == Connection::Ready {
            self.open_catalog_id(id)
        } else {
            // The runtime is still connecting; `connected` reopens what is listed here.
            if !self.routine_input() {
                self.selection += 1;
                self.selected = Some(id.into());
            }
            self.reopen.push(id.into());
            self.mark_loading(id);
            Ok(())
        };
        if let Err(error) = opened {
            self.resume_sends.remove(id);
            self.resume_senders.remove(id);
            self.ended_threads.insert(id.into());
            return Err(error);
        }
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
        Ok(())
    }
    /// Submit drafts waiting on a reopened thread once it can take them. A reopen that
    /// failed drops the wait and leaves the draft in the composer.
    pub(super) fn flush_resume_sends(&mut self) {
        if self.resume_sends.is_empty() {
            return;
        }
        let waiting: Vec<String> = self.resume_sends.iter().cloned().collect();
        for id in waiting {
            if self.held_yolo_resumes.contains_key(&id) {
                continue;
            }
            self.resume_sends.remove(&id);
            if self.can_send(Some(&id)) {
                if self
                    .routine_resume_access(&id)
                    .is_some_and(|access| Some(access) != self.applied_access(Some(&id)))
                {
                    self.resume_senders.remove(&id);
                    self.resume_commands.remove(&id);
                    if let Some(t) = self.transcripts.get_mut(&id) {
                        t.error = Some(
                            "The thread did not resume with the routine's configured access mode."
                                .into(),
                        );
                    }
                    self.changed.transcript(&id);
                    continue;
                }
                // The message goes out with the stamp it was accepted with, not with
                // whatever the host is dispatching when the thread becomes ready.
                let previous = std::mem::replace(&mut self.sender, self.resume_senders.remove(&id));
                let submitted = match self.resume_commands.remove(&id) {
                    Some((command, from_palette)) => {
                        self.submit_operation(Some(&id), Some(command), from_palette)
                    }
                    None => self.submit(Some(&id)),
                };
                self.sender = previous;
                if submitted.is_ok()
                    && matches!(self.promotions.get(&id), Some(Promotion::Resuming))
                {
                    self.track_promotion(&id);
                }
                if let Err(error) = submitted {
                    self.notice = Some(error.to_string());
                    self.changed.mark(Changed::NOTICE);
                }
                continue;
            }
            let t = self.transcripts.get(&id);
            let opening = !matches!(
                self.state,
                Connection::Closed(_) | Connection::SignInRequired
            ) && (matches!(self.state, Connection::Connecting)
                || t.is_some_and(|t| t.loading || (t.ready && !t.verified)));
            if opening && t.is_none_or(|t| t.error.is_none()) {
                self.resume_sends.insert(id);
            } else {
                if let Some(t) = self.transcripts.get_mut(&id) {
                    t.loading = false;
                }
                self.resume_senders.remove(&id);
                self.resume_commands.remove(&id);
                self.ended_threads.insert(id.clone());
                self.notice = Some(
                    "The thread did not resume. Your message is still in the composer.".into(),
                );
                self.changed.mark(Changed::NOTICE);
                self.changed.transcript(&id);
            }
        }
    }
    pub(crate) fn send_client_message(
        &mut self,
        owner: Option<String>,
        text: String,
        images: Vec<crate::mentions::ImageInput>,
    ) -> io::Result<()> {
        if self.sending(owner.as_deref()) {
            return Err(io::Error::other("A message is already being submitted"));
        }
        let previous = self
            .drafts
            .insert(owner.clone(), Draft::with_input(text, images));
        match self.submit(owner.as_deref()) {
            Ok(()) => {
                // A background send must preserve the person's unsent draft.
                if matches!(
                    self.sender,
                    Some(
                        crate::surface::Sender::PeerNotice { .. }
                            | crate::surface::Sender::WorkerNotice { .. }
                            | crate::surface::Sender::Routine
                    )
                ) && let Some(previous) = previous
                    && let Some(current) = self.drafts.get_mut(&owner)
                {
                    previous.restore_before(current);
                }
                Ok(())
            }
            Err(error) => {
                self.drafts.remove(&owner);
                if let Some(d) = previous {
                    self.drafts.insert(owner, d);
                }
                Err(error)
            }
        }
    }
    /// Open a new session that continues another one. Codex receives `items`
    /// through thread/inject_items before the first turn; a Claude `text`
    /// already carries its context block, so `items` must be empty there.
    pub fn start_handoff(&mut self, text: String, items: Vec<serde_json::Value>) -> io::Result<()> {
        if (self.is_session_scoped() || self.is_antigravity()) && !items.is_empty() {
            return Err(io::Error::other("This runtime has no history injection"));
        }
        if self.is_antigravity() {
            return self.antigravity_handoff(text);
        }
        self.handoff_items = (!items.is_empty()).then_some(items);
        self.claude_handoff = self.is_session_scoped();
        let result = self.send_client_message(None, text, vec![]);
        self.handoff_items = None;
        self.claude_handoff = false;
        result
    }
    pub fn submit(&mut self, id: Option<&str>) -> io::Result<()> {
        if self.remote().is_some() {
            return self
                .dispatch_remote(crate::actions::Action::Submit(id.map(str::to_owned)))
                .map(|_| ());
        }
        if let Some(thread) = id
            && self.can_resume_send(thread)
        {
            return self.resume_and_send(thread);
        }
        if self.is_antigravity() {
            return self.antigravity_submit(id, None);
        }
        if self.is_session_scoped() {
            return self.claude_submit(id, None);
        }
        self.submit_operation(id, None, false)
    }
    pub(super) fn submit_operation(
        &mut self,
        id: Option<&str>,
        command: Option<ThreadCommand>,
        from_palette: bool,
    ) -> io::Result<()> {
        if !self.can_send(id) {
            return Err(io::Error::other("Wait for the thread to be ready"));
        }
        if command.is_none()
            && !from_palette
            && let Some(warning) = self.image_model_warning(id)
        {
            return Err(io::Error::other(warning));
        }
        let owner = id.map(str::to_owned);
        if command.is_none() && self.is_slash_input(id, self.draft(id)) {
            return Err(io::Error::other("Open this command in stock Codex"));
        }
        let draft = self.drafts.entry(owner.clone()).or_default();
        if !from_palette && draft.text.trim().is_empty() && draft.images.is_empty() {
            return Err(io::Error::other("Enter a message"));
        }
        if let Some(id) = id
            && self.held_yolo_resumes.contains_key(id)
        {
            self.resume_sends.insert(id.into());
            if let Some(sender) = self.sender.clone() {
                self.resume_senders.insert(id.into(), sender);
            }
            if let Some(command) = command {
                self.resume_commands
                    .insert(id.into(), (command, from_palette));
            }
            self.changed.transcript(id);
            self.changed.mark(Changed::THREADS);
            return Ok(());
        }
        draft.sent = Some(if from_palette {
            SentInput::PaletteCommand
        } else {
            SentInput::Draft(
                std::mem::take(&mut draft.text),
                if command.is_none() {
                    std::mem::take(&mut draft.images)
                } else {
                    vec![]
                },
            )
        });
        self.submit_prepared(id, command)
    }

    pub(super) fn send_async_answer(
        &mut self,
        ask: crate::asks::Ask,
        thread: &str,
        text: String,
    ) -> io::Result<()> {
        self.drafts.entry(Some(thread.into())).or_default().sent =
            Some(SentInput::Question(Box::new(ask), text));
        self.submit_prepared(Some(thread), None)
    }

    fn submit_prepared(
        &mut self,
        id: Option<&str>,
        command: Option<ThreadCommand>,
    ) -> io::Result<()> {
        let owner = id.map(str::to_owned);
        let (context, memory_attachment) = if id.is_none() {
            self.first_turn_context()
        } else {
            (self.sender_context(), None)
        };
        let submit = Submit {
            opening_preset: self.next_preset,
            options: if let Some(id) = id {
                self.transcripts[id]
                    .send_options
                    .then(|| self.options(Some(id)))
            } else {
                self.draft_launch_options()
            },
            owner,
            expected_turn: id.and_then(|id| self.transcripts[id].active_turn.clone()),
            selection: self.selection,
            routine: self.routine_input(),
            command,
            inject: if id.is_none() {
                self.handoff_items.take().unwrap_or_default()
            } else {
                vec![]
            },
            context,
            memory_attachment,
            worker_notice: self.worker_notice_id(),
        };
        if id.is_none() {
            let model = submit
                .options
                .as_ref()
                .map(|s| s.model.clone())
                .or_else(|| match &self.profile.route.billing {
                    Billing::Api(alias) => Some(alias.clone()),
                    Billing::Subscription => None,
                });
            let preset = self.next_access();
            self.next_preset = None;
            self.request(
                Call::New {
                    preset,
                    project: self.profile.project.clone(),
                    model,
                },
                Pending::Compose(Operation::New(submit)),
            )
        } else {
            self.authorize_send(submit)
        }
    }

    fn authorize_send(&mut self, submit: Submit) -> io::Result<()> {
        if self.profile.route == Route::CODEX_SUBSCRIPTION {
            self.request(Call::Account, Pending::Compose(Operation::Account(submit)))
        } else {
            self.transmit(submit)
        }
    }
    pub(super) fn transmit(&mut self, mut submit: Submit) -> io::Result<()> {
        let id = submit.owner.as_deref().expect("opened thread");
        let t = &self.transcripts[id];
        if !t.ready
            || !t.verified
            || match &submit.command {
                Some(ThreadCommand::Goal(_) | ThreadCommand::Tier(_)) => false,
                Some(_) => t.active_turn.is_some(),
                None => t.active_turn != submit.expected_turn,
            }
            || self.state != Connection::Ready
        {
            let message = "The active turn or billing route changed before sending";
            if let Some(id) = submit.worker_notice {
                self.worker_notice_receipts
                    .push(WorkerNoticeReceipt::Rejected(id));
            }
            self.compose_failed(Operation::Send(submit), message.into());
            return Err(io::Error::other(message));
        }
        if submit.command.is_none() && submit.expected_turn.is_none() && !submit.inject.is_empty() {
            let items = std::mem::take(&mut submit.inject);
            return self.request(
                Call::Inject {
                    thread: id.into(),
                    items,
                },
                Pending::Compose(Operation::Inject(submit)),
            );
        }
        if let Some(command) = &submit.command {
            return self.request(
                Call::Command {
                    thread: id.into(),
                    command: command.clone(),
                },
                Pending::Compose(Operation::Send(submit)),
            );
        }
        let text = self.drafts[&submit.owner]
            .sent
            .as_ref()
            .and_then(SentInput::text)
            .expect("pending draft")
            .to_owned();
        let images = match &self.drafts[&submit.owner].sent {
            Some(SentInput::Draft(_, images)) => images.as_slice(),
            _ => &[],
        };
        let stamp = submit
            .context
            .as_deref()
            .and_then(crate::session_message::Source::context)
            .filter(|_| !text.is_empty())
            .map(|source| (text.clone(), source));
        let input = match crate::mentions::turn_input(text, images) {
            Ok(input) => input,
            Err(error) => {
                self.compose_failed(Operation::Send(submit), error.to_string());
                return Err(error);
            }
        };
        let call = match &submit.expected_turn {
            Some(turn) => Call::Steer {
                input,
                thread: id.into(),
                turn: turn.clone(),
                context: submit.context.clone(),
            },
            None => Call::Start {
                options: submit.options.clone(),
                input,
                thread: id.into(),
                context: submit.context.clone(),
            },
        };
        let thread = id.to_owned();
        self.request(call, Pending::Compose(Operation::Send(submit)))?;
        if let Some(stamp) = stamp
            && let Some(t) = self.transcripts.get_mut(&thread)
        {
            t.pending_sources.push_back(stamp);
        }
        Ok(())
    }
    pub fn stop(&mut self, id: &str) -> io::Result<()> {
        if self.remote().is_some() {
            return self.stop_replica(id.into());
        }
        if self.is_antigravity() {
            return self.antigravity_stop(id);
        }
        if self.is_opencode() {
            return self.opencode_dispatch(crate::actions::Action::Stop(id.into()));
        }
        if self.is_session_scoped() {
            return self.claude_stop(id);
        }
        let turn = self
            .transcripts
            .get(id)
            .and_then(|t| t.active_turn())
            .ok_or_else(|| io::Error::other("This thread has no active turn"))?
            .to_owned();
        let turn = turn.as_str();
        if let Some(t) = self.transcripts.get_mut(id) {
            t.stop_requested = Some(turn.to_owned());
        }
        self.request(
            Call::Stop {
                thread: id.into(),
                turn: turn.into(),
            },
            Pending::Compose(Operation::Stop(id.into())),
        )
    }

    /// End this client's live process for a thread. The thread stays in the
    /// catalog and opens again (Claude `--resume`, Codex `thread/resume`) on the
    /// next select. A Claude process is dropped, which kills its process group.
    /// A Codex thread is unsubscribed; the host drops the app-server once no
    /// thread in the scope is left.
    pub fn end_session(&mut self, id: &str) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::EndSession(id.into()));
        }
        if self.is_antigravity() {
            return self.antigravity_end(id);
        }
        if self.is_opencode() {
            return self.opencode_end(id);
        }
        if self.is_session_scoped() {
            self.claude_end(id)?;
            self.ended_threads.insert(id.into());
            return Ok(());
        }
        if self.state != Connection::Ready {
            return Err(io::Error::other("Reconnect to end this session"));
        }
        // Another client holds the writer lock: OX only views it, so there is nothing of
        // OX's to end (an unsubscribe would only answer notLoaded).
        if self.is_native_live(id) {
            return Err(io::Error::other(
                "Another client is running this thread; OX only follows it",
            ));
        }
        if !self
            .transcripts
            .get(id)
            .is_some_and(|t| t.ready || t.loading)
        {
            return Err(io::Error::other("This thread has no live session"));
        }
        if self.in_terminal(id) {
            return Err(io::Error::other("This thread is open in a terminal"));
        }
        if self
            .transcripts
            .get(id)
            .is_some_and(|t| t.active_turn().is_some())
        {
            // Ending a running turn: interrupt it; the unsubscribe follows anyway.
            let _ = self.stop(id);
        }
        self.cancel_held_resume(id);
        self.cancel_tracked_codex_input(id);
        self.retire_async_questions(id);
        if let Some(access) = self.applied_access(Some(id)) {
            self.resume_access.insert(id.into(), access);
        }
        let t = self.transcripts.get_mut(id).expect("checked above");
        t.ready = false;
        t.verified = false;
        t.loading = false;
        t.active_turn = None;
        t.error = None;
        t.clear_cursors();
        t.before_resume.clear();
        self.ended_threads.insert(id.into());
        // A Read, Resume or History still in flight must not reopen the thread when its
        // reply lands after the End: a sibling keeps this scope's runtime up, so nothing
        // else would close it again. The Unsubscribe below follows them on the wire.
        self.pending.retain(|_, (_, p)| !p.loads_history_for(id));
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
        self.request(Call::Unsubscribe(id.into()), Pending::Unsubscribe)
    }

    fn cancel_tracked_codex_input(&mut self, thread: &str) {
        let tracked = self
            .drafts
            .get(&Some(thread.to_owned()))
            .is_some_and(|draft| {
                matches!(draft.delivery, InputDelivery::Waiting)
                    || matches!(draft.sent, Some(SentInput::Question(..)))
            });
        let submission = self.pending.iter().find_map(|(&seq, (_, pending))| {
            (matches!(pending, Pending::Access { thread: id, follow_up: Some(_) } if id == thread)
                || (tracked
                    && matches!(pending, Pending::Compose(op @ (Operation::Send(_) | Operation::Account(_)))
                        if op.thread() == Some(thread))))
            .then_some(seq)
        });
        if let Some(seq) = submission
            && let Some((_, pending)) = self.pending.remove(&seq)
        {
            // A late acceptance must not reactivate an ended session when other
            // threads keep this app-server alive.
            self.link.forget(seq);
            self.forget_delivery(&pending);
            self.failed(
                pending,
                "The session ended before Codex confirmed delivery.".into(),
            );
        }
    }
    /// Threads with a live process or subscription in this local store. A
    /// Claude process is one session; the blank draft process is not listed.
    pub fn live_threads(&self) -> Vec<String> {
        if self.remote().is_some() {
            return vec![];
        }
        if self.is_opencode() {
            return self.opencode_live();
        }
        if self.is_antigravity() {
            return self.antigravity_live();
        }
        if self.is_session_scoped() {
            return self.claude_live();
        }
        self.transcripts
            .iter()
            .filter(|(id, t)| {
                (t.ready || t.loading) && !t.native_live && !self.terminal_threads.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
    /// The thread belongs to a worker launch waiting for its first input.
    pub fn is_draft(&self, id: &str) -> bool {
        self.remote().is_none() && self.is_session_scoped() && self.claude_is_blank(id)
    }
    /// Whether this client can end the thread's live process (the `end` capability).
    pub fn can_end_session(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "end");
        }
        self.has_live_session(id)
    }
    /// Mark a thread as having no live process (the host seeds this for a route it reopened
    /// after reaping it), so a send to it resumes it.
    pub fn mark_ended(&mut self, id: &str) {
        if self.remote().is_none() {
            self.ended_threads.insert(id.into());
        }
    }
    /// Restore a thread the host knew before it reaped or replaced this route's runtime.
    /// The thread is ended (a send resumes it) even when discovery has not listed it:
    /// Codex gets a minimal row in this project and route, whose resume verifies identity
    /// with the server. `access` is the Claude mode the user had chosen.
    /// Remember a worker session's launch contract (from the host's persisted origin)
    /// unless the live store already knows the exact one it launched under.
    pub fn restore_worker_contract(
        &mut self,
        id: &str,
        contract: crate::claude_worker_contract::Contract,
    ) {
        self.worker_contracts.entry(id.into()).or_insert(contract);
    }
    /// Keep a pinned Claude worker on its exact model when it is resumed or forked.
    /// The host's validated exact ID replaces the picker value the launch passed, so
    /// a continuation cannot drift when that value later points at another model.
    pub fn restore_worker_model(&mut self, id: &str, model: &str) {
        if crate::claude_models::valid_model(model) {
            self.worker_models.insert(id.into(), model.to_owned());
        }
    }
    pub fn restore_ended(
        &mut self,
        id: &str,
        title: &str,
        updated_at: i64,
        access: Option<crate::runtime::Access>,
    ) {
        if self.remote().is_some() {
            return;
        }
        self.ended_threads.insert(id.into());
        if let Some(access) = access {
            self.resume_access.insert(id.into(), access);
        }
        if !self.is_session_scoped() && !self.is_antigravity() && self.catalog.get(id).is_none() {
            self.catalog.insert(crate::codex::history::ThreadRow {
                worker: false,
                parent_thread_id: None,
                agent_nickname: None,
                id: id.into(),
                cwd: self.profile.project.clone(),
                model_provider: self.profile.provider.clone(),
                model: None,
                name: (!title.trim().is_empty()).then(|| title.to_owned()),
                preview: String::new(),
                generated_title: None,
                updated_at,
                status: None,
                unread: false,
                activity_order: 0,
            });
            self.catalog_revision += 1;
            self.changed.mark(Changed::THREADS);
        }
    }
    /// The live process was ended and nothing has started it again. The row stays
    /// in the catalog; selecting it resumes the thread. A remote client reads the
    /// host's `ended` capability.
    pub fn is_ended(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "ended");
        }
        self.ended_threads.contains(id) && !self.has_live_session(id)
    }
    /// This thread has a live process or subscription to end.
    pub fn has_live_session(&self, id: &str) -> bool {
        if self.remote().is_some() {
            return false;
        }
        if self.is_opencode() {
            return self.opencode_has_live(id);
        }
        if self.is_antigravity() {
            return self.antigravity_has_live(id);
        }
        if self.is_session_scoped() {
            return self.claude_has_live(id);
        }
        self.transcripts.get(id).is_some_and(|t| {
            (t.ready || t.loading) && !t.native_live && !self.terminal_threads.contains(id)
        })
    }
    /// Something in this thread would be lost by ending it now.
    pub fn thread_busy(&self, id: &str) -> bool {
        self.transcript(id)
            .is_some_and(|t| t.active_turn().is_some())
            || self.sending(Some(id))
            || self.asks.iter().any(|a| a.thread.as_deref() == Some(id))
    }

    /// Peer messages wait for idle. Worker updates may also steer a running
    /// turn. Never answer a question, race Stop or overwrite a pending echo.
    pub fn can_submit_notice(&self, id: &str, peer: bool) -> bool {
        !self.claude_notice_pending(id)
            && !self.sending(Some(id))
            && !self.asks.iter().any(|a| a.thread.as_deref() == Some(id))
            && self.transcript(id).is_some_and(|t| {
                t.stop_requested.is_none()
                    && if t.active_turn().is_some() {
                        !peer && self.can_steer(id)
                    } else {
                        self.can_compose(Some(id))
                    }
            })
    }

    pub(super) fn compose_failed(&mut self, op: Operation, reason: String) {
        if let Operation::Send(s) = &op
            && let Some(id) = s.owner.as_deref()
            && let Some(t) = self.transcripts.get_mut(id)
            && let Some(text) = self
                .drafts
                .get(&s.owner)
                .and_then(|d| d.sent.as_ref())
                .and_then(SentInput::text)
            && t.pending_sources
                .back()
                .is_some_and(|(sent, _)| sent == text)
        {
            t.pending_sources.pop_back();
        }
        if let Operation::New(s) = &op
            && !s.routine
            && s.selection == self.selection
            && self.next_preset.is_none()
        {
            // A failed open leaves its input available for retry. Preserve the
            // mode chosen for that same draft, including an explicitly lower one.
            self.next_preset = s.opening_preset;
        }
        let owner = match op {
            Operation::New(s)
            | Operation::Account(s)
            | Operation::Send(s)
            | Operation::Inject(s) => {
                if let Some(d) = self.drafts.get_mut(&s.owner)
                    && let Some(sent) = d.sent.take()
                {
                    if let SentInput::Question(ask, _) = sent {
                        if self
                            .transcripts
                            .get(s.owner.as_deref().expect("question thread"))
                            .is_some_and(|t| t.verified && t.ready)
                        {
                            self.asks.push(*ask);
                            self.changed.mark(Changed::ASK);
                        }
                    } else if let SentInput::Draft(mut sent, mut images) = sent
                        && s.worker_notice.is_none()
                        && !s.routine
                    {
                        if matches!(d.delivery, InputDelivery::Waiting) {
                            // The replica keeps its submitted draft and receives the
                            // private result. Do not restore it to the shared host store
                            // or project a native error that may echo its content.
                            d.complete_delivery(Err(reason));
                            return;
                        }
                        images.append(&mut d.images);
                        d.images = images;
                        if !d.text.is_empty() {
                            if !sent.is_empty() {
                                sent.push('\n');
                            }
                            sent.push_str(&d.text);
                        }
                        d.text = sent;
                    }
                }
                s.owner
            }
            Operation::Stop(id) => {
                // A refused Stop leaves the turn running: when it completes it did so on
                // its own, and must not render as Stopped.
                if let Some(t) = self.transcripts.get_mut(&id) {
                    t.stop_requested = None;
                }
                Some(id)
            }
        };
        if let Some(t) = owner.and_then(|id| self.transcripts.get_mut(&id)) {
            t.error = Some(reason);
        } else {
            self.notice = Some(reason);
        }
        self.changed.mark(Changed::NOTICE);
    }
    pub(super) fn compose_reply(
        &mut self,
        op: Operation,
        reply: Reply,
        can_start_turn: impl FnOnce(&str) -> bool,
    ) -> io::Result<()> {
        match (op, reply) {
            (Operation::New(s), Reply::Opened(reply)) => self.first_send(s, *reply),
            (Operation::Inject(s), Reply::Acknowledged) => self.transmit(s),
            (Operation::Account(mut s), Reply::Account(account)) if account.chatgpt() => {
                let id = s.owner.as_deref().expect("opened thread");
                let t = &self.transcripts[id];
                // Re-evaluate the outbox against the new turn and its ownership.
                // Nothing was sent, so there is no refusal or uncertain send to back off.
                if let Some(notice) = s.worker_notice
                    && (s.expected_turn != t.active_turn
                        || t.stop_requested.is_some()
                        || self.asks.iter().any(|a| a.thread.as_deref() == Some(id)))
                {
                    self.drafts.get_mut(&s.owner).unwrap().sent = None;
                    self.worker_notice_receipts
                        .push(WorkerNoticeReceipt::Deferred(notice));
                    return Ok(());
                }
                // The message has never reached Codex. If its intended turn just
                // completed, the same input can start a follow-up on this session.
                if s.expected_turn.is_some()
                    && t.last_finished == s.expected_turn
                    && t.active_turn.is_none()
                    && s.command.is_none()
                    && s.worker_notice.is_none()
                    && matches!(self.drafts[&s.owner].sent, Some(SentInput::Draft(..)))
                    && self.ready_to_send_runtime(Some(id))
                {
                    if !can_start_turn(id) {
                        self.compose_failed(
                            Operation::Account(s),
                            "The next turn is reserved for the host move.".into(),
                        );
                        return Ok(());
                    }
                    s.expected_turn = None;
                    if let Some(preset) = self.queued_access.remove(id) {
                        // Keep the authorized input with the settings request, so
                        // the next turn inherits the mode after Codex accepts it.
                        let id = id.to_owned();
                        self.changed.transcript(&id);
                        return self.request_codex_access(&id, preset, Some(s));
                    }
                }
                self.transmit(s)
            }
            (Operation::Account(s), Reply::Account(_)) => {
                if let Some(id) = s.worker_notice {
                    self.worker_notice_receipts
                        .push(WorkerNoticeReceipt::Rejected(id));
                }
                self.state = Connection::SignInRequired;
                self.compose_failed(
                    Operation::Account(s),
                    "Sign in to ChatGPT before sending".into(),
                );
                Ok(())
            }
            (Operation::Send(s), reply) if s.command.is_some() => {
                let id = s.owner.as_deref().expect("command thread");
                let cmd = s.command.as_ref().unwrap();
                let notice = match (cmd, reply) {
                    (ThreadCommand::Goal(crate::slash::Goal::Clear), Reply::Cleared(v)) => {
                        if v.cleared {
                            "Goal cleared.".into()
                        } else {
                            "This session has no goal.".into()
                        }
                    }
                    (ThreadCommand::Goal(_), Reply::Goal(v)) => v.goal.map_or_else(
                        || "This session has no goal.".into(),
                        |g| format!("Goal ({}): {}", g.status, g.objective),
                    ),
                    (ThreadCommand::Tier(tier), Reply::Acknowledged) => {
                        self.transcripts.get_mut(id).unwrap().tier.clone_from(tier);
                        format!(
                            "Session speed set to {}.",
                            tier.as_deref().unwrap_or("default")
                        )
                    }
                    (ThreadCommand::Compact, Reply::Acknowledged) => {
                        "Codex started compacting the session.".into()
                    }
                    (ThreadCommand::Rename(name), Reply::Acknowledged) => {
                        if let Some(row) = self.catalog.get_mut(id) {
                            row.name = Some(name.clone());
                        }
                        format!("Session renamed to {name}.")
                    }
                    _ => {
                        self.compose_failed(
                            Operation::Send(s),
                            "Unexpected reply to thread command".into(),
                        );
                        return Ok(());
                    }
                };
                self.transcripts.get_mut(id).unwrap().command_notice = Some(notice);
                self.drafts.get_mut(&s.owner).unwrap().sent = None;
                Ok(())
            }
            (Operation::Send(s), Reply::Turn(turn)) if s.expected_turn.is_none() => {
                if let Some(id) = s.worker_notice {
                    self.worker_notice_receipts
                        .push(WorkerNoticeReceipt::Accepted(id));
                }
                let id = s.owner.as_deref().unwrap();
                if let Some(attachment) = s.memory_attachment {
                    self.remember_memory_attachment(id, attachment);
                }
                let t = self.transcripts.get_mut(id).unwrap();
                if turn.status == "inProgress" && t.last_finished.as_ref() != Some(&turn.id) {
                    t.active_turn = Some(turn.id);
                }
                let draft = self.drafts.get_mut(&s.owner).unwrap();
                draft.sent = None;
                draft.complete_delivery(Ok(()));
                Ok(())
            }
            (Operation::Send(s), Reply::Steered(turn))
                if s.expected_turn.as_ref() == Some(&turn) =>
            {
                if let Some(id) = s.worker_notice {
                    self.worker_notice_receipts
                        .push(WorkerNoticeReceipt::Accepted(id));
                }
                let draft = self.drafts.get_mut(&s.owner).unwrap();
                draft.sent = None;
                draft.complete_delivery(Ok(()));
                Ok(())
            }
            (Operation::Stop(_), Reply::Acknowledged) => Ok(()),
            (op, _) => {
                self.compose_failed(op, "Unexpected response to the turn request".into());
                Ok(())
            }
        }
    }
    fn first_send(&mut self, mut s: Submit, reply: ResumedThread) -> io::Result<()> {
        let id = reply.thread.id.clone();
        if let Some(o) = &s.options
            && self.profile.route.is_api()
        {
            self.authorized_models.insert(id.clone(), o.model.clone());
        }
        if let Err(e) = self.verify_opened(&id, &reply).and_then(|()| {
            if s.options
                .as_ref()
                .is_some_and(|wanted| wanted.model != reply.model)
            {
                Err(io::Error::other(
                    "The runtime opened a different model. Choose the intended billing route.",
                ))
            } else {
                Ok(())
            }
        }) {
            self.authorized_models.remove(&id);
            self.compose_failed(Operation::New(s), e.to_string());
            return Ok(());
        }
        if self.profile.route.is_api() {
            self.authorized_models
                .insert(id.clone(), reply.model.clone());
        }
        self.host_opened = Some(id.clone());
        let mut draft = self.drafts.remove(&None).unwrap_or_default();
        if !s.routine && self.selection == s.selection && self.selected.is_none() {
            self.selected = Some(id.clone());
            self.next_options = None;
        } else {
            // The composer moved on. Its text and images stay together with the new chat.
            let composer = self.drafts.entry(None).or_default();
            composer.text = std::mem::take(&mut draft.text);
            composer.images = std::mem::take(&mut draft.images);
        }
        let mut row = reply.thread;
        row.model = Some(reply.model.clone());
        row.updated_at = row.updated_at.max(super::catalog::now_secs());
        self.record_row(row);
        if s.command.is_none() {
            self.prompt_preview(&id, super::catalog::PromptSource::FirstTurn, || {
                draft
                    .sent
                    .as_ref()
                    .and_then(SentInput::text)
                    .and_then(crate::codex::history::first_line)
            });
        }
        if let Some(text) = draft.sent.as_ref().and_then(SentInput::text) {
            self.first_title_prompt(&id, text);
        }
        let t = self.transcripts.entry(id.clone()).or_default();
        t.model = Some(reply.model);
        t.tier = reply.service_tier;
        t.effort = reply.reasoning_effort;
        if let Some(o) = &s.options {
            t.send_options = true;
            t.effort = o.effort.clone();
            t.tier = o.tier.clone();
        }
        t.access = Some(reply.permissions.access);
        t.ceiling = reply.permissions.ceiling;
        t.verified = true;
        t.ready = true;
        s.owner = Some(id);
        self.drafts.insert(s.owner.clone(), draft);
        self.authorize_send(s)
    }
}

/// [`Draft::signature`] of a draft with this text and these images.
pub(super) fn signature(
    text: &str,
    images: &[crate::mentions::ImageInput],
) -> (String, Vec<Option<String>>) {
    let images = images
        .iter()
        .map(|i| match i {
            crate::mentions::ImageInput::File(p) => Some(p.to_string_lossy().into_owned()),
            crate::mentions::ImageInput::Clipboard(..)
            | crate::mentions::ImageInput::Document { .. } => None,
        })
        .collect();
    (text.trim().to_owned(), images)
}

use crate::mentions::{ComposerContext, QueuedPrompt};
impl Store {
    pub fn contexts(&self, owner: Option<&str>) -> &[ComposerContext] {
        self.drafts
            .get(&owner.map(str::to_owned))
            .map_or(&[], |d| &d.contexts)
    }
    pub fn contexts_mut(&mut self, owner: Option<&str>) -> &mut Vec<ComposerContext> {
        &mut self
            .drafts
            .entry(owner.map(str::to_owned))
            .or_default()
            .contexts
    }
    pub fn stash_entries(&self) -> crate::mentions::StashEntries {
        let mut entries = crate::mentions::StashEntries::default();
        for (owner, stack) in &self.stashes {
            entries.push(
                owner.clone(),
                stack
                    .iter()
                    .map(|d| (d.text.clone(), d.contexts.clone(), d.images.clone())),
            );
        }
        entries
    }
    pub(crate) fn restore_stashed(
        &mut self,
        owner: Option<String>,
        text: String,
        contexts: Vec<ComposerContext>,
        images: Vec<crate::mentions::ImageInput>,
    ) {
        self.stashes.entry(owner).or_default().push(Draft {
            text,
            contexts,
            images,
            ..Default::default()
        });
    }
    pub fn stash_labels(&self, owner: Option<&str>) -> Vec<String> {
        self.stashes
            .get(&owner.map(str::to_owned))
            .into_iter()
            .flatten()
            .map(|d| {
                d.text
                    .lines()
                    .next()
                    .map(|l| l.chars().take(24).collect())
                    .or_else(|| d.contexts.first().map(ComposerContext::label))
                    .unwrap_or_else(|| "Attachments".into())
            })
            .collect()
    }
    pub fn stash(&mut self, owner: Option<&str>, pick: Option<usize>) {
        if self.pending_input(owner) || self.holds_unconfirmed(owner) {
            self.post_notice("Check delivery before stashing this message.");
            return;
        }
        let key = owner.map(str::to_owned);
        if self.editing_prompt(owner).is_some() {
            self.editing = None;
        }
        let stack = self.stashes.entry(key.clone()).or_default();
        let restore = pick.is_some()
            || !self
                .drafts
                .get(&key)
                .is_some_and(Draft::has_unsent_or_pending);
        let saved = if restore {
            let i = pick.unwrap_or(stack.len().saturating_sub(1));
            if i >= stack.len() {
                return;
            }
            Some(stack.remove(i))
        } else {
            None
        };
        if let Some(draft) = self.drafts.remove(&key)
            && draft.has_unsent_or_pending()
        {
            stack.push(draft);
            stack.drain(..stack.len().saturating_sub(crate::mentions::MAX_STASH_DEPTH));
        }
        if let Some(saved) = saved {
            self.drafts.insert(key, saved);
        }
    }
    pub fn clear_stash(&mut self, owner: Option<&str>) {
        self.stashes.remove(&owner.map(str::to_owned));
    }
    pub fn queue_warning(&self, thread: &str) -> Option<&'static str> {
        let owner = Some(thread);
        if self
            .draft_images(owner)
            .iter()
            .any(|item| matches!(item, crate::mentions::ImageInput::Document { .. }))
            && !self.replica_can_attach_file(owner)
        {
            return Some("This conversation cannot receive file uploads.");
        }
        if let Some(warning) = self.image_model_warning(owner) {
            return Some(warning);
        }
        if self
            .draft_images(owner)
            .iter()
            .any(|item| !matches!(item, crate::mentions::ImageInput::Document { .. }))
            && !self.replica_can_attach_image(owner)
        {
            return Some("This conversation cannot receive images.");
        }
        None
    }
    pub fn queue_action(&self, thread: &str) -> Option<crate::actions::Action> {
        let d = self.drafts.get(&Some(thread.to_owned()))?;
        if self.queue_warning(thread).is_some()
            || !self.can_queue(thread)
            || !d.has_unsent_or_pending()
            || self.sending(Some(thread))
        {
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(crate::actions::Action::QueuePrompt(
            thread.to_owned(),
            QueuedPrompt {
                id: format!("{}-{}", std::process::id(), now.as_nanos()),
                created_at: now.as_secs(),
                text: d.text.clone(),
                contexts: d.contexts.clone(),
                attachments: d.images.clone(),
            },
        ))
    }
    pub fn change_queue(&mut self, action: crate::actions::Action) -> io::Result<()> {
        use crate::actions::Action::*;
        let invalid = || io::Error::other("That follow-up is no longer available.");
        match action {
            QueuePrompt(thread, p) => {
                if self
                    .transcript(&thread)
                    .and_then(|t| t.active_turn())
                    .is_none()
                {
                    return Err(io::Error::other(
                        "The turn has ended. Send your draft when ready.",
                    ));
                }
                if !p.valid() {
                    return Err(io::Error::other(
                        "Check the follow-up size, attachments and context.",
                    ));
                }
                let q = self.prompt_queues.entry(thread).or_default();
                if q.len() >= crate::mentions::MAX_QUEUE_DEPTH {
                    return Err(io::Error::other("Queue full. Remove a follow-up first."));
                }
                if q.iter().any(|item| item.id == p.id) {
                    return Err(invalid());
                }
                q.push(p);
            }
            EditQueuedPrompt(ref thread, ref id, _)
            | RemoveQueuedPrompt(ref thread, ref id)
            | ReorderQueuedPrompt(ref thread, ref id, _) => {
                let q = self.prompt_queues.get_mut(thread).ok_or_else(invalid)?;
                let at = q.iter().position(|p| p.id == *id).ok_or_else(invalid)?;
                match action {
                    EditQueuedPrompt(_, _, text) if q[at].valid_text(&text) => q[at].text = text,
                    ReorderQueuedPrompt(_, _, to) if to < q.len() => {
                        let item = q.remove(at);
                        q.insert(to, item);
                    }
                    RemoveQueuedPrompt(..) => {
                        q.remove(at);
                        if q.is_empty() {
                            self.prompt_queues.remove(thread);
                        }
                    }
                    _ => return Err(invalid()),
                }
            }
            _ => return Err(invalid()),
        }
        self.changed.mark(Changed::NOTICE);
        Ok(())
    }
    pub fn settled_cleanly(&self, thread: &str, turn: &str) -> bool {
        self.transcript(thread).is_some_and(|t| {
            t.active_turn().is_none()
                && t.error().is_none()
                && t.last_result.as_ref().is_some_and(|r| {
                    r.turn == turn && r.outcome == crate::host_protocol::SessionOutcome::Completed
                })
        }) && !self
            .asks()
            .iter()
            .any(|a| a.thread.as_deref().is_none_or(|t| t == thread))
    }
    pub fn references<'a>(
        &self,
        owner: Option<&str>,
        query: &str,
        hosts: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, &'static str)> {
        let query = query.to_lowercase();
        let mut rows = vec![];
        let mut add = |kind: &str, badge, value: &str| {
            let token = format!("{kind}:{value}");
            if rows.len() < 24 && token.to_lowercase().contains(&query) {
                rows.push((token, badge));
            }
        };
        add("host", "HOST", "current");
        for name in hosts {
            add("host", "HOST", name);
        }
        let mut models: Vec<_> = self.command_caps(owner).models.keys().cloned().collect();
        let current = self.options(owner).model;
        if !current.is_empty() {
            models.push(current);
        }
        models.sort();
        models.dedup();
        for model in models {
            add("model", "MODEL", &model);
        }
        for thread in self.threads() {
            if rows.len() >= 24 {
                break;
            }
            if query.is_empty()
                || "session".starts_with(&query)
                || thread.id.to_lowercase().contains(&query)
                || thread.title().to_lowercase().contains(&query)
            {
                rows.push((
                    format!(
                        "session:{} ({})",
                        thread.id,
                        thread
                            .title()
                            .replace(['\r', '\n'], " ")
                            .chars()
                            .take(48)
                            .collect::<String>()
                    ),
                    "THREAD",
                ));
            }
        }
        rows
    }
}

use crate::mentions::{ComposerTool, ToolRow};
impl Store {
    pub fn composer_layer_open(&self, owner: Option<&str>) -> bool {
        self.preview_context.is_some() || self.show_stash || self.editing_prompt(owner).is_some()
    }
    pub fn dismiss_composer_layer(&mut self, owner: Option<&str>) -> bool {
        if self.preview_context.take().is_some() || std::mem::take(&mut self.show_stash) {
            return true;
        }
        if self.editing_prompt(owner).is_some() {
            self.use_tool(owner, ComposerTool::Cancel);
            return true;
        }
        false
    }
    pub fn reset_composer_layers(&mut self) {
        self.preview_context = None;
        self.show_stash = false;
        self.editing = None;
    }
    pub fn editing_prompt(&self, owner: Option<&str>) -> Option<&str> {
        let id = self.editing.as_deref()?;
        self.prompt_queues
            .get(owner?)?
            .iter()
            .any(|p| p.id == id)
            .then_some(id)
    }
    pub fn tools(&self, owner: Option<&str>, mobile: bool) -> Vec<ToolRow> {
        use crate::actions::Action::*;
        use ComposerTool::*;
        let mut rows = Vec::new();
        if let Some(thread) = owner
            && let Some(q) = self.prompt_queues.get(thread)
        {
            for (i, p) in q.iter().enumerate() {
                let mut actions = vec![];
                let id = p.id.clone();
                if self.editing.as_ref() == Some(&id) {
                    actions.push(("Save".into(), Save(id.clone())));
                    actions.push(("Cancel".into(), Cancel));
                } else {
                    actions.push(("Edit".into(), Edit(id.clone())));
                }
                if i > 0 {
                    actions.push((
                        "Up".into(),
                        Queue(Box::new(ReorderQueuedPrompt(
                            thread.into(),
                            id.clone(),
                            i - 1,
                        ))),
                    ));
                }
                if i + 1 < q.len() {
                    actions.push((
                        "Down".into(),
                        Queue(Box::new(ReorderQueuedPrompt(
                            thread.into(),
                            id.clone(),
                            i + 1,
                        ))),
                    ));
                }
                actions.push((
                    if self.can_steer(thread) {
                        "Steer now"
                    } else {
                        "Send now"
                    }
                    .into(),
                    Queue(Box::new(PromoteQueuedPrompt(thread.into(), id.clone()))),
                ));
                actions.push((
                    "Remove".into(),
                    Queue(Box::new(RemoveQueuedPrompt(thread.into(), id))),
                ));
                rows.push(ToolRow {
                    expanded: false,
                    preview: Some(format!(
                        "#{}  {}",
                        i + 1,
                        self.remote()
                            .and_then(|r| r.detail["prompt_queue"][thread].get(i))
                            .and_then(|item| item["preview"].as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| p.preview())
                    )),
                    actions,
                });
            }
        }
        let mut actions = vec![];
        for (i, c) in self.contexts(owner).iter().enumerate() {
            let mut label = c.label();
            if let Some((end, _)) = label.char_indices().nth(38) {
                let end = if matches!(c, ComposerContext::SideChatAnswer { .. }) {
                    label[..end]
                        .rfind(' ')
                        .filter(|&n| n > "Side chat · ".len())
                        .unwrap_or(end)
                } else {
                    end
                };
                label.truncate(end);
                label.push('…');
            }
            actions.push((label, Preview(i)));
            actions.push(("x".into(), Remove(i)));
            if self.preview_context == Some(i) {
                let mut preview = c.excerpt().to_string();
                let mut controls = vec![];
                if matches!(c, ComposerContext::SideChatAnswer { .. }) {
                    controls.push((
                        if self.draft(owner).is_empty() {
                            "Edit answer in draft"
                        } else {
                            "Replace answer with draft"
                        }
                        .into(),
                        EditAnswer(i),
                    ));
                }
                if let ComposerContext::FileRange { note, .. }
                | ComposerContext::DiffRange { note, .. } = c
                {
                    if let Some(note) = note {
                        preview.push_str(&format!(" · {note}"));
                    }
                    controls.push(("Use draft as note".into(), Note(i)));
                }
                rows.push(ToolRow {
                    expanded: true,
                    preview: Some(preview),
                    actions: {
                        controls.push(("Close".into(), Preview(i)));
                        controls
                    },
                });
            }
        }
        let labels = self.stash_labels(owner);
        if mobile
            && (!self.draft(owner).is_empty()
                || !self.contexts(owner).is_empty()
                || !self.draft_images(owner).is_empty())
        {
            actions.push(("Stash".into(), Stash));
        }
        if !labels.is_empty() {
            actions.push((
                format!(
                    "{} ({})",
                    if mobile { "Restore" } else { "Stash" },
                    labels.len()
                ),
                ShowStash,
            ));
            if self.show_stash {
                for (i, l) in labels.iter().enumerate().rev() {
                    actions.push((l.clone(), Restore(i)));
                }
                actions.push(("Clear".into(), Clear));
                actions.push(("Close".into(), ShowStash));
            }
        }
        if !actions.is_empty() {
            rows.push(ToolRow {
                expanded: false,
                preview: None,
                actions,
            });
        }
        rows
    }
    pub fn use_tool(
        &mut self,
        owner: Option<&str>,
        tool: ComposerTool,
    ) -> Option<crate::actions::Action> {
        use ComposerTool::*;
        match tool {
            Stash => self.stash(owner, None),
            ShowStash => self.show_stash = !self.show_stash,
            Restore(i) => {
                self.stash(owner, Some(i));
                self.show_stash = false;
            }
            Clear => {
                self.clear_stash(owner);
                self.show_stash = false;
            }
            Preview(i) => self.preview_context = (self.preview_context != Some(i)).then_some(i),
            Remove(i) => {
                if i < self.contexts(owner).len() {
                    self.contexts_mut(owner).remove(i);
                }
                self.preview_context = None;
            }
            EditAnswer(i) => {
                let draft = self.draft(owner).to_owned();
                if let Some(ComposerContext::SideChatAnswer { excerpt, .. }) =
                    self.contexts_mut(owner).get_mut(i)
                {
                    if draft.is_empty() {
                        let text = excerpt.clone();
                        self.edit(owner, text)
                    } else {
                        *excerpt = draft;
                        self.edit(owner, String::new());
                        self.preview_context = None
                    }
                }
            }
            Note(i) => {
                let text = self.draft(owner).to_owned();
                if let Some(note) = self.contexts_mut(owner).get_mut(i)?.note_mut() {
                    *note = (!text.is_empty()).then_some(text);
                    self.edit(owner, String::new());
                }
            }
            Edit(id) => {
                if self.pending_input(owner) || self.holds_unconfirmed(owner) {
                    self.post_notice("Check delivery before editing this follow-up.");
                    return None;
                }
                let text = self
                    .prompt_queues
                    .get(owner?)?
                    .iter()
                    .find(|p| p.id == id)?
                    .text
                    .clone();
                if self
                    .drafts
                    .get(&owner.map(str::to_owned))
                    .is_some_and(Draft::has_unsent_or_pending)
                {
                    self.stash(owner, None);
                }
                self.edit(owner, text);
                self.editing = Some(id);
            }
            Cancel => {
                if self.editing_prompt(owner).is_some() {
                    self.editing = None;
                    self.edit(owner, String::new());
                }
            }
            Save(id) => {
                let text = self.draft(owner).to_owned();
                if self.editing_prompt(owner) == Some(&id) {
                    self.editing = None;
                    return Some(crate::actions::Action::EditQueuedPrompt(
                        owner?.into(),
                        id,
                        text,
                    ));
                }
            }
            Queue(action) => return Some(*action),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::frame::{Frame, RequestId, RpcError};
    use crate::links::codex::{Launch, Link, LinkEvent};
    use crate::mentions::ImageInput;
    use crate::store::Profile;

    #[test]
    fn side_answer_is_an_editable_attributed_draft_only() {
        use crate::mentions::ComposerTool;
        let mut s = ready();
        let owner = Some("parent");
        let answer = crate::side_chat::SideChatMessage {
            assistant: true,
            route: crate::runtime::Route::CODEX_SUBSCRIPTION,
            model: Some("review-model".into()),
            text: "answer".into(),
        };
        s.contexts_mut(owner).push(answer.chip());
        s.use_tool(owner, ComposerTool::EditAnswer(0));
        assert_eq!(s.draft(owner), "answer");
        s.edit(owner, "excerpt".into());
        s.use_tool(owner, ComposerTool::EditAnswer(0));
        let text = crate::mentions::attributed(s.draft(owner), s.contexts(owner));
        assert!(text.contains("review-model") && text.contains("excerpt"));
        assert!(s.draft(owner).is_empty());
        assert!(!s.has_pending_turn());
        s.use_tool(owner, ComposerTool::Remove(0));
        assert!(s.contexts(owner).is_empty());
    }
    fn ready() -> Store {
        let directory = std::env::temp_dir();
        let link = Link::spawn(
            Launch {
                executable: "/bin/cat".into(),
                arguments: vec![],
                directory: directory.clone(),
                path: "/usr/bin:/bin".into(),
            },
            |_| {},
        )
        .unwrap();
        let mut store = Store::open(
            Profile {
                project: directory,
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.state = Connection::Ready;
        store
    }

    #[test]
    fn queue_bounds_apply_before_insertion_and_edit() {
        use crate::{actions::Action::*, mentions::*};
        let mut s = ready();
        let thread = "t".to_owned();
        s.transcripts.entry(thread.clone()).or_default().active_turn = Some("turn".into());
        let context = |n| ComposerContext::MessageQuote {
            role: "user".into(),
            excerpt: "a".repeat(n),
        };
        let p = QueuedPrompt {
            id: "id".into(),
            text: "hello".into(),
            ..Default::default()
        };
        for bad in [
            QueuedPrompt {
                text: "x".repeat(128 * 1024 + 1),
                ..p.clone()
            },
            QueuedPrompt {
                id: "x".repeat(129),
                ..p.clone()
            },
            QueuedPrompt {
                contexts: vec![context(1); 17],
                ..p.clone()
            },
            QueuedPrompt {
                contexts: vec![context(128 * 1024)],
                ..p.clone()
            },
            QueuedPrompt {
                attachments: vec![
                    ImageInput::Document {
                        name: "a.txt".into(),
                        data: "AAAA".into()
                    };
                    MAX_UPLOAD_FILES + 1
                ],
                ..p.clone()
            },
        ] {
            assert!(s.change_queue(QueuePrompt(thread.clone(), bad)).is_err());
        }
        for i in 0..MAX_QUEUE_DEPTH {
            s.change_queue(QueuePrompt(
                thread.clone(),
                QueuedPrompt {
                    id: i.to_string(),
                    contexts: vec![context(10)],
                    ..p.clone()
                },
            ))
            .unwrap();
        }
        assert!(s.change_queue(QueuePrompt(thread.clone(), p)).is_err());
        for n in [128 * 1024, 128 * 1024 + 1] {
            assert!(
                s.change_queue(EditQueuedPrompt(thread.clone(), "0".into(), "x".repeat(n)))
                    .is_err()
            );
        }
        assert_eq!(s.prompt_queues[&thread][0].text, "hello");
    }

    #[test]
    fn queue_order_edits_and_clean_settlement() {
        use crate::actions::Action::*;
        let mut s = ready();
        let thread = "t".to_string();
        s.transcripts.entry(thread.clone()).or_default().active_turn = Some("turn".into());
        for id in ["one", "two"] {
            s.change_queue(QueuePrompt(
                thread.clone(),
                QueuedPrompt {
                    id: id.into(),
                    text: id.into(),
                    ..Default::default()
                },
            ))
            .unwrap();
        }
        s.change_queue(EditQueuedPrompt(
            thread.clone(),
            "two".into(),
            "updated".into(),
        ))
        .unwrap();
        s.change_queue(ReorderQueuedPrompt(thread.clone(), "two".into(), 0))
            .unwrap();
        assert_eq!(s.prompt_queues[&thread][0].text, "updated");
        assert!(!s.settled_cleanly(&thread, "turn"));
        for (failed, stopped) in [(true, false), (false, true), (false, false)] {
            let t = s.transcripts.get_mut(&thread).unwrap();
            t.active_turn = None;
            t.last_result = None;
            t.record_result("turn", failed, stopped);
            assert_eq!(s.settled_cleanly(&thread, "turn"), !failed && !stopped);
            assert!(!s.settled_cleanly(&thread, "other"));
        }
        s.change_queue(RemoveQueuedPrompt(thread.clone(), "two".into()))
            .unwrap();
        assert_eq!(s.prompt_queues[&thread][0].id, "one");
    }
    #[test]
    fn stash_round_trips_text_and_evidence_without_crossing_threads() {
        let mut s = ready();
        let id = Some("owner");
        s.edit(id, "inspect".into());
        s.contexts_mut(id).push(ComposerContext::MessageQuote {
            role: "User".into(),
            excerpt: "help".into(),
        });
        s.stash(id, None);
        assert_eq!(s.draft(id), "");
        assert!(s.contexts(id).is_empty());
        assert!(s.stash_labels(None).is_empty());
        assert!(s.unsent_drafts().is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stash.json");
        let scope = crate::host_protocol::Scope {
            project: "/p".into(),
            route: s.profile().route.clone(),
        };
        let mut stash = crate::mentions::PromptStash::default();
        stash.set_identity("host");
        stash.replace(&scope, s.stash_entries());
        stash.save(&path).unwrap();
        let mut s = ready();
        crate::mentions::PromptStash::load(&path, "other")
            .unwrap()
            .restore(&scope, &mut s);
        assert!(s.stash_labels(id).is_empty());
        crate::mentions::PromptStash::load(&path, "host")
            .unwrap()
            .restore(&scope, &mut s);
        s.stash(id, None);
        assert_eq!(s.draft(id), "inspect");
        assert_eq!(s.contexts(id)[0].excerpt(), "help");
        assert!(s.unsent_drafts()[0].1.contains("### Quote · User"));
    }
    #[test]
    fn a_mode_chosen_while_running_applies_before_the_next_turn() {
        use crate::codex::activity::{Activity, Change};
        use crate::modes::Level;
        use crate::runtime::Access;
        let mut store = ready();
        let id = "current".to_owned();
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("running".into());
        t.access = Some(Access::ReadOnly);
        t.ceiling = Some(Level::Read);

        assert!(store.can_queue_access(&id));
        store.set_access(&id, Access::Yolo).unwrap();
        assert_eq!(store.queued_access(&id), Some(Access::Yolo));
        assert_eq!(store.applied_access(Some(&id)), Some(Access::ReadOnly));
        assert_eq!(store.applied_ceiling(Some(&id)), Some(Level::Read));
        assert!(
            store
                .pending
                .values()
                .all(|(_, p)| !matches!(p, Pending::Access { .. }))
        );
        store.set_access(&id, Access::ReadOnly).unwrap();
        assert_eq!(store.queued_access(&id), None);
        store.set_access(&id, Access::Yolo).unwrap();

        store.apply(LinkEvent::Frame(Frame::Activity(Activity {
            thread: id.clone(),
            turn: "running".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: true,
            },
        })));
        assert_eq!(store.queued_access(&id), None);
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Access { thread, .. } if thread == &id))
        );
        assert!(!store.can_send(Some(&id)));
        assert_eq!(store.applied_ceiling(Some(&id)), Some(Level::Read));
    }

    #[test]
    fn a_pending_question_pauses_the_queue_even_with_a_completed_result() {
        let mut store = ready();
        store.profile.route = Route::codex_api("fixture".into());
        let t = store.transcripts.entry("chat".into()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn".into());
        let frame = serde_json::json!({"method":"item/completed","params":{
            "threadId":"chat","turnId":"turn","item":{"id":"call-1","type":"agentMessage",
            "phase":"final_answer","delivery":"async","text":"Which file?","questions":[
                {"title":"Which file?","options":["Photo","PDF"]}]}
        }});
        store.apply(LinkEvent::Frame(
            Frame::decode(&serde_json::to_vec(&frame).unwrap(), |_| None).unwrap(),
        ));
        assert_eq!(store.asks().len(), 1);
        let t = store.transcripts.get_mut("chat").unwrap();
        t.active_turn = None;
        t.record_result("turn", false, false);
        assert!(!store.settled_cleanly("chat", "turn"));
        store.asks.clear();
        assert!(store.settled_cleanly("chat", "turn"));
    }

    #[test]
    fn live_async_question_alerts_once_and_its_answer_keeps_the_draft() {
        use crate::host_protocol::{Change, NotificationKind, Scope};

        let mut store = ready();
        store.profile.route = Route::codex_api("fixture".into());
        let scope = Scope {
            project: store.profile.project.clone(),
            route: store.profile.route.clone(),
        };
        let thread = "chat";
        let t = store.transcripts.entry(thread.into()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn".into());
        let mut state = store.host_snapshot(&scope);
        let message = |event: &str, delivery: &str| {
            let params = serde_json::json!({
                "threadId":thread,"turnId":"turn","item":{"id":"call-1","type":"agentMessage",
                "phase":"final_answer","delivery":delivery,"text":"Which file?","questions":[
                    {"title":"Which file?","options":["Photo","PDF"]},{"title":"Any detail?"}
                ]}
            });
            let bytes =
                serde_json::to_vec(&serde_json::json!({"method":event,"params":params})).unwrap();
            LinkEvent::Frame(Frame::decode(&bytes, |_| None).unwrap())
        };
        store.apply(message("item/started", "async"));
        store.apply(message("item/completed", "ordinary"));
        assert!(store.asks().is_empty());
        store.apply(message("item/completed", "async"));
        store.apply(message("item/completed", "async"));
        let changes = store.host_project(&scope, &store.changed, &mut state);
        assert!(
            changes
                .iter()
                .any(|change| matches!(change, Change::Notification {
            event: NotificationKind::Question, detail, ..
        } if detail == "Which file?"))
        );
        assert_eq!(state.asks.len(), 1);
        let form = &state.asks[0];
        assert_eq!(form.questions[0].options.as_ref().unwrap()[1].label, "PDF");
        assert!(form.questions.iter().all(|q| q.is_other));
        let id = form.id.clone();
        store.edit(Some(thread), "another task".into());
        store.attach_image(Some(thread), ImageInput::File("unrelated.png".into()));
        assert!(store.answer_questions(&id, &["PDF".into()]).is_err());
        let values = ["PDF".into(), "Also include my notes".into()];
        store.answer_questions(&id, &values).unwrap();
        assert!(store.asks.is_empty());
        let draft = &store.drafts[&Some(thread.into())];
        assert_eq!(
            draft.sent.as_ref().unwrap().text(),
            Some("> Which file?\n\nPDF\n\n> Any detail?\n\nAlso include my notes")
        );
        assert_eq!(store.draft(Some(thread)), "another task");
        assert_eq!(store.draft_images(Some(thread)).len(), 1);
        assert!(store.answer_questions(&id, &values).is_err());

        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Err(RpcError {
                invalid_reply: false,
                code: -1,
                message: "refused".into(),
                data: None,
            }),
        }));
        assert_eq!(store.asks[0].id, id, "a refused answer is retryable");
        store.answer_questions(&id, &values).unwrap();
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Ok(Reply::Steered("turn".into())),
        }));
        store.apply(message("item/completed", "async"));
        assert!(
            store.asks.is_empty(),
            "an answered form must stay closed on redelivery"
        );
        assert_eq!(store.draft(Some(thread)), "another task");
        assert_eq!(store.draft_images(Some(thread)).len(), 1);
    }

    #[test]
    fn ending_a_ready_codex_thread_unsubscribes_and_marks_it_not_ready() {
        let mut store = ready();
        let id = "thread-ready".to_owned();
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn-1".into());
        assert!(store.can_end_session(&id));
        store.end_session(&id).unwrap();
        let t = store.transcripts.get(&id).unwrap();
        assert!(!t.ready && !t.verified && !t.loading);
        assert!(t.active_turn().is_none(), "an ended turn is not running");
        assert!(
            store
                .pending
                .values()
                .any(|(_, pending)| matches!(pending, Pending::Unsubscribe)),
            "the host must receive the unsubscribe"
        );
        assert!(store.is_ended(&id));
        assert!(!store.can_end_session(&id));
        assert!(store.end_session(&id).is_err());
    }

    /// Codex opens a new thread with `thread/start`'s model: the draft's choice, else
    /// the saved start model while Codex still lists it, else none (Codex's own default).
    /// A worker, handoff or routine launch never takes the saved model.
    #[test]
    fn a_new_codex_thread_starts_on_the_model_chosen_before_its_first_message() {
        use crate::runtime::Runtime;
        use crate::store::routes_thread::Choice;
        #[derive(Clone, Copy, Default)]
        struct Draft<'a> {
            choose: Option<&'a str>,
            effort: Option<&'a str>,
            saved: Option<&'a str>,
            automated: bool,
        }
        let started_with = |draft: Draft| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(crate::start_models::FILE);
            crate::start_models::write_at(&file, Runtime::Codex, draft.saved).unwrap();
            let mut store = ready();
            store.set_start_models_file(Some(file));
            let mut caps = crate::slash::Capabilities::default();
            for model in [
                serde_json::json!({"id":"fixture/default","isDefault":true,
                    "supportedReasoningEfforts":[{"reasoningEffort":"medium"}]}),
                serde_json::json!({"id":"fixture/other","defaultReasoningEffort":"high",
                    "supportedReasoningEfforts":[{"reasoningEffort":"high"},{"reasoningEffort":"low"}]}),
            ] {
                caps.add_model(serde_json::from_value(model).unwrap());
            }
            store.install_command_schema(caps).unwrap();
            store.commands.loading = false;
            if let Some(model) = draft.choose {
                store.choose(None, Choice::Model(model.into())).unwrap();
            }
            if let Some(effort) = draft.effort {
                store.choose(None, Choice::Effort(effort.into())).unwrap();
            }
            store.set_automated_launch(draft.automated);
            let shown = store.options(None).model;
            store.edit(None, "hello".into());
            store.submit(None).unwrap();
            let launched = store.pending.values().find_map(|(_, p)| match p {
                Pending::Compose(Operation::New(s)) => Some(s.options.clone()),
                _ => None,
            });
            (shown, launched.expect("a new thread was requested"))
        };
        let (shown, launched) = started_with(Draft::default());
        assert_eq!(shown, "fixture/default");
        assert_eq!(
            launched, None,
            "nothing chosen launches Codex's own default"
        );

        let (shown, launched) = started_with(Draft {
            choose: Some("fixture/other"),
            ..Draft::default()
        });
        assert_eq!(shown, "fixture/other");
        let launched = launched.unwrap();
        assert_eq!(launched.model, "fixture/other");
        assert_eq!(launched.effort.as_deref(), Some("high"));

        let saved = Draft {
            saved: Some("fixture/other"),
            ..Draft::default()
        };
        let (shown, launched) = started_with(saved);
        assert_eq!(shown, "fixture/other");
        assert_eq!(launched.unwrap().model, "fixture/other");

        // Choosing only an effort keeps the saved model it applies to.
        let (shown, launched) = started_with(Draft {
            effort: Some("low"),
            ..saved
        });
        assert_eq!(shown, "fixture/other");
        let launched = launched.unwrap();
        assert_eq!(launched.model, "fixture/other");
        assert_eq!(launched.effort.as_deref(), Some("low"));

        // A worker, handoff or routine launched without a model of its own starts as
        // stock Codex does, whatever the person saved for their own conversations.
        let (_, launched) = started_with(Draft {
            automated: true,
            ..saved
        });
        assert_eq!(launched, None);

        // A saved model Codex no longer lists is not launched.
        let (shown, launched) = started_with(Draft {
            saved: Some("fixture/retired"),
            ..Draft::default()
        });
        assert_eq!(shown, "fixture/default");
        assert_eq!(launched, None);

        // Choosing the model Codex marks as its default clears the saved one.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(crate::start_models::FILE);
        crate::start_models::write_at(&file, Runtime::Codex, Some("fixture/other")).unwrap();
        let mut store = ready();
        store.set_start_models_file(Some(file.clone()));
        let mut caps = crate::slash::Capabilities::default();
        caps.add_model(
            serde_json::from_value(serde_json::json!({"id":"fixture/default","isDefault":true}))
                .unwrap(),
        );
        store.install_command_schema(caps).unwrap();
        store.remember_start_model("fixture/default").unwrap();
        assert_eq!(crate::start_models::read_at(&file, Runtime::Codex), None);
    }

    /// Codex saves a draft model chosen with the picker or `/model` from the palette,
    /// a client or the composer; `/model default` names Codex's default and clears it.
    #[test]
    fn every_codex_draft_model_path_saves_the_start_model() {
        crate::store::routes_thread::draft_model_paths::every_path_saves_and_clears_the_start_model(
            |_| {
                let mut store = ready();
                let mut caps = crate::slash::Capabilities::default();
                for id in ["fixture/default", "fixture/other"] {
                    caps.add_model(
                        serde_json::from_value(
                            serde_json::json!({"id":id,"isDefault":id == "fixture/default"}),
                        )
                        .unwrap(),
                    );
                }
                store.install_command_schema(caps).unwrap();
                store.commands.loading = false;
                store
            },
            crate::runtime::Runtime::Codex,
            "fixture/other",
            "fixture/retired",
        );
    }

    /// A store nobody gave a start-models file, as in every test outside this crate,
    /// neither reads nor writes one: a person's saved models cannot change its results.
    #[test]
    fn a_store_without_a_start_models_file_keeps_no_saved_model() {
        let mut store = ready();
        let mut caps = crate::slash::Capabilities::default();
        for id in ["fixture/default", "fixture/other"] {
            caps.add_model(
                serde_json::from_value(
                    serde_json::json!({"id":id,"isDefault":id == "fixture/default"}),
                )
                .unwrap(),
            );
        }
        store.install_command_schema(caps).unwrap();
        assert_eq!(store.start_models, None);
        store.remember_start_model("fixture/other").unwrap();
        assert_eq!(store.draft_launch_options(), None);
        assert_eq!(store.options(None).model, "fixture/default");
    }

    #[test]
    fn text_only_model_preserves_image_for_the_next_choice() {
        let mut store = ready();
        let mut caps = crate::slash::Capabilities::default();
        caps.add_model(
            serde_json::from_value(serde_json::json!({
                "id":"fixture/plain","isDefault":true,"inputModalities":["text"]
            }))
            .unwrap(),
        );
        store.install_command_schema(caps).unwrap();
        store.attach_image(None, ImageInput::File("/tmp/art.png".into()));
        let error = store.submit(None).unwrap_err();
        assert!(error.to_string().contains("accepts text only"));
        assert_eq!(store.draft_images(None)[0].label(), "art.png");
        assert!(!store.sending(None));
    }

    #[test]
    fn new_chat_images_stay_with_its_text_when_the_thread_opens_elsewhere() {
        assert_draft_stays_in_composer(false);
    }

    #[test]
    fn opening_a_routine_does_not_select_it_or_move_the_new_chat_draft() {
        assert_draft_stays_in_composer(true);
    }

    fn assert_draft_stays_in_composer(routine: bool) {
        let mut store = ready();
        let project = store.profile.project.clone();
        let submit = Submit {
            opening_preset: None,
            options: None,
            owner: None,
            expected_turn: None,
            selection: store.selection,
            routine,
            command: None,
            inject: vec![],
            context: None,
            memory_attachment: None,
            worker_notice: None,
        };
        // While the thread opens, the new-chat composer gets text and an image; the operator
        // then selects another thread, so the opened thread must not take either.
        store.edit(None, "typed while pending".into());
        store.attach_image(None, ImageInput::File("/tmp/next.png".into()));
        if !routine {
            store.selection += 1;
        }
        let reply: ResumedThread = serde_json::from_value(serde_json::json!({
            "thread": {"id":"new-thread","cwd":project,"modelProvider":"openai"},
            "modelProvider":"openai",
            "model":"fixture/model",
            "serviceTier":null,
            "reasoningEffort":null,
            "initialTurnsPage":null
        }))
        .unwrap();
        store.first_send(submit, reply).unwrap();
        assert!(store.selected().is_none());
        assert_eq!(store.draft(None), "typed while pending");
        assert_eq!(
            store
                .draft_images(None)
                .iter()
                .map(ImageInput::label)
                .collect::<Vec<_>>(),
            ["next.png"]
        );
        assert_eq!(store.draft(Some("new-thread")), "");
        assert!(store.draft_images(Some("new-thread")).is_empty());
    }

    #[test]
    fn worker_notice_rejection_and_user_edits_are_independent() {
        let mut store = ready();
        let owner = "parent";
        store.profile.route = Route::codex_api("fixture".into());
        let t = store.transcripts.entry(owner.into()).or_default();
        t.ready = true;
        t.verified = true;
        for invalid_reply in [false, true] {
            store
                .dispatch_as(
                    crate::actions::Action::SendText(Some(owner.into()), "worker update".into()),
                    crate::surface::Sender::WorkerNotice { id: 42 },
                )
                .unwrap();
            store.edit(Some(owner), "my draft".into());
            store.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(store.seq),
                result: Err(RpcError {
                    invalid_reply,
                    code: -32603,
                    message: "refused".into(),
                    data: None,
                }),
            }));
            assert_eq!(store.draft(Some(owner)), "my draft");
            store.edit(Some(owner), String::new());
            let receipts = store.take_worker_notice_receipts();
            if invalid_reply {
                assert!(receipts.is_empty());
            } else {
                assert_eq!(receipts, [WorkerNoticeReceipt::Rejected(42)]);
            }
        }
    }

    #[test]
    fn image_only_failure_restores_sent_files_before_edits_made_in_flight() {
        let mut store = ready();
        store.attach_image(None, ImageInput::File("/tmp/first.png".into()));
        store.submit(None).unwrap();
        assert!(store.draft_images(None).is_empty());
        store.edit(None, "in flight".into());
        store.attach_image(None, ImageInput::File("/tmp/second.png".into()));
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Err(RpcError {
                invalid_reply: false,
                code: -1,
                message: "fixture".into(),
                data: None,
            }),
        }));
        assert_eq!(store.draft(None), "in flight");
        assert_eq!(
            store
                .draft_images(None)
                .iter()
                .map(ImageInput::label)
                .collect::<Vec<_>>(),
            ["first.png", "second.png"]
        );
        store.remove_image(None, 0);
        assert_eq!(store.draft_images(None)[0].label(), "second.png");
        assert!(store.draft_images(Some("another-thread")).is_empty());
    }

    #[test]
    fn a_tracked_codex_input_reports_the_native_outcome_once() {
        use crate::codex::reply::TurnStatus;
        let mut store = ready();
        let owner = "existing";
        store.profile.route = Route::codex_api("fixture".into());
        let thread = store.transcripts.entry(owner.into()).or_default();
        thread.ready = true;
        thread.verified = true;
        for expected in [Err("native rejected the send".to_owned()), Ok(())] {
            store
                .send_client_message(Some(owner.into()), "my review draft".into(), vec![])
                .unwrap();
            assert!(store.track_codex_input(owner));
            assert_eq!(store.take_codex_input_delivery(owner), None);
            let result = match &expected {
                Ok(()) => Ok(Reply::Turn(TurnStatus {
                    id: "turn".into(),
                    status: "inProgress".into(),
                })),
                Err(message) => Err(RpcError {
                    invalid_reply: false,
                    code: -32603,
                    message: message.clone(),
                    data: None,
                }),
            };
            store.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(store.seq),
                result,
            }));
            assert!(store.draft(Some(owner)).is_empty());
            assert_eq!(store.take_codex_input_delivery(owner), Some(expected));
            assert_eq!(store.transcript(owner).unwrap().error(), None);
            assert_eq!(
                store.take_codex_input_delivery(owner),
                Some(Err(UNCONFIRMED_INPUT.into()))
            );
        }
    }

    fn pending_subscription_steer(owner: &str) -> Store {
        let mut store = ready();
        let thread = store.transcripts.entry(owner.into()).or_default();
        thread.ready = true;
        thread.verified = true;
        thread.active_turn = Some("finishing".into());
        store
            .send_client_message(Some(owner.into()), "follow up".into(), vec![])
            .unwrap();
        assert!(store.track_codex_input(owner));
        assert!(matches!(
            &store.pending[&store.seq].1,
            Pending::Compose(Operation::Account(s)) if s.expected_turn.as_deref() == Some("finishing")
        ));

        store
    }

    fn finish_steered_turn(store: &mut Store, owner: &str) {
        use crate::codex::activity::{Activity, Change};
        store.apply(LinkEvent::Frame(Frame::Activity(Activity {
            thread: owner.into(),
            turn: "finishing".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: false,
            },
        })));
    }

    fn steer_during_turn_completion(owner: &str) -> Store {
        let mut store = pending_subscription_steer(owner);
        finish_steered_turn(&mut store, owner);
        store
    }

    fn subscription_account_reply(account_request: i64) -> LinkEvent {
        LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(account_request),
            result: Ok(Reply::Account(
                serde_json::from_value(serde_json::json!({"account":{"type":"chatgpt"}})).unwrap(),
            )),
        })
    }

    #[test]
    fn worker_steer_is_deferred_if_the_parent_finishes_during_the_account_check() {
        let mut store = ready();
        let owner = "parent";
        let t = store.transcripts.entry(owner.into()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("finishing".into());
        assert!(store.can_submit_notice(owner, false));
        assert!(!store.can_submit_notice(owner, true));
        store.edit(Some(owner), "private draft".into());
        store
            .dispatch_as(
                crate::actions::Action::SendText(Some(owner.into()), "worker update".into()),
                crate::surface::Sender::WorkerNotice { id: 42 },
            )
            .unwrap();
        let account = store.seq;
        assert!(!store.can_submit_notice(owner, false));
        finish_steered_turn(&mut store, owner);
        store.apply(subscription_account_reply(account));
        assert_eq!(store.seq, account);
        assert_eq!(
            store.take_worker_notice_receipts(),
            [WorkerNoticeReceipt::Deferred(42)]
        );
        assert!(!store.sending(Some(owner)));
        assert_eq!(store.draft(Some(owner)), "private draft");
        assert!(store.notice().is_none());
    }

    #[test]
    fn a_steer_becomes_a_follow_up_when_its_turn_finishes_during_the_account_check() {
        use crate::codex::reply::TurnStatus;
        let owner = "existing";
        let mut store = steer_during_turn_completion(owner);
        let account_request = store.seq;
        store.apply(subscription_account_reply(account_request));

        assert_eq!(store.seq, account_request + 1, "send one follow-up");
        assert!(matches!(
            &store.pending[&store.seq].1,
            Pending::Compose(Operation::Send(s)) if s.expected_turn.is_none()
        ));
        assert_eq!(store.take_codex_input_delivery(owner), None);
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Ok(Reply::Turn(TurnStatus {
                id: "follow-up".into(),
                status: "inProgress".into(),
            })),
        }));
        assert_eq!(store.take_codex_input_delivery(owner), Some(Ok(())));
        assert_eq!(
            store.transcript(owner).unwrap().active_turn(),
            Some("follow-up")
        );
        assert_eq!(store.notice(), None);
    }

    #[test]
    fn an_accepted_follow_up_waits_for_queued_permissions() {
        use crate::codex::reply::TurnStatus;
        use crate::runtime::Access;

        let owner = "waiting-for-permissions";
        let mut store = pending_subscription_steer(owner);
        let account_request = store.seq;
        store.set_access(owner, Access::Yolo).unwrap();
        finish_steered_turn(&mut store, owner);
        store.apply(subscription_account_reply(account_request));

        assert!(matches!(
            &store.pending[&store.seq].1,
            Pending::Access { thread, follow_up: Some(_) } if thread == owner
        ));
        assert_eq!(store.take_codex_input_delivery(owner), None);
        let permissions_request = store.seq;
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(permissions_request),
            result: Ok(Reply::Acknowledged),
        }));

        assert_eq!(store.seq, permissions_request + 1);
        assert!(matches!(
            &store.pending[&store.seq].1,
            Pending::Compose(Operation::Send(s)) if s.expected_turn.is_none()
        ));
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Ok(Reply::Turn(TurnStatus {
                id: "follow-up".into(),
                status: "inProgress".into(),
            })),
        }));
        assert_eq!(store.take_codex_input_delivery(owner), Some(Ok(())));
    }

    #[test]
    fn a_finished_steer_cannot_start_a_turn_reserved_for_a_host_move() {
        let owner = "moving";
        let mut store = steer_during_turn_completion(owner);
        let account_request = store.seq;
        store.apply_checking_follow_up(subscription_account_reply(account_request), |thread| {
            assert_eq!(thread, owner);
            false
        });
        assert_eq!(store.seq, account_request);
        assert_eq!(
            store.take_codex_input_delivery(owner),
            Some(Err("The next turn is reserved for the host move.".into()))
        );
        assert_eq!(store.notice(), None);
    }

    #[test]
    fn a_finished_steer_requires_the_verified_thread_to_stay_idle() {
        use crate::codex::activity::{Activity, Change};
        let owner = "existing";
        for replacement_turn in [false, true] {
            let mut store = steer_during_turn_completion(owner);
            if replacement_turn {
                store.apply(LinkEvent::Frame(Frame::Activity(Activity {
                    thread: owner.into(),
                    turn: "replacement".into(),
                    change: Change::TurnStarted,
                })));
            } else {
                store.transcripts.get_mut(owner).unwrap().verified = false;
            }
            let account_request = store.seq;
            store.apply_checking_follow_up(subscription_account_reply(account_request), |_| {
                panic!("a changed thread cannot start a follow-up")
            });
            assert_eq!(store.seq, account_request);
            assert!(store.take_codex_input_delivery(owner).unwrap().is_err());
        }
    }

    #[test]
    fn ending_a_tracked_codex_send_ignores_late_account_and_turn_replies() {
        use crate::codex::reply::TurnStatus;
        let account =
            serde_json::from_value(serde_json::json!({"account":{"type":"chatgpt"}})).unwrap();
        for (route, late_reply) in [
            (Route::CODEX_SUBSCRIPTION, Reply::Account(account)),
            (
                Route::codex_api("fixture".into()),
                Reply::Turn(TurnStatus {
                    id: "late-turn".into(),
                    status: "inProgress".into(),
                }),
            ),
        ] {
            let mut store = ready();
            store.profile.route = route;
            let owner = "ended";
            for id in [owner, "sibling"] {
                let thread = store.transcripts.entry(id.into()).or_default();
                thread.ready = true;
                thread.verified = true;
            }
            store
                .send_client_message(Some(owner.into()), "review context".into(), vec![])
                .unwrap();
            assert!(store.track_codex_input(owner));
            let send = store.seq;
            store.edit(Some(owner), "edits made while sending".into());
            store.end_session(owner).unwrap();
            assert_eq!(
                store.take_codex_input_delivery(owner),
                Some(Err(
                    "The session ended before Codex confirmed delivery.".into()
                ))
            );
            assert_eq!(store.draft(Some(owner)), "edits made while sending");
            let sequence_after_end = store.seq;
            store.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(send),
                result: Ok(late_reply),
            }));
            assert_eq!(store.seq, sequence_after_end);
            assert!(!store.thread_busy(owner));
            assert!(!store.has_live_session(owner));
            assert!(store.has_live_session("sibling"));
        }
    }

    #[test]
    fn discovery_updates_the_open_composer_during_a_turn() {
        let mut store = ready();
        let row = serde_json::from_value(serde_json::json!({
            "id": "active", "cwd": store.profile.project, "modelProvider": "openai"
        }))
        .unwrap();
        store.catalog.insert(row);
        let t = store.transcripts.entry("active".into()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn".into());
        let scope = crate::host_protocol::Scope {
            project: store.profile.project.clone(),
            route: store.profile.route.clone(),
        };
        let mut state = store.host_snapshot(&scope);
        assert!(
            !state.sessions[0]
                .capabilities
                .iter()
                .any(|cap| cap == "model_options")
        );
        store.changed = Changed::default();
        let mut caps = crate::slash::Capabilities {
            goals: true,
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut caps.methods).extend(
            [
                "thread/settings/update",
                "thread/goal/get",
                "thread/goal/set",
                "thread/goal/clear",
            ]
            .map(str::to_owned),
        );
        store.install_command_schema(caps).unwrap();
        store.host_project(&scope, &store.changed, &mut state);
        let row = &state.sessions[0];
        for cap in ["model_options", "native_commands", "steer"] {
            assert!(row.capabilities.iter().any(|c| c == cap), "{cap}");
        }
        let commands = state.detail["commands"]["choices"].as_array().unwrap();
        for name in ["/goal", "/model"] {
            assert!(commands.iter().any(|row| row[0] == name), "{name}");
        }
    }

    #[test]
    fn sending_to_an_ended_codex_thread_reopens_it_then_delivers_the_message() {
        let mut store = ready();
        let id = "thread-ended".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai", "preview": "hi"
        }))
        .unwrap();
        store.catalog.insert(row);
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        store.end_session(&id).unwrap();
        // The composer stays usable, and a plain send is accepted rather than refused.
        assert!(store.is_ended(&id) && !store.can_send(Some(&id)));
        assert!(store.can_compose(Some(&id)));
        let text = "/var/log/ox.log after restart";
        store.edit(Some(&id), text.into());
        store.submit(Some(&id)).unwrap();
        assert!(store.sending(Some(&id)), "the message waits for the resume");
        assert!(!store.is_ended(&id), "live again, so no ended marker");
        assert_eq!(store.draft(Some(&id)), text);
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Read(t) if t == &id)),
            "the thread is read and resumed"
        );
        // Still resuming: nothing is sent yet.
        store.drain(vec![], std::time::Instant::now());
        assert!(store.sending(Some(&id)));
        // Once the thread is verified and ready the queued message is submitted.
        let t = store.transcripts.get_mut(&id).unwrap();
        t.loading = false;
        t.ready = true;
        t.verified = true;
        store.drain(vec![], std::time::Instant::now());
        assert!(
            store.pending.values().any(|(_, p)| matches!(
                p,
                Pending::Compose(Operation::Account(s)) if s.owner.as_deref() == Some(id.as_str())
            )),
            "the draft is submitted"
        );
        assert_eq!(store.draft(Some(&id)), "");
    }

    fn phone() -> crate::surface::Sender {
        crate::surface::Sender::Person {
            surface: crate::surface::Surface::Phone,
        }
    }
    fn submitted_context(store: &Store, id: Option<&str>) -> Option<Option<String>> {
        store.pending.values().find_map(|(_, p)| match p {
            Pending::Compose(Operation::Account(s) | Operation::Send(s) | Operation::New(s))
                if s.owner.as_deref() == id =>
            {
                Some(s.context.clone())
            }
            _ => None,
        })
    }

    #[test]
    fn a_send_and_a_steer_carry_the_stamp_they_were_accepted_with() {
        let mut store = ready();
        let id = "thread-live".to_owned();
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        store
            .dispatch_as(
                crate::actions::Action::SendText(Some(id.clone()), "where are settings?".into()),
                phone(),
            )
            .unwrap();
        let context = submitted_context(&store, Some(&id)).unwrap().unwrap();
        assert!(context.starts_with("This message was sent from the OX phone app."));
        assert!(store.sender.is_none(), "the stamp is per action");
        // The same stamp reaches the wire as one application entry; the user text is intact.
        let Some(Pending::Compose(Operation::Account(submit))) = store
            .pending
            .drain()
            .map(|(_, (_, p))| p)
            .find(|p| matches!(p, Pending::Compose(Operation::Account(_))))
        else {
            panic!("account check");
        };
        store.transmit(submit).unwrap();
        let Some(Pending::Compose(Operation::Send(submit))) =
            store.pending.drain().map(|(_, (_, p))| p).next()
        else {
            panic!("turn/start");
        };
        assert_eq!(submit.context.as_deref(), Some(context.as_str()));

        // A steer from the desktop while the turn runs keeps the desktop's own stamp.
        store.drafts.remove(&Some(id.clone()));
        let t = store.transcripts.get_mut(&id).unwrap();
        t.active_turn = Some("turn-1".into());
        store
            .dispatch_as(
                crate::actions::Action::SendText(Some(id.clone()), "also check phone".into()),
                crate::surface::Sender::Person {
                    surface: crate::surface::Surface::Desktop,
                },
            )
            .unwrap();
        let steer = store
            .pending
            .values()
            .find_map(|(_, p)| match p {
                Pending::Compose(Operation::Account(s)) => Some(s),
                _ => None,
            })
            .unwrap();
        assert_eq!(steer.expected_turn.as_deref(), Some("turn-1"));
        assert!(steer.context.as_deref().unwrap().contains("OX Desktop"));
    }

    #[test]
    fn an_unstamped_send_attaches_no_context() {
        let mut store = ready();
        store.edit(None, "hello".into());
        store.submit(None).unwrap();
        assert_eq!(submitted_context(&store, None), Some(None));
    }

    #[test]
    fn a_path_at_the_start_of_a_draft_is_submitted_as_text() {
        let mut store = ready();
        store.edit(None, "/login".into());
        assert!(store.submit(None).is_err());
        assert_eq!(store.draft(None), "/login");

        let text = "/var/log/ox.log is missing";
        store.edit(None, text.into());
        store.submit(None).unwrap();
        assert_eq!(
            store.drafts[&None].sent.as_ref().and_then(SentInput::text),
            Some(text)
        );
    }

    #[test]
    fn host_start_policy_acts_as_default_and_explicit_draft_mode_wins_for_all_runtimes() {
        use crate::{
            host_policy::HostPolicy,
            modes::Level,
            runtime::{Access, Runtime},
        };
        let mut store = ready();
        store.set_start_mode(|_| Some(Access::Yolo));
        assert_eq!(store.next_access(), Some(Access::Yolo));
        store.use_host_policy(HostPolicy::AlwaysRead);
        assert_eq!(store.next_access(), Some(Access::ReadOnly));
        store.use_host_policy(HostPolicy::AlwaysWrite);
        assert_eq!(store.next_access(), Some(Access::Workspace));
        // An explicit choice in the draft picker (including YOLO) overrides any default policy.
        store.set_next_access(Access::Yolo);
        assert_eq!(store.next_access(), Some(Access::Yolo));
        store.use_host_policy(HostPolicy::AlwaysRead);
        assert_eq!(store.next_access(), Some(Access::Yolo));
        store.use_host_policy(HostPolicy::AlwaysClassifier);
        assert_eq!(store.next_access(), Some(Access::Yolo));
        store.set_next_access(Access::ReadOnly);
        assert_eq!(store.next_access(), Some(Access::ReadOnly));
        // Clearing the explicit draft falls back to the host default.
        store.set_next_access(Access::Configured);
        assert_eq!(store.next_access(), Some(Access::AutoReview));
        store.use_host_policy(HostPolicy::FollowInterface);
        store.set_next_access(Access::Yolo);
        assert_eq!(store.next_access(), Some(Access::Yolo));

        // Verify across all 4 runtimes: Codex, Claude, Antigravity, OpenCode.
        for runtime in Runtime::ALL {
            let mut s = ready();
            s.profile.route = runtime.route((runtime == Runtime::OpenCode).then(|| "m".into()));
            for (policy, expected_level) in [
                (HostPolicy::AlwaysRead, Level::Read),
                (HostPolicy::AlwaysWrite, Level::Write),
                (HostPolicy::AlwaysClassifier, Level::Classifier),
            ] {
                s.set_next_access(Access::Configured);
                s.use_host_policy(policy);
                assert_eq!(
                    s.next_access(),
                    Some(expected_level.preset(runtime)),
                    "default for {runtime:?} under {policy:?}"
                );
                let yolo = Level::Yolo.preset(runtime);
                s.set_next_access(yolo);
                assert_eq!(
                    s.next_access(),
                    Some(yolo),
                    "explicit YOLO override for {runtime:?} under {policy:?}"
                );
            }
        }
    }

    #[test]
    fn a_failed_new_session_restores_its_chosen_lower_mode_for_retry() {
        use crate::{host_policy::HostPolicy, runtime::Access};
        let mut store = ready();
        store.use_host_policy(HostPolicy::AlwaysYolo);
        store.set_next_access(Access::ReadOnly);
        store.edit(None, "retry me".into());
        store.submit(None).unwrap();
        let seq = store.seq;
        let (_, pending) = store.pending.remove(&seq).unwrap();
        store.failed(pending, "fixture refused to open".into());
        assert_eq!(store.next_access(), Some(Access::ReadOnly));
        assert_eq!(store.draft(None), "retry me");
    }

    #[test]
    fn promoted_codex_resume_rejects_failed_startup_without_link_close() {
        for failure in [Some(Pending::Initialize), Some(Pending::Account), None] {
            let mut store = ready();
            store.state = Connection::Connecting;
            store.restore_ended("saved", "saved", 1, None);
            store
                .dispatch(crate::actions::Action::SendText(
                    Some("saved".into()),
                    "follow up".into(),
                ))
                .unwrap();
            store.track_promotion("saved");
            store.drain(vec![], std::time::Instant::now());
            assert!(store.transcripts["saved"].loading);
            assert!(store.take_promotion_result("saved").is_none());

            if let Some(failure) = failure {
                store.failed(failure, "startup failed".into());
            } else {
                store.apply(LinkEvent::SignInRequired);
            }
            store.drain(vec![], std::time::Instant::now());
            assert!(!store.transcripts["saved"].loading);
            assert!(store.resume_sends.is_empty());
            assert!(matches!(
                store.take_promotion_result("saved"),
                Some(PromotionResult::Rejected(_))
            ));
            assert_eq!(store.draft(Some("saved")), "");
        }
    }

    fn held_codex_resume(promoted: bool) -> (Store, String) {
        use crate::{
            codex::history::{ResumedThread, TurnPage},
            host_policy::HostPolicy,
            modes::Level,
        };
        let mut store = ready();
        store.use_host_policy(HostPolicy::YoloAsksEveryTime);
        let id = "saved-bypass".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai", "preview":"work"
        }))
        .unwrap();
        store.catalog.insert(row.clone());
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        store.end_session(&id).unwrap();
        store.edit(Some(&id), "continue this session".into());
        store
            .dispatch_as(crate::actions::Action::Submit(Some(id.clone())), phone())
            .unwrap();
        if promoted {
            store.track_promotion(&id);
        }
        let reply = ResumedThread {
            permissions: crate::codex::access::Permissions {
                access: crate::runtime::Access::Yolo,
                ceiling: Some(Level::Yolo),
            },
            thread: row,
            model_provider: "openai".into(),
            model: "test".into(),
            service_tier: None,
            reasoning_effort: None,
            initial_turns_page: Some(TurnPage {
                data: vec![],
                next_cursor: None,
            }),
        };
        store.checked_resume(&id, reply);
        store.drain(vec![], std::time::Instant::now());
        assert!(store.resume_sends.contains(&id));
        assert_eq!(store.new_resume_reviews(), vec![id.clone()]);
        assert!(store.new_resume_reviews().is_empty());
        assert!(submitted_context(&store, Some(&id)).is_none());
        (store, id)
    }

    #[test]
    fn promoted_codex_resume_waits_for_review_and_turn_receipt() {
        for approve in [false, true] {
            let (mut store, id) = held_codex_resume(true);
            assert!(store.take_promotion_result(&id).is_none());
            if approve {
                store.accept_resume_review(&id);
                store.drain(vec![], std::time::Instant::now());
                assert!(store.take_promotion_result(&id).is_none());
                store.apply(subscription_account_reply(store.seq));
                assert!(store.take_promotion_result(&id).is_none());
                store.apply(LinkEvent::Frame(Frame::Reply {
                    id: RequestId::Number(store.seq),
                    result: Ok(Reply::Turn(crate::codex::reply::TurnStatus {
                        id: "next".into(),
                        status: "inProgress".into(),
                    })),
                }));
                assert!(matches!(
                    store.take_promotion_result(&id),
                    Some(PromotionResult::Accepted)
                ));
            } else {
                store.decline_resume_review(&id).unwrap();
                assert!(matches!(
                    store.take_promotion_result(&id),
                    Some(PromotionResult::Rejected(_))
                ));
            }
            assert!(store.draft(Some(&id)).is_empty());
        }
    }

    #[test]
    fn a_resumed_codex_yolo_turn_waits_with_its_original_draft_until_approved() {
        let (mut store, id) = held_codex_resume(false);
        store.accept_resume_review(&id);
        store.drain(vec![], std::time::Instant::now());
        assert!(
            submitted_context(&store, Some(&id))
                .unwrap()
                .unwrap()
                .contains("OX phone app")
        );
    }

    #[test]
    fn a_routine_resume_uses_its_configured_mode_and_keeps_the_operator_choice() {
        use crate::{
            codex::{
                access::Permissions,
                history::{ResumedThread, TurnPage},
            },
            modes::Level,
            runtime::Access,
        };

        let mut store = ready();
        let id = "routine-lead";
        store.restore_ended(id, "Routine", 0, Some(Access::ReadOnly));
        store.set_access(id, Access::Yolo).unwrap();
        store.choose_resume_access(id, Access::ReadOnly);
        store
            .dispatch_as(
                crate::actions::Action::SendText(Some(id.into()), "Scheduled turn".into()),
                crate::surface::Sender::Routine,
            )
            .unwrap();
        store.checked_resume(
            id,
            ResumedThread {
                permissions: Permissions {
                    access: Access::ReadOnly,
                    ceiling: Some(Level::Read),
                },
                thread: store.catalog.get(id).unwrap().clone(),
                model_provider: "openai".into(),
                model: "test".into(),
                service_tier: None,
                reasoning_effort: None,
                initial_turns_page: Some(TurnPage {
                    data: vec![],
                    next_cursor: None,
                }),
            },
        );
        store.drain(vec![], std::time::Instant::now());

        assert_eq!(store.applied_access(Some(id)), Some(Access::ReadOnly));
        assert_eq!(store.requested_resume_access.get(id), Some(&Access::Yolo));
        assert!(submitted_context(&store, Some(id)).is_some());
    }

    #[test]
    fn a_deferred_resume_send_keeps_its_own_stamp() {
        let mut store = ready();
        let id = "thread-ended".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai", "preview": "hi"
        }))
        .unwrap();
        store.catalog.insert(row);
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        store.end_session(&id).unwrap();
        store.edit(Some(&id), "from the phone".into());
        store
            .dispatch_as(crate::actions::Action::Submit(Some(id.clone())), phone())
            .unwrap();
        assert!(store.resume_senders.contains_key(&id));
        let t = store.transcripts.get_mut(&id).unwrap();
        t.loading = false;
        t.ready = true;
        t.verified = true;
        // The thread becomes ready while the host dispatches something from the desktop.
        store.sender = Some(crate::surface::Sender::Person {
            surface: crate::surface::Surface::Desktop,
        });
        store.drain(vec![], std::time::Instant::now());
        store.sender = None;
        let context = submitted_context(&store, Some(&id)).unwrap().unwrap();
        assert!(context.contains("OX phone app"), "{context}");
        assert!(store.resume_senders.is_empty());
    }

    /// The host reaped the route and reopened it for a send: the replacement store is
    /// connecting, and the thread (fresh, so absent from discovery) exists only as a
    /// recovered id.
    #[test]
    fn a_connecting_codex_store_resumes_a_recovered_thread_absent_from_discovery() {
        let mut store = ready();
        store.state = Connection::Connecting;
        store.restore_ended("fresh", "Fresh thread", 7, None);
        assert!(store.can_compose(Some("fresh")));
        // The send arrives while the runtime is still connecting.
        store.edit(Some("fresh"), "after the reap".into());
        store.submit(Some("fresh")).unwrap();
        assert!(store.sending(Some("fresh")));
        assert_eq!(
            store.draft(Some("fresh")),
            "after the reap",
            "kept until delivery"
        );
        // The route comes up and lists the project; discovery does not know the thread.
        store.connected().unwrap();
        let list = store
            .pending
            .iter()
            .find_map(|(id, (_, p))| matches!(p, Pending::List { .. }).then_some(*id))
            .expect("first listing");
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(list),
            result: Ok(Reply::Threads(crate::codex::history::ThreadPage {
                data: vec![],
                next_cursor: None,
            })),
        }));
        assert!(store.catalog.get("fresh").is_some(), "the listing keeps it");
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Read(t) if t == "fresh"))
        );
        let t = store.transcripts.get_mut("fresh").unwrap();
        t.loading = false;
        t.ready = true;
        t.verified = true;
        store.drain(vec![], std::time::Instant::now());
        let delivered = store
            .pending
            .values()
            .filter(|(_, p)| matches!(p, Pending::Compose(Operation::Account(s) | Operation::Send(s)) if s.owner.as_deref() == Some("fresh")))
            .count();
        assert_eq!(delivered, 1, "exactly one delivery");
        assert_eq!(store.draft(Some("fresh")), "");
    }

    /// End with a sibling keeping the runtime up: a Read, Resume or History that was
    /// already in flight must not bring the ended thread back when its reply lands.
    #[test]
    fn replies_in_flight_when_a_codex_thread_ends_do_not_reopen_it() {
        let mut store = ready();
        let t = store.transcripts.entry("gone".into()).or_default();
        t.ready = true;
        t.verified = true;
        for (n, p) in [
            Pending::Read("gone".into()),
            Pending::Resume("gone".into()),
            Pending::History("gone".into()),
            Pending::ReadFullHistory("gone".into()),
            Pending::ResumeFullHistory("gone".into()),
            Pending::Read("sibling".into()),
        ]
        .into_iter()
        .enumerate()
        {
            store.pending.insert(
                900 + n as i64,
                (
                    std::time::Instant::now() + std::time::Duration::from_secs(60),
                    p,
                ),
            );
        }
        store.end_session("gone").unwrap();
        assert!(
            store
                .pending
                .values()
                .all(|(_, p)| !p.loads_history_for("gone")),
            "late replies for the ended thread are dropped"
        );
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Read(t) if t == "sibling")),
            "other threads keep their requests"
        );
        assert!(!store.has_live_session("gone"));
    }

    #[test]
    fn a_recovered_thread_on_the_api_route_is_delivered_once_without_an_account_check() {
        let mut store = ready();
        store.profile.route = crate::runtime::Runtime::Codex.route(Some("alias".into()));
        store.state = Connection::Connecting;
        store.restore_ended("fresh", "Fresh", 1, None);
        store.edit(Some("fresh"), "api send".into());
        store.submit(Some("fresh")).unwrap();
        store.connected().unwrap();
        let t = store.transcripts.get_mut("fresh").unwrap();
        t.loading = false;
        t.ready = true;
        t.verified = true;
        store.drain(vec![], std::time::Instant::now());
        let sends: Vec<_> = store
            .pending
            .values()
            .filter(|(_, p)| matches!(p, Pending::Compose(_)))
            .collect();
        assert_eq!(sends.len(), 1, "exactly one delivery");
        assert!(matches!(sends[0].1, Pending::Compose(Operation::Send(_))));
    }

    #[test]
    fn an_image_only_draft_resumes_an_ended_codex_thread_and_the_ended_row_keeps_attach_image() {
        let mut store = ready();
        store.restore_ended("pics", "Pictures", 1, None);
        let view = store.host_snapshot(&crate::host_protocol::Scope {
            project: store.profile.project.clone(),
            route: store.profile.route.clone(),
        });
        let caps = &view
            .sessions
            .iter()
            .find(|s| s.id == "pics")
            .unwrap()
            .capabilities;
        assert!(caps.iter().any(|c| c == "send") && caps.iter().any(|c| c == "ended"));
        assert!(caps.iter().any(|c| c == "attach_image"), "{caps:?}");
        store.attach_image(Some("pics"), ImageInput::File("/tmp/shot.png".into()));
        store.submit(Some("pics")).unwrap();
        assert!(store.sending(Some("pics")), "an image alone is a message");
        assert_eq!(
            store.draft_images(Some("pics")).len(),
            1,
            "kept until delivery"
        );
    }

    #[test]
    fn a_failed_resume_keeps_the_message_in_the_composer() {
        let mut store = ready();
        let id = "thread-gone".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai"
        }))
        .unwrap();
        store.catalog.insert(row);
        store.mark_ended(&id);
        store.edit(Some(&id), "keep me".into());
        store.submit(Some(&id)).unwrap();
        let t = store.transcripts.get_mut(&id).unwrap();
        t.loading = false;
        t.error = Some("gone".into());
        store.drain(vec![], std::time::Instant::now());
        assert!(!store.sending(Some(&id)));
        assert_eq!(store.draft(Some(&id)), "keep me");
        assert!(store.is_ended(&id));
    }

    #[test]
    fn a_codex_thread_held_by_another_client_is_read_only_and_forkable() {
        let mut store = ready();
        let id = "thread-native".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai"
        }))
        .unwrap();
        store.catalog.insert(row);
        store.selected = Some(id.clone());
        store.transcripts.entry(id.clone()).or_default().loading = true;
        // Codex refuses a second writer with this text; it is not a failure of the thread.
        store.failed(
            Pending::Resume(id.clone()),
            format!("thread {id} already has an active writer"),
        );
        let t = store.transcript(&id).unwrap();
        assert!(t.error().is_none());
        assert!(store.is_native_live(&id));
        assert!(!store.can_send(Some(&id)) && !store.can_compose(Some(&id)));
        assert!(store.can_manage_thread(&id), "forkable into a new session");
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::History(t) if t == &id)),
            "the history is read without resuming"
        );
        assert_eq!(store.native_app(), "Codex");
        assert!(store.native_live_hint().contains("running in Codex"));
    }

    #[test]
    fn a_viewed_codex_thread_offers_only_what_a_viewer_can_own() {
        let mut store = ready();
        let id = "thread-viewed".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": store.profile.project, "modelProvider": "openai"
        }))
        .unwrap();
        store.catalog.insert(row);
        store.selected = Some(id.clone());
        store.transcripts.entry(id.clone()).or_default().loading = true;
        store.failed(
            Pending::Resume(id.clone()),
            format!("thread {id} already has an active writer"),
        );
        // The rollout read lands: the viewer now has a ready transcript.
        let page: crate::codex::history::TurnPage = serde_json::from_value(serde_json::json!({
            "data": [], "nextCursor": null
        }))
        .unwrap();
        store.history_page(&id, page);
        let t = store.transcripts.get_mut(&id).unwrap();
        t.ready = true;
        t.loading = false;
        assert!(store.is_native_live(&id));
        // Not a process OX owns: no End, not counted, not reaped as a process.
        assert!(!store.has_live_session(&id) && !store.can_end_session(&id));
        assert!(store.live_threads().is_empty());
        assert!(store.end_session(&id).is_err());
        assert!(
            store
                .pending
                .values()
                .all(|(_, p)| !matches!(p, Pending::Unsubscribe)),
            "no unsubscribe is sent for a thread OX does not hold"
        );
        // Fork stays; Archive is refused by Codex for a non-owner, Rename is accepted.
        assert!(store.can_manage_thread(&id));
        assert!(
            store
                .manage_thread(&id, crate::store::ThreadOperation::Archive)
                .is_err()
        );
        let scope = crate::host_protocol::Scope {
            project: store.profile.project.clone(),
            route: store.profile.route.clone(),
        };
        let view = store.host_snapshot(&scope);
        let caps = &view
            .sessions
            .iter()
            .find(|s| s.id == id)
            .unwrap()
            .capabilities;
        assert!(caps.iter().any(|c| c == "fork") && caps.iter().any(|c| c == "rename"));
        assert!(
            !caps
                .iter()
                .any(|c| c == "archive" || c == "end" || c == "send"),
            "{caps:?}"
        );
    }

    #[test]
    fn an_outstanding_native_read_does_not_leave_an_overdue_deadline() {
        let mut store = ready();
        let id = "thread-slow";
        store.hold_native_read_for_test(id);
        let overdue = |s: &Store| {
            s.next_deadline()
                .is_some_and(|at| at <= std::time::Instant::now())
        };
        assert!(
            !overdue(&store),
            "the host must sleep, not spin, on a slow read"
        );
        store.refresh_native(std::time::Instant::now(), false);
        assert!(!overdue(&store));
        // Once the read is answered the probe is due again at once.
        store.pending.clear();
        assert!(overdue(&store));
    }

    #[test]
    fn an_ended_selected_thread_loads_its_history_after_a_rebuild() {
        let mut old = ready();
        let id = "thread-ended".to_owned();
        let row: crate::codex::history::ThreadRow = serde_json::from_value(serde_json::json!({
            "id": id, "cwd": old.profile.project, "modelProvider": "openai", "preview": "hi"
        }))
        .unwrap();
        old.catalog.insert(row);
        old.selected = Some(id.clone());
        old.mark_ended(&id);
        old.transcripts.entry(id.clone()).or_default();
        let mut store = ready();
        store.recover_from(&mut old);
        assert!(store.is_ended(&id));
        store.connected().unwrap();
        assert!(
            store
                .pending
                .values()
                .any(|(_, p)| matches!(p, Pending::Read(t) if t == &id)),
            "the selected ended thread is read again"
        );
        assert!(store.transcript(&id).unwrap().is_loading());
        let page: crate::codex::history::TurnPage = serde_json::from_value(serde_json::json!({
            "data": [], "nextCursor": null
        }))
        .unwrap();
        store.history_page(&id, page);
        assert!(!store.transcript(&id).unwrap().is_loading());
        // An ended thread that is not selected stays closed.
        let mut other = ready();
        other.mark_ended("quiet");
        other.transcripts.entry("quiet".into()).or_default().loading = true;
        let mut next = ready();
        next.recover_from(&mut other);
        next.connected().unwrap();
        assert!(
            next.pending
                .values()
                .all(|(_, p)| !matches!(p, Pending::Read(_)))
        );
    }

    #[test]
    fn a_refused_stop_finishes_done() {
        use crate::codex::activity::{Activity, Change};
        let mut store = ready();
        let id = "thread-stop".to_owned();
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn-1".into());
        store.stop(&id).unwrap();
        store.compose_failed(Operation::Stop(id.clone()), "stop refused".into());
        let t = store.transcripts.get_mut(&id).unwrap();
        t.apply_activity(Activity {
            thread: id.clone(),
            turn: "turn-1".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: false,
            },
        });
        assert!(
            !t.interrupted() && t.active_turn().is_none(),
            "rejected stop must finish normally"
        );
        t.apply_activity(Activity {
            thread: id.clone(),
            turn: "turn-2".into(),
            change: Change::TurnStarted,
        });
        assert!(!t.interrupted(), "a new turn clears the marker");
        t.apply_activity(Activity {
            thread: id,
            turn: "turn-2".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: false,
            },
        });
        assert!(!t.interrupted(), "a finished turn is done");
    }
    #[test]
    fn a_stopped_turn_completes_as_interrupted_not_done() {
        use crate::codex::activity::{Activity, Change};
        let mut store = ready();
        let id = "thread-stop".to_owned();
        let t = store.transcripts.entry(id.clone()).or_default();
        t.ready = true;
        t.verified = true;
        t.active_turn = Some("turn-1".into());
        store.stop(&id).unwrap();
        let t = store.transcripts.get_mut(&id).unwrap();
        t.apply_activity(Activity {
            thread: id.clone(),
            turn: "turn-1".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: false,
            },
        });
        assert!(t.interrupted() && t.active_turn().is_none());
        t.apply_activity(Activity {
            thread: id.clone(),
            turn: "turn-2".into(),
            change: Change::TurnStarted,
        });
        assert!(!t.interrupted(), "a new turn clears the marker");
        t.apply_activity(Activity {
            thread: id,
            turn: "turn-2".into(),
            change: Change::TurnCompleted {
                error: None,
                interrupted: false,
            },
        });
        assert!(!t.interrupted(), "a finished turn is done");
    }

    #[test]
    fn empty_memory_guides_the_first_turn_without_an_attachment_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ready();
        store.enable_memory(dir.path().join("memory.json"), "host-a".into());
        for runtime in [
            crate::runtime::Runtime::Codex,
            crate::runtime::Runtime::Claude,
        ] {
            store.profile.route = runtime.route(None);
            let (context, attachment) = store.first_turn_context();
            let context = context.unwrap();
            assert!(context.contains(ox_memory::agent_guidance()));
            assert!(context.contains(ox_memory::ROUTINE_DISCOVERY_HINT));
            assert!(attachment.is_none());
            assert!(store.sender_context().is_none());
        }
        store.profile.route = crate::runtime::Runtime::Antigravity.route(None);
        assert_eq!(store.first_turn_context_with_tools(false), (None, None));
        let (context, receipt) = store.first_turn_context_with_tools(true);
        assert!(context.unwrap().contains(ox_memory::agent_guidance()));
        assert!(receipt.is_none());
    }

    #[test]
    fn first_turn_keeps_routine_discovery_and_memory_within_the_claude_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        ox_memory::MemoryStore::open(&path)
            .upsert(ox_memory::NewMemory {
                id: None,
                scope: ox_memory::Scope::Global,
                kind: ox_memory::Kind::Fact,
                sensitivity: ox_memory::Sensitivity::Private,
                text: "文".repeat(500),
                tags: Vec::new(),
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();

        let mut store = ready();
        store.profile.route =
            crate::runtime::Runtime::Claude.route(Some(format!("fixture/{}", "a".repeat(350))));
        store.enable_memory(path, "host-a".into());
        store.sender = Some(crate::surface::Sender::Unknown);
        let (context, receipt) = store.first_turn_context();
        let context = context.unwrap();
        assert!(context.contains(ox_memory::ROUTINE_DISCOVERY_HINT));
        assert!(context.contains('文'));
        assert!(context.len() <= crate::links::claude::context::CONTEXT_LIMIT);
        assert_eq!(receipt.unwrap().entries, 1);
    }

    #[test]
    fn first_turn_attaches_tier1_memory_brief_once_and_not_on_followup() {
        let dir = tempfile::tempdir().unwrap();
        let mem_path = dir.path().join("memory.json");
        let mem_store = ox_memory::MemoryStore::open(&mem_path);
        mem_store
            .upsert(ox_memory::NewMemory {
                id: None,
                scope: ox_memory::Scope::Global,
                kind: ox_memory::Kind::RoutingPolicy,
                sensitivity: ox_memory::Sensitivity::Private,
                text: "Use Claude subscription for confidential work.".into(),
                tags: vec!["routing".into()],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();

        let mut store = ready();
        store.enable_memory(mem_path, "host-a".into());
        store.sender = Some(crate::surface::Sender::Person {
            surface: crate::surface::Surface::Desktop,
        });

        let (turn1, attachment) = store.first_turn_context();
        let turn1 = turn1.unwrap();
        assert_eq!(
            attachment,
            Some(crate::memory::Attachment {
                entries: 1,
                from_parent_host: false
            })
        );
        assert!(turn1.contains("OX Desktop"));
        assert!(turn1.contains("Use Claude subscription for confidential work."));

        let turn2 = store.sender_context().unwrap();
        assert!(turn2.contains("OX Desktop"));
        assert!(!turn2.contains("Use Claude subscription for confidential work."));
    }

    #[test]
    fn closed_connection_clears_stale_pending_turn_and_resume_sends() {
        let mut store = ready();
        store.resume_sends.insert("t1".into());
        store.held_yolo_resumes.insert("t1".into(), true);
        store.edit(Some("t1"), "draft text".into());
        store.drafts.get_mut(&Some("t1".into())).unwrap().sent =
            Some(SentInput::Draft("draft text".into(), Vec::new()));
        assert!(store.has_pending_turn());

        store.apply(crate::links::LinkEvent::Closed {
            reason: "eof".into(),
            stderr_tail: Vec::new(),
        });
        assert!(
            !store.has_pending_turn(),
            "a closed connection must not leave has_pending_turn stuck"
        );
        assert!(store.resume_sends.is_empty());
        assert!(store.held_yolo_resumes.is_empty());
    }

    #[test]
    fn has_unsent_images_distinguishes_text_drafts_from_image_attachments() {
        let mut store = ready();
        store.edit(None, "unsent text draft".into());
        assert!(store.has_composer_input());
        assert!(!store.has_unsent_images());
    }
}
