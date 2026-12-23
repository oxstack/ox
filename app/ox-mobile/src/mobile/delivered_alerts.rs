//! Alerts already on the phone: which one the screen in front makes
//! unnecessary, and which ones have been answered since they arrived.
use super::{AppContext as _, Connection, Context, Mobile, Scope, Screen};
use crate::push;
use ox_host_web::approval_ref::ask_ref;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct DeliveredAlerts {
    /// The host and session list `waiting` was read from.
    source: Option<(u64, Scope)>,
    /// The references of the requests this host's open session waits on.
    waiting: HashSet<String>,
    /// Those of the conversation in front, which needs no banner.
    visible: Vec<String>,
}

impl Mobile {
    /// Follow the open session's requests. One that left was answered or
    /// withdrawn, so its alert asks for nothing any more.
    pub(super) fn follow_delivered_alerts(&mut self) {
        let Some(store) = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)
        else {
            // Nothing is known about the requests while the link is away.
            self.show_alerts_for_everything();
            return;
        };
        let owner = (self.screen == Screen::Conversation).then(|| self.owner());
        let mut waiting = HashSet::new();
        let mut visible = Vec::new();
        for ask in store.asks() {
            let Some(reference) = store.command_review_token(&ask.id).and_then(ask_ref) else {
                continue;
            };
            if owner == Some(ask.thread.as_deref()) {
                visible.push(reference.clone());
            }
            waiting.insert(reference);
        }
        let source = self.scope.clone().map(|scope| (self.pairing_epoch, scope));
        let alerts = &mut self.delivered_alerts;
        // Requests of a session list left behind are not answered by that.
        if alerts.source == source {
            for answered in alerts.waiting.difference(&waiting) {
                push::remove_delivered_request(answered);
            }
        } else {
            alerts.source = source;
        }
        alerts.waiting = waiting;
        if alerts.visible != visible {
            push::set_visible_requests(&visible);
            alerts.visible = visible;
        }
    }

    fn show_alerts_for_everything(&mut self) {
        if !self.delivered_alerts.visible.is_empty() {
            self.delivered_alerts.visible.clear();
            push::set_visible_requests(&[]);
        }
    }

    /// This host's whole list has just arrived. If nothing on it waits, every
    /// request it sent an alert for is settled.
    pub(super) fn clear_settled_alerts(&mut self, cx: &mut Context<Self>) {
        if self.catalog.approval_count() > 0 {
            return;
        }
        let (Some(pairing), Some(client)) = (self.pairing.clone(), self.client.as_ref()) else {
            return;
        };
        let identity = client.local_pairing_id().to_owned();
        cx.background_spawn(async move {
            if let Ok(Some(hint)) = crate::credentials::routing_hint(&pairing, &identity) {
                push::remove_delivered_requests_from(&hint);
            }
        })
        .detach();
    }
}
