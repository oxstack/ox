//! Bounded LRU cache for rendered conversation markdown states.
//!
//! Keeps recently visible messages' parsed markdown and layout state across
//! frames and invalidates cleanly whenever theme polarity or text scale changes.

use ox_desk_core::transcript::ItemKey;
use std::collections::VecDeque;

pub(crate) const CAPACITY: usize = 48;
pub(crate) const SCROLLABLE_THRESHOLD_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StyleKey {
    pub(crate) dark: bool,
    pub(crate) font_bits: u32,
}

pub(crate) struct CachedMarkdown<T> {
    pub(crate) key: ItemKey,
    pub(crate) revision: u64,
    pub(crate) scrollable: bool,
    pub(crate) state: T,
}

pub(crate) struct MarkdownCache<T> {
    style: Option<StyleKey>,
    entries: VecDeque<CachedMarkdown<T>>,
}

impl<T> Default for MarkdownCache<T> {
    fn default() -> Self {
        Self {
            style: None,
            entries: VecDeque::new(),
        }
    }
}

impl<T> MarkdownCache<T> {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn should_scroll(text_len: usize) -> bool {
        text_len >= SCROLLABLE_THRESHOLD_BYTES
    }

    fn sync_style(&mut self, style: StyleKey) {
        if self.style != Some(style) {
            self.entries.clear();
            self.style = Some(style);
        }
    }

    pub(crate) fn take(&mut self, style: StyleKey, key: &ItemKey) -> Option<CachedMarkdown<T>> {
        self.sync_style(style);
        self.entries
            .iter()
            .position(|entry| &entry.key == key)
            .and_then(|index| self.entries.remove(index))
    }

    pub(crate) fn put(&mut self, style: StyleKey, entry: CachedMarkdown<T>) {
        self.sync_style(style);
        if let Some(index) = self.entries.iter().position(|old| old.key == entry.key) {
            self.entries.remove(index);
        }
        self.entries.push_front(entry);
        self.entries.truncate(CAPACITY);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: usize) -> ItemKey {
        ItemKey {
            turn: "t1".into(),
            item: format!("item-{n}"),
        }
    }

    fn style(dark: bool, font: f32) -> StyleKey {
        StyleKey {
            dark,
            font_bits: font.to_bits(),
        }
    }

    #[test]
    fn lru_reuses_entries_and_evicts_oldest_beyond_capacity() {
        let mut cache = MarkdownCache::<usize>::default();
        let s = style(true, 15.0);
        for i in 0..CAPACITY {
            cache.put(
                s,
                CachedMarkdown {
                    key: key(i),
                    revision: 1,
                    scrollable: false,
                    state: i,
                },
            );
        }
        assert_eq!(cache.len(), CAPACITY);

        // Touch item 0 so item 1 becomes the oldest entry.
        let mut hit = cache.take(s, &key(0)).expect("item 0 cached");
        assert_eq!(hit.state, 0);
        assert_eq!(hit.revision, 1);
        assert!(!hit.scrollable);
        hit.revision = 2;
        hit.scrollable = true;
        cache.put(s, hit);

        // Inserting one more evicts item 1, not item 0.
        cache.put(
            s,
            CachedMarkdown {
                key: key(CAPACITY),
                revision: 1,
                scrollable: false,
                state: CAPACITY,
            },
        );
        assert_eq!(cache.len(), CAPACITY);
        assert!(cache.take(s, &key(1)).is_none());
        let reused = cache.take(s, &key(0)).expect("item 0 still cached");
        assert_eq!(reused.state, 0);
        assert_eq!(reused.revision, 2);
        assert!(reused.scrollable);
    }

    #[test]
    fn theme_or_font_scale_change_invalidates_cached_states() {
        let mut cache = MarkdownCache::<&'static str>::default();
        let dark_default = style(true, 15.0);
        cache.put(
            dark_default,
            CachedMarkdown {
                key: key(0),
                revision: 3,
                scrollable: false,
                state: "rendered",
            },
        );
        assert_eq!(cache.len(), 1);

        // Light mode invalidates.
        assert!(cache.take(style(false, 15.0), &key(0)).is_none());
        assert_eq!(cache.len(), 0);

        cache.put(
            style(false, 15.0),
            CachedMarkdown {
                key: key(0),
                revision: 3,
                scrollable: false,
                state: "light",
            },
        );
        // Larger text size invalidates.
        assert!(cache.take(style(false, 18.0), &key(0)).is_none());
        assert_eq!(cache.len(), 0);

        cache.put(
            style(false, 18.0),
            CachedMarkdown {
                key: key(0),
                revision: 4,
                scrollable: false,
                state: "large",
            },
        );
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn scrollable_threshold_activates_at_16_kib() {
        assert!(!MarkdownCache::<()>::should_scroll(
            SCROLLABLE_THRESHOLD_BYTES - 1
        ));
        assert!(MarkdownCache::<()>::should_scroll(
            SCROLLABLE_THRESHOLD_BYTES
        ));
        assert!(MarkdownCache::<()>::should_scroll(
            SCROLLABLE_THRESHOLD_BYTES + 1024
        ));
    }
}
