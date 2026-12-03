//! OS alerts for live host events. A click navigates through the original pairing.
#[cfg(target_os = "linux")]
mod linux;
use super::Workspace;
use crate::{platform::HostLink, preferences::HostDirectory};
use gpui::{App, AppContext as _, Context, Global, Window};
#[cfg(not(target_os = "linux"))]
use gpui::{SystemNotification, SystemNotificationAction};
use ox_desk_core::{
    asks::LockScreenDecisions,
    host_protocol::{Cursor, NotificationKind, Scope},
    live_catalog::LockScreenAsk,
};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyEvents {
    Off,
    Attention,
    #[default]
    All,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct StoredSettings {
    events: LegacyEvents,
    enabled: Option<bool>,
    approval: Option<bool>,
    question: Option<bool>,
    finished: Option<bool>,
    failed: Option<bool>,
    goal: bool,
    titles: bool,
    details: bool,
    actions: bool,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(from = "StoredSettings", into = "StoredSettings")]
pub(crate) struct Settings {
    pub enabled: bool,
    approval: bool,
    question: bool,
    finished: bool,
    failed: bool,
    pub goal: bool,
    pub titles: bool,
    pub details: bool,
    pub actions: bool,
}
impl From<StoredSettings> for Settings {
    fn from(saved: StoredSettings) -> Self {
        Self {
            enabled: saved.enabled.unwrap_or(saved.events != LegacyEvents::Off),
            approval: saved.approval.unwrap_or(true),
            question: saved.question.unwrap_or(true),
            finished: saved
                .finished
                .unwrap_or(saved.events != LegacyEvents::Attention),
            failed: saved.failed.unwrap_or(true),
            goal: saved.goal,
            titles: saved.titles,
            details: saved.details,
            actions: saved.actions,
        }
    }
}
impl From<Settings> for StoredSettings {
    fn from(settings: Settings) -> Self {
        // An older desktop can still restore the nearest subset of the
        // enabled alerts from the same file.
        let events =
            if settings.enabled && settings.approval && settings.question && settings.failed {
                if settings.finished {
                    LegacyEvents::All
                } else {
                    LegacyEvents::Attention
                }
            } else {
                LegacyEvents::Off
            };
        Self {
            events,
            enabled: Some(settings.enabled),
            approval: Some(settings.approval),
            question: Some(settings.question),
            finished: Some(settings.finished),
            failed: Some(settings.failed),
            goal: settings.goal,
            titles: settings.titles,
            details: settings.details,
            actions: settings.actions,
        }
    }
}
impl Default for Settings {
    fn default() -> Self {
        StoredSettings::default().into()
    }
}
impl Global for Settings {}
impl Settings {
    pub(crate) fn selected(self, kind: NotificationKind) -> bool {
        match kind {
            NotificationKind::Approval => self.approval,
            NotificationKind::Question => self.question,
            NotificationKind::Finished => self.finished,
            NotificationKind::Failed => self.failed,
        }
    }
    pub(crate) fn set(&mut self, kind: NotificationKind, value: bool) {
        match kind {
            NotificationKind::Approval => self.approval = value,
            NotificationKind::Question => self.question = value,
            NotificationKind::Finished => self.finished = value,
            NotificationKind::Failed => self.failed = value,
        }
    }
    fn headline(self, kind: NotificationKind, goal_reached: bool) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if kind == NotificationKind::Finished && goal_reached && self.goal {
            return Some("Goal reached");
        }
        self.selected(kind).then_some(match kind {
            NotificationKind::Finished => "Turn finished",
            NotificationKind::Failed => "Turn failed",
            NotificationKind::Approval => "Approval needed",
            NotificationKind::Question => "Question from agent",
        })
    }
    pub(crate) fn save(self, cx: &mut App) -> std::io::Result<()> {
        let dir = ox_desk_core::desktop_behavior::directory()
            .ok_or_else(|| std::io::Error::other("Desktop settings directory unavailable"))?;
        crate::workspace_state::write_json(&dir.join("notifications.json"), &self)?;
        let previous = *cx.default_global::<Self>();
        let hide_details = previous.details && !self.details;
        let hide_titles = previous.titles && !self.titles;
        let hide_actions = previous.actions && !self.actions;
        cx.set_global(self);
        if !self.enabled || hide_titles || hide_details {
            dismiss_where(cx, |_| true);
        } else if hide_actions {
            dismiss_where(cx, |target| target.reply.is_some());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_desktop_alert_presets_keep_their_meaning() {
        let all: Settings = serde_json::from_str(r#"{"events":"all"}"#).unwrap();
        assert!(all.enabled && all.selected(NotificationKind::Finished));

        let attention: Settings =
            serde_json::from_str(r#"{"events":"attention","titles":true}"#).unwrap();
        assert!(attention.enabled && attention.titles);
        assert!(attention.selected(NotificationKind::Approval));
        assert!(attention.selected(NotificationKind::Question));
        assert!(attention.selected(NotificationKind::Failed));
        assert!(!attention.selected(NotificationKind::Finished));

        let off: Settings = serde_json::from_str(r#"{"events":"off"}"#).unwrap();
        assert!(!off.enabled);
    }

    #[test]
    fn switching_off_preserves_selected_events_on_disk() {
        let mut current = Settings {
            enabled: false,
            ..Settings::default()
        };
        current.set(NotificationKind::Question, false);
        let saved = serde_json::to_value(current).unwrap();
        assert_eq!(saved["events"], "off");
        let restored: Settings = serde_json::from_value(saved).unwrap();
        assert!(!restored.enabled);
        assert!(!restored.selected(NotificationKind::Question));
        assert!(restored.selected(NotificationKind::Approval));
    }

    fn flags(settings: Settings) -> [bool; 9] {
        [
            settings.enabled,
            settings.approval,
            settings.question,
            settings.finished,
            settings.failed,
            settings.goal,
            settings.titles,
            settings.details,
            settings.actions,
        ]
    }

    #[test]
    fn every_saved_value_comes_back_exactly_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notifications.json");
        for bits in 0..(1u16 << 9) {
            let bit = |n: u16| bits & (1 << n) != 0;
            let saved = Settings {
                enabled: bit(0),
                approval: bit(1),
                question: bit(2),
                finished: bit(3),
                failed: bit(4),
                goal: bit(5),
                titles: bit(6),
                details: bit(7),
                actions: bit(8),
            };
            crate::workspace_state::write_json(&path, &saved).unwrap();
            assert_eq!(flags(load_at(&path)), flags(saved), "bits {bits:09b}");
        }
    }

    #[test]
    fn files_written_before_details_and_actions_keep_their_meaning() {
        let before: Settings = serde_json::from_str(
            r#"{"events":"attention","enabled":true,"approval":true,"question":true,"finished":false,"failed":true,"goal":true,"titles":true}"#,
        )
        .unwrap();
        assert!(before.enabled && before.goal && before.titles);
        assert!(!before.details && !before.actions);
        assert!(!before.selected(NotificationKind::Finished));
        let oldest: Settings = serde_json::from_str(r#"{"events":"off"}"#).unwrap();
        assert!(!oldest.enabled && !oldest.titles && !oldest.details && !oldest.actions);
    }

    #[test]
    fn a_missing_settings_file_means_defaults_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notifications.json");
        assert_eq!(flags(load_at(&path)), flags(Settings::default()));
        assert!(!path.exists());
    }

    #[test]
    fn an_invalid_settings_file_is_kept_aside_before_defaults_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notifications.json");
        let written = br#"{"titles": tru"#;
        std::fs::write(&path, written).unwrap();
        assert_eq!(flags(load_at(&path)), flags(Settings::default()));
        assert!(!path.exists(), "the next save must not overwrite the file");
        let kept = dir.path().join("notifications.json.invalid");
        assert_eq!(std::fs::read(kept).unwrap(), written);
    }

    #[test]
    fn a_valid_settings_file_loads_what_was_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notifications.json");
        let saved = Settings {
            details: true,
            actions: true,
            ..Settings::default()
        };
        crate::workspace_state::write_json(&path, &saved).unwrap();
        assert_eq!(flags(load_at(&path)), flags(saved));
        assert!(path.exists());
    }

    fn notice_with(lock_screen: Option<LockScreenAsk>) -> Notice {
        Notice {
            host_name: None,
            cursor: Cursor {
                epoch: "epoch".into(),
                seq: 1,
            },
            scope: Scope {
                project: "/a".into(),
                route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
            },
            thread: "thread".into(),
            title: "Run".into(),
            kind: NotificationKind::Approval,
            goal_reached: false,
            detail: String::new(),
            lock_screen,
        }
    }

    #[test]
    fn a_reply_is_taken_once_and_only_an_approval_with_a_pair_has_one() {
        let pair = LockScreenAsk {
            id: ox_desk_core::runtime::RequestId::Number(7),
            token: "token".into(),
            decisions: LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            },
        };
        let mut notifications = Notifications::default();
        let tag = notifications
            .remember(&HostLink::Local, &notice_with(Some(pair.clone())))
            .unwrap();
        let (target, reply) = notifications.take_reply(&tag).unwrap();
        assert_eq!(reply, pair);
        assert_eq!(target.thread, "thread");
        assert!(
            notifications.take_reply(&tag).is_none(),
            "a second click on the same alert answers nothing"
        );
        let plain = Notice {
            thread: "other".into(),
            ..notice_with(None)
        };
        let tag = notifications.remember(&HostLink::Local, &plain).unwrap();
        assert!(notifications.take_reply(&tag).is_none());
    }

    #[test]
    fn a_button_sends_only_its_own_exact_decision() {
        let pair = LockScreenDecisions {
            allow_once: 1,
            deny: 0,
        };
        assert_eq!(answer_index(Button::Allow, pair), Some(1));
        assert_eq!(answer_index(Button::Deny, pair), Some(0));
        assert_eq!(answer_index(Button::Open, pair), None);
    }

    #[test]
    fn a_completed_goal_uses_one_enabled_headline() {
        let mut settings = Settings::default();
        assert_eq!(
            settings.headline(NotificationKind::Finished, true),
            Some("Turn finished")
        );
        settings.goal = true;
        assert_eq!(
            settings.headline(NotificationKind::Finished, true),
            Some("Goal reached")
        );
        settings.set(NotificationKind::Finished, false);
        assert_eq!(
            settings.headline(NotificationKind::Finished, true),
            Some("Goal reached")
        );
        assert_eq!(settings.headline(NotificationKind::Finished, false), None);
        assert_eq!(
            settings.headline(NotificationKind::Failed, true),
            Some("Turn failed")
        );
        settings.enabled = false;
        assert_eq!(settings.headline(NotificationKind::Finished, true), None);
    }
}
#[derive(Clone)]
pub(crate) struct Notice {
    pub host_name: Option<String>,
    pub cursor: Cursor,
    pub scope: Scope,
    pub thread: String,
    pub title: String,
    pub kind: NotificationKind,
    pub goal_reached: bool,
    /// One bounded line from the host; shown only when `Settings::details` is on.
    pub detail: String,
    /// The approval an alert's buttons answer, when the host proved its pair.
    pub lock_screen: Option<LockScreenAsk>,
}
/// What the user chose on an alert: its body, or one of its two buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Open,
    Allow,
    Deny,
}
#[derive(Clone)]
struct Target {
    host: Option<(String, String, String)>,
    link: HostLink,
    scope: Scope,
    thread: String,
    /// The approval the buttons answer. One click takes it, so it is sent once.
    reply: Option<LockScreenAsk>,
}
#[derive(Default)]
struct Notifications {
    targets: VecDeque<(String, Cursor, Target)>,
    #[cfg(target_os = "linux")]
    sender: Option<flume::Sender<linux::Command>>,
}
impl Global for Notifications {}

impl Notifications {
    /// Independent sidebar and fleet subscriptions can observe the same event.
    fn remember(&mut self, link: &HostLink, notice: &Notice) -> Option<String> {
        let host = link
            .remote()
            .map(|h| (h.id.clone(), h.origin.clone(), h.pairing_id().to_owned()));
        let mut hash = DefaultHasher::new();
        (&host, &notice.scope, &notice.thread, notice.kind as u8).hash(&mut hash);
        let tag = format!("ox-session-{:016x}", hash.finish());
        if let Some(index) = self.targets.iter().position(|(t, _, _)| t == &tag) {
            let (_, previous, _) = &self.targets[index];
            if previous.epoch == notice.cursor.epoch && previous.seq >= notice.cursor.seq {
                return None;
            }
            self.targets.remove(index);
        }
        if self.targets.len() >= 256
            && let Some((_old, _, _)) = self.targets.pop_front()
        {
            #[cfg(target_os = "linux")]
            if let Some(sender) = &self.sender {
                let _ = sender.send(linux::Command::Close(_old));
            }
        }
        self.targets.push_back((
            tag.clone(),
            notice.cursor.clone(),
            Target {
                host,
                link: link.clone(),
                scope: notice.scope.clone(),
                thread: notice.thread.clone(),
                reply: notice.lock_screen.clone(),
            },
        ));
        Some(tag)
    }
    /// The alert's target and its approval. Taking it leaves the target in
    /// place, so a second click on the same alert finds nothing to answer.
    fn take_reply(&mut self, tag: &str) -> Option<(Target, LockScreenAsk)> {
        let (_, _, target) = self.targets.iter_mut().find(|(key, _, _)| key == tag)?;
        let reply = target.reply.take()?;
        Some((target.clone(), reply))
    }
}

/// The answer an alert button sends: the exact allow-once or deny index.
fn answer_index(button: Button, decisions: LockScreenDecisions) -> Option<usize> {
    match button {
        Button::Allow => Some(decisions.allow_once),
        Button::Deny => Some(decisions.deny),
        Button::Open => None,
    }
}
impl Notice {
    pub(crate) fn show(&self, link: &HostLink, cx: &mut App) {
        let settings = *cx.default_global::<Settings>();
        let Some(event) = settings.headline(self.kind, self.goal_reached) else {
            return;
        };
        let Some(tag) = cx.default_global::<Notifications>().remember(link, self) else {
            return;
        };
        if cx.active_window().is_some() {
            return;
        }
        let host = self
            .host_name
            .as_deref()
            .or_else(|| link.remote().map(|h| h.name.as_str()))
            .unwrap_or("This computer");
        let clean = |s: &str, limit: usize| {
            s.chars()
                .filter(|c| !c.is_control())
                .take(limit)
                .collect::<String>()
        };
        let mut lines = Vec::new();
        if settings.titles {
            lines.push(clean(&self.title, 128));
        }
        if settings.details {
            lines.push(clean(&self.detail, 240));
        }
        lines.retain(|line| !line.is_empty());
        let body = lines.join("\n");
        let title = format!("{} · {event}", clean(host, 128));
        // Only an approval carries a pair, so an alert with the pair offers buttons.
        let actions = settings.actions && self.lock_screen.is_some();
        #[cfg(target_os = "linux")]
        if let Some(sender) = &cx.default_global::<Notifications>().sender {
            // An approval or question waits for an answer; a finished turn expires.
            let persistent = matches!(
                self.kind,
                NotificationKind::Approval | NotificationKind::Question
            );
            let _ = sender.send(linux::Command::Show {
                tag,
                title,
                body,
                actions,
                persistent,
            });
        }
        #[cfg(not(target_os = "linux"))]
        cx.show_system_notification(SystemNotification {
            tag: tag.into(),
            title: title.into(),
            body: body.into(),
            actions: if actions {
                vec![
                    SystemNotificationAction {
                        id: "allow".into(),
                        label: "Allow once".into(),
                    },
                    SystemNotificationAction {
                        id: "deny".into(),
                        label: "Deny".into(),
                    },
                ]
            } else {
                vec![]
            },
        });
    }
}
fn dismiss_where(cx: &mut App, remove: impl Fn(&Target) -> bool) {
    let state = cx.default_global::<Notifications>();
    let tags: Vec<_> = state
        .targets
        .iter()
        .filter(|(_, _, target)| remove(target))
        .map(|(tag, _, _)| tag.clone())
        .collect();
    state.targets.retain(|(_, _, target)| !remove(target));
    close_tags(cx, tags);
}
/// Take one alert off the screen and forget its target.
fn forget(cx: &mut App, tag: &str) {
    cx.default_global::<Notifications>()
        .targets
        .retain(|(key, _, _)| key != tag);
    close_tags(cx, vec![tag.to_owned()]);
}
fn close_tags(cx: &mut App, tags: Vec<String>) {
    #[cfg(target_os = "linux")]
    if let Some(sender) = &cx.default_global::<Notifications>().sender {
        for tag in tags {
            let _ = sender.send(linux::Command::Close(tag));
        }
    }
    #[cfg(not(target_os = "linux"))]
    for tag in tags {
        cx.dismiss_system_notification(&tag);
    }
}
/// Whether the host an alert came from is still paired. A local alert has none to check.
fn is_paired(host: &Option<(String, String, String)>, cx: &App) -> bool {
    host.as_ref().is_none_or(|(id, origin, key)| {
        cx.global::<HostDirectory>()
            .0
            .iter()
            .any(|h| h.id == *id && h.origin == *origin && h.pairing_id() == key)
    })
}
pub(super) fn remove_unpaired(cx: &mut App) {
    let peers = cx
        .global::<HostDirectory>()
        .0
        .iter()
        .map(|h| (h.id.clone(), h.origin.clone(), h.pairing_id().to_owned()))
        .collect::<std::collections::HashSet<_>>();
    dismiss_where(cx, |target| {
        target.host.as_ref().is_some_and(|h| !peers.contains(h))
    });
}
pub(crate) fn init(cx: &mut App) {
    let settings = ox_desk_core::desktop_behavior::directory()
        .map_or_else(Settings::default, |dir| {
            load_at(&dir.join("notifications.json"))
        });
    cx.set_global(settings);
}

/// The settings saved at `path`. A missing file means the defaults. A file that
/// exists but cannot be read or parsed is renamed to `<path>.invalid` before the
/// defaults are used, so the next save cannot overwrite what the user wrote.
fn load_at(path: &Path) -> Settings {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
            Ok(settings) => return settings,
            Err(_) => set_aside(path),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => set_aside(path),
    }
    Settings::default()
}

fn set_aside(path: &Path) {
    let mut invalid = path.as_os_str().to_owned();
    invalid.push(".invalid");
    // Best effort: when the rename fails the file stays where it was.
    let _ = std::fs::rename(path, invalid);
}
pub(super) fn listen(w: &Window, cx: &mut Context<Workspace>) {
    let workspace = cx.weak_entity();
    let window = w.window_handle();
    let open = move |tag: &str, cx: &mut App| {
        let target = cx
            .default_global::<Notifications>()
            .targets
            .iter()
            .find(|(key, _, _)| key == tag)
            .map(|(_, _, target)| target.clone());
        let Some(target) = target else { return };
        let _ = window.update(cx, |_, w, cx| {
            let _ = workspace.update(cx, |s, cx| {
                w.activate_window();
                let host = match &target.host {
                    Some((id, origin, key))
                        if cx.global::<HostDirectory>().0.iter().any(|h| {
                            h.id == *id && h.origin == *origin && h.pairing_id() == key
                        }) =>
                    {
                        Some(id.clone())
                    }
                    Some(_) => {
                        s.error = Some("This notification’s host is no longer paired.".into());
                        cx.notify();
                        return;
                    }
                    None => None,
                };
                if let Some(entry) = s.inventory.get(&host)
                    && !entry.read(cx).online()
                {
                    s.error = Some(format!("{} is offline.", entry.read(cx).display_name()));
                    cx.notify();
                    return;
                }
                if host.is_none() && !s.inventory.contains_key(&None) {
                    if let Some(local) = &s.local {
                        local.update(cx, |view, cx| {
                            view.show_thread(target.scope, Some(target.thread), None, w, cx)
                        });
                        s.set_active(None);
                        s.settings = None;
                        s.page = None;
                        cx.notify();
                    }
                } else {
                    s.open_confirmed_result(host, target.scope, Some(target.thread), true, w, cx);
                }
            });
        });
    };
    // Open the conversation, or answer the alert's approval through its host.
    // Any failure to answer opens the conversation, as a plain click does.
    let activate = move |tag: &str, button: Button, cx: &mut App| {
        if button == Button::Open {
            return open(tag, cx);
        }
        // Taking the reply first means one click sends at most one answer.
        let Some((target, reply)) = cx.default_global::<Notifications>().take_reply(tag) else {
            return;
        };
        let Some(index) = answer_index(button, reply.decisions) else {
            return;
        };
        if !cx.default_global::<Settings>().actions || !is_paired(&target.host, cx) {
            open(tag, cx);
            return forget(cx, tag);
        }
        let answer = cx.background_spawn(async move {
            target
                .link
                .answer_ask(target.scope, reply.id, reply.token, index)
        });
        let open = open.clone();
        let tag = tag.to_owned();
        cx.spawn(async move |cx| {
            let sent = answer.await.is_ok();
            cx.update(|cx| {
                if !sent {
                    open(&tag, cx);
                }
                forget(cx, &tag);
            });
        })
        .detach();
    };
    #[cfg(target_os = "linux")]
    {
        let (clicked, events) = flume::unbounded();
        cx.default_global::<Notifications>().sender = Some(linux::start(clicked));
        cx.spawn(async move |_, cx| {
            while let Ok((tag, button)) = events.recv_async().await {
                cx.update(|cx| activate(&tag, button, cx));
            }
        })
        .detach();
    }
    #[cfg(not(target_os = "linux"))]
    cx.on_system_notification_response(move |response, cx| {
        let button = match response.action_id.as_deref() {
            None => Button::Open,
            Some("allow") => Button::Allow,
            Some("deny") => Button::Deny,
            Some(_) => return,
        };
        activate(&response.tag, button, cx)
    });
}
