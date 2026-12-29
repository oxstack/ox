//! What Settings has to say, kept with the page it belongs to. A save can
//! finish after the operator moved on: its result waits on the page that
//! started it, and the rail marks that page.
use super::Page;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Notice {
    pub(super) text: String,
    pub(super) error: bool,
    /// Where a failure on this computer happened, for its error report. None
    /// for a failure the host reported.
    pub(super) local: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Notices {
    pages: HashMap<Page, Notice>,
    /// The settings files could not be read, or hold values OX cannot use.
    /// Every page is built from them, so every page says so.
    pub(super) unreadable: Option<String>,
}

impl Notices {
    pub(super) fn say(&mut self, page: Page, text: impl Into<String>) {
        let text = text.into();
        if text.is_empty() {
            self.pages.remove(&page);
            return;
        }
        self.pages.insert(
            page,
            Notice {
                text,
                error: false,
                local: None,
            },
        );
    }

    pub(super) fn fail(&mut self, page: Page, text: String, local: Option<&'static str>) {
        self.pages.insert(
            page,
            Notice {
                text,
                error: true,
                local,
            },
        );
    }

    pub(super) fn clear(&mut self, page: Page) {
        self.pages.remove(&page);
    }

    pub(super) fn get(&self, page: Page) -> Option<&Notice> {
        self.pages.get(&page)
    }

    pub(super) fn failed(&self, page: Page) -> bool {
        self.pages.get(&page).is_some_and(|notice| notice.error)
    }

    /// Leaving a page answers what it said; only a failure waits for a return.
    pub(super) fn leave(&mut self, page: Page) {
        if !self.failed(page) {
            self.clear(page);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_stays_with_the_page_it_belongs_to() {
        let mut notices = Notices::default();
        notices.say(Page::Favorites, "Model catalog updated.");
        assert!(notices.get(Page::Hosts).is_none());
        assert_eq!(
            notices.get(Page::Favorites).unwrap().text,
            "Model catalog updated."
        );
        notices.leave(Page::Favorites);
        assert!(notices.get(Page::Favorites).is_none());
    }

    #[test]
    fn a_failure_waits_on_its_page_until_it_is_dismissed() {
        let mut notices = Notices::default();
        notices.fail(Page::Providers, "Changed on disk.".into(), None);
        notices.leave(Page::Providers);
        assert!(notices.failed(Page::Providers));
        assert!(!notices.failed(Page::Search));
        notices.clear(Page::Providers);
        assert!(!notices.failed(Page::Providers));
    }
}
