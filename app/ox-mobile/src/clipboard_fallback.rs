//! Text Android's clipboard would not take.
//!
//! `ClipboardManager` receives text through Binder, whose transaction buffer
//! is shared and about 1 MB. Text over that limit stays here, so copying it
//! and pasting it inside OX still works. The system clipboard's timestamp
//! tells when something newer was copied, here or in another app.

#[derive(Default)]
pub(crate) struct Fallback(Option<Kept>);

struct Kept {
    text: String,
    /// The system clipboard's timestamp when the text was refused.
    stamp: i64,
}

impl Fallback {
    pub(crate) fn keep(&mut self, text: String, stamp: i64) {
        self.0 = Some(Kept { text, stamp });
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    /// The kept text while it is still the latest copy. `stamp` is only read
    /// when there is something to compare.
    pub(crate) fn latest(&mut self, stamp: impl FnOnce() -> i64) -> Option<String> {
        let kept = self.0.as_ref()?;
        if stamp() == kept.stamp {
            return Some(kept.text.clone());
        }
        self.0 = None;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Fallback;

    #[test]
    fn refused_text_is_pasted_until_something_newer_is_copied() {
        let mut fallback = Fallback::default();
        assert_eq!(fallback.latest(|| unreachable!("nothing to compare")), None);

        fallback.keep("large".into(), 7);
        assert_eq!(fallback.latest(|| 7).as_deref(), Some("large"));
        assert_eq!(fallback.latest(|| 7).as_deref(), Some("large"));
        // Another app copied something; its text is the one to paste.
        assert_eq!(fallback.latest(|| 8), None);
        assert_eq!(fallback.latest(|| 7), None);

        fallback.keep("large".into(), 8);
        fallback.clear();
        assert_eq!(fallback.latest(|| 8), None);
    }
}
