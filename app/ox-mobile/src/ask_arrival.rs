//! Tells a request that arrives in the open conversation from one that was
//! already there when it was opened, so only the first is felt.

#[derive(Default)]
pub(crate) struct AskArrival {
    owner: Option<Option<String>>,
    ask: Option<String>,
}

impl AskArrival {
    /// Follow the open conversation and its request. Call this only while the
    /// host is connected: a lost link clears the request without an answer.
    pub(crate) fn observe(&mut self, owner: Option<&str>, ask: Option<String>) -> bool {
        let followed = self
            .owner
            .as_ref()
            .is_some_and(|known| known.as_deref() == owner);
        let arrived = followed && ask.is_some() && ask != self.ask;
        self.owner = Some(owner.map(str::to_owned));
        self.ask = ask;
        arrived
    }

    /// The conversation left the screen.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Keep a dismissed secret prompt dismissed across snapshot refreshes for as
/// long as that exact secret request ID remains in the raw pending asks list.
/// Once the host connects and reports pending asks without that request ID,
/// clear the dismissal so future secret requests open their sheet normally.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn reconcile_dismissed_secret_ask(
    dismissed: &mut Option<ox_desk_core::runtime::RequestId>,
    connected: bool,
    pending_asks: &[ox_desk_core::asks::Ask],
) {
    reconcile_dismissed_secret_id(
        dismissed,
        connected,
        pending_asks
            .iter()
            .map(|ask| (&ask.id, ask.secret_prompt().is_some())),
    );
}

fn reconcile_dismissed_secret_id<'a>(
    dismissed: &mut Option<ox_desk_core::runtime::RequestId>,
    connected: bool,
    pending: impl IntoIterator<Item = (&'a ox_desk_core::runtime::RequestId, bool)>,
) {
    if let Some(id) = dismissed.as_ref()
        && connected
        && !pending
            .into_iter()
            .any(|(ask_id, is_secret)| is_secret && ask_id == id)
    {
        *dismissed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{AskArrival, reconcile_dismissed_secret_id};
    use ox_desk_core::runtime::RequestId;

    #[test]
    fn dismissed_secret_ask_persists_across_refreshes_until_raw_pending_ask_resolves() {
        let other = RequestId::Text("other-ask".into());
        let sec1 = RequestId::Text("sec-1".into());
        let sec2 = RequestId::Text("sec-2".into());
        let mut dismissed = Some(sec1.clone());

        // Subsequent snapshot refreshes while `sec-1` is still pending must keep it dismissed!
        let still_pending = [(&other, false), (&sec1, true)];
        reconcile_dismissed_secret_id(&mut dismissed, true, still_pending);
        assert_eq!(dismissed.as_ref(), Some(&sec1));
        reconcile_dismissed_secret_id(&mut dismissed, true, still_pending);
        assert_eq!(dismissed.as_ref(), Some(&sec1));

        // Transient disconnect before reconnect snapshot does not wipe the dismissal early.
        reconcile_dismissed_secret_id(&mut dismissed, false, []);
        assert_eq!(dismissed.as_ref(), Some(&sec1));

        // Non-secret ask with the same ID or a new secret ask `sec-2` clears stale dismissal.
        reconcile_dismissed_secret_id(&mut dismissed, true, [(&sec2, true)]);
        assert_eq!(dismissed, None);
    }

    #[test]
    fn a_request_is_felt_once_when_it_arrives_in_the_open_conversation() {
        let ask = |id: &str| Some(id.to_owned());
        let mut arrival = AskArrival::default();
        assert!(!arrival.observe(Some("a"), None));
        assert!(arrival.observe(Some("a"), ask("1")));
        assert!(!arrival.observe(Some("a"), ask("1")));
        assert!(arrival.observe(Some("a"), ask("2")));
        // Another conversation already waits when it is opened.
        assert!(!arrival.observe(Some("b"), ask("3")));
        assert!(!arrival.observe(Some("b"), None));
        assert!(arrival.observe(Some("b"), ask("4")));
        // So does the first one when the user comes back to it.
        arrival.clear();
        assert!(!arrival.observe(Some("b"), ask("4")));
    }
}
