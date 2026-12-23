//! Unsaved routine edits, and the saves the host has not answered yet.
//!
//! Both outlive the screen they came from: a form can be left by Back, by a
//! notification or by another host while its save is on the way. A form the
//! host has saved must not come back as an unsaved draft, because saving a new
//! routine twice creates two.

/// Which routine an edit belongs to: the host, the project the list was open
/// for, and the routine, or none for a new one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct DraftKey {
    pub(crate) pairing: String,
    pub(crate) project: Option<String>,
    pub(crate) routine: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SaveAnswer {
    Saved,
    /// The host answered and did not save it.
    Refused,
    /// No answer arrived. The host may have saved it.
    Unknown,
}

pub(crate) struct RoutineDrafts<D> {
    kept: Vec<(DraftKey, D)>,
    saving: Vec<DraftKey>,
    unconfirmed: Vec<DraftKey>,
}

impl<D> Default for RoutineDrafts<D> {
    fn default() -> Self {
        Self {
            kept: Vec::new(),
            saving: Vec::new(),
            unconfirmed: Vec::new(),
        }
    }
}

impl<D> RoutineDrafts<D> {
    pub(crate) fn keep(&mut self, key: DraftKey, draft: D) {
        self.kept.retain(|(kept, _)| *kept != key);
        self.kept.push((key, draft));
    }

    pub(crate) fn has(&self, key: &DraftKey) -> bool {
        self.kept.iter().any(|(kept, _)| kept == key)
    }

    pub(crate) fn take(&mut self, key: &DraftKey) -> Option<D> {
        let index = self.kept.iter().position(|(kept, _)| kept == key)?;
        Some(self.kept.remove(index).1)
    }

    pub(crate) fn save_sent(&mut self, key: DraftKey) {
        self.unconfirmed.retain(|sent| *sent != key);
        self.saving.push(key);
    }

    pub(crate) fn save_answered(&mut self, key: &DraftKey, answer: SaveAnswer) {
        self.saving.retain(|sent| sent != key);
        match answer {
            SaveAnswer::Saved => self.kept.retain(|(kept, _)| kept != key),
            SaveAnswer::Refused => {}
            SaveAnswer::Unknown => self.unconfirmed.push(key.clone()),
        }
    }

    /// Whether this edit was sent and has no answer yet.
    pub(crate) fn saving(&self, key: &DraftKey) -> bool {
        self.saving.contains(key)
    }

    /// Whether the host may already hold this edit.
    pub(crate) fn unconfirmed(&self, key: &DraftKey) -> bool {
        self.unconfirmed.contains(key)
    }

    /// The person threw this edit away.
    pub(crate) fn discard(&mut self, key: &DraftKey) {
        self.kept.retain(|(kept, _)| kept != key);
        self.unconfirmed.retain(|sent| sent != key);
    }

    /// Drop the unsaved edits of a pairing that was removed.
    pub(crate) fn forget_pairing(&mut self, pairing: &str) {
        self.kept.retain(|(key, _)| key.pairing != pairing);
        self.unconfirmed.retain(|key| key.pairing != pairing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_routine(pairing: &str) -> DraftKey {
        DraftKey {
            pairing: pairing.into(),
            project: None,
            routine: None,
        }
    }

    #[test]
    fn a_save_that_lands_after_its_form_was_left_leaves_no_draft_to_save_again() {
        let mut drafts = RoutineDrafts::default();
        let key = new_routine("studio");
        // A notification took the person away while Save was on its way.
        drafts.save_sent(key.clone());
        drafts.keep(key.clone(), "nightly");
        drafts.keep(new_routine("laptop"), "weekly");
        assert!(drafts.saving(&key), "it cannot be saved a second time yet");
        drafts.save_answered(&key, SaveAnswer::Saved);
        assert!(!drafts.has(&key));
        assert!(!drafts.saving(&key));
        assert!(drafts.has(&new_routine("laptop")));
    }

    #[test]
    fn a_save_without_an_answer_keeps_the_draft_and_says_so_until_the_next_save() {
        let mut drafts = RoutineDrafts::default();
        let key = new_routine("studio");
        drafts.save_sent(key.clone());
        drafts.keep(key.clone(), "nightly");
        drafts.save_answered(&key, SaveAnswer::Unknown);
        assert_eq!(drafts.take(&key), Some("nightly"));
        assert!(drafts.unconfirmed(&key));
        drafts.save_sent(key.clone());
        assert!(!drafts.unconfirmed(&key));
        drafts.save_answered(&key, SaveAnswer::Refused);
        assert!(!drafts.unconfirmed(&key));
        drafts.save_answered(&key, SaveAnswer::Unknown);
        drafts.discard(&key);
        assert!(!drafts.unconfirmed(&key), "a new form starts clean");
    }

    #[test]
    fn removing_a_host_drops_only_its_drafts() {
        let mut drafts = RoutineDrafts::default();
        drafts.keep(new_routine("studio"), 1);
        drafts.keep(new_routine("laptop"), 2);
        drafts.forget_pairing("studio");
        assert!(!drafts.has(&new_routine("studio")));
        assert_eq!(drafts.take(&new_routine("laptop")), Some(2));
    }
}
