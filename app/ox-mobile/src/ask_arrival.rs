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

#[cfg(test)]
mod tests {
    use super::AskArrival;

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
