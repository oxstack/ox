//! The fixed Settings rail: four arcade groups, the label filter, and the save
//! status the header shows while a background save runs.
use super::Page;
use crate::appearance::{Palette, Step};
use crate::kit::{CHOICE_HEIGHT, CONTROL_RADIUS, SPACE_S};
use gpui::{prelude::*, *};
use gpui_component::{Selectable as _, button::Button};

/// One option of a settings choice: the same control everywhere in the app.
pub(super) use crate::kit::choice_button as segmented_button;

/// A fixed-width rail item: full width, selected with a raised surface and an
/// accent keyline on its leading edge.
pub(super) fn nav_rail_item(
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    mark: Option<(&'static str, u32)>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let spoken = match mark {
        Some((state, _)) => format!("{label}, {state}").into(),
        None => label.clone(),
    };
    crate::kit::nav_row(id, spoken, CHOICE_HEIGHT, true, click)
        .px(px(SPACE_S + 2.))
        .flex_shrink_0()
        .selected(selected)
        .border_l_2()
        .border_color(if selected {
            Hsla::from(rgb(p.accent))
        } else {
            transparent_black()
        })
        .when_some(selected.then(|| rgb(p.raised)), |b, bg| b.bg(bg))
        .text_color(rgb(if selected { p.fg } else { p.muted }))
        .when(selected, |b| b.font_weight(FontWeight::MEDIUM))
        .child(
            crate::kit::row()
                .w_full()
                .min_w_0()
                .gap(px(SPACE_S))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(p.text(Step::Ui))
                        .child(label),
                )
                .children(mark.map(|(_, color)| {
                    div()
                        .size(px(6.))
                        .flex_shrink_0()
                        .rounded(px(1.))
                        .bg(rgb(color))
                })),
        )
}

/// One entry in the fixed Settings rail, with words that find it in the filter.
#[derive(Clone, Copy)]
pub(crate) struct RailEntry {
    pub(crate) page: Page,
    pub(crate) title: &'static str,
    pub(crate) keywords: &'static str,
}

const fn rail(page: Page, title: &'static str, keywords: &'static str) -> RailEntry {
    RailEntry {
        page,
        title,
        keywords,
    }
}

pub(crate) const RAIL_GROUPS: &[(&str, &[RailEntry])] = &[
    (
        "HOST & FLEET",
        &[
            rail(
                Page::Hosts,
                "Hosts",
                "hosts fleet pairing computers headless background login service install file previews outside workspace repository hooks codeox sha256 name labels worker links push alerts sandbox revoke forget api keys send",
            ),
            rail(
                Page::Remote,
                "Remote access",
                "remote phone access headless background login service install relay pair invitation devices revoke expiry terminal qr",
            ),
            rail(
                Page::Sessions,
                "Sessions",
                "sessions idle timeout processes workers ceiling limits sandbox titles",
            ),
            rail(
                Page::About,
                "Updates & about",
                "updates about version release channel path cli command credits",
            ),
        ],
    ),
    (
        "ACCOUNTS & MODELS",
        &[
            rail(
                Page::Accounts,
                "Accounts",
                "accounts sign in chatgpt claude antigravity subscription prompt cache ttl compaction",
            ),
            rail(
                Page::Providers,
                "Providers & models",
                "providers models endpoints routes",
            ),
            rail(
                Page::Credentials,
                "API keys",
                "api keys credentials secrets",
            ),
            rail(
                Page::Favorites,
                "Starred models",
                "starred favorites models catalog",
            ),
            rail(Page::Search, "Web search", "web search brave"),
        ],
    ),
    (
        "WORKSPACE",
        &[
            rail(
                Page::Behavior,
                "Appearance & input",
                "appearance theme text size input weather motion animation font enter terminal option alt multiline paste worktree removal all hosts overview sidebar scope recent window rows order reorder sort",
            ),
            rail(
                Page::Notifications,
                "Notifications",
                "notifications alerts lock screen titles details",
            ),
            rail(
                Page::NewThreads,
                "New threads",
                "new threads default route model starting mode permission approval yolo auto-review read only workspace worker requests",
            ),
            rail(Page::Memory, "Memory", "memory project"),
        ],
    ),
    (
        "ADVANCED",
        &[
            rail(
                Page::Advanced,
                "Advanced configuration",
                "advanced configuration config file",
            ),
            rail(
                Page::Legacy,
                "Legacy Codex provider",
                "legacy codex provider",
            ),
        ],
    ),
];

pub(crate) fn page_title(page: Page) -> &'static str {
    RAIL_GROUPS
        .iter()
        .flat_map(|(_, entries)| *entries)
        .find(|entry| entry.page == page)
        .map_or("Settings", |entry| entry.title)
}

/// One setting the filter finds by name. Choosing it opens the page and marks
/// the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SearchField {
    SendMessages,
    SharedRewind,
    DuringTurn,
    OptionKey,
    MultilinePaste,
    WorktreeRemoval,
    Theme,
    Font,
    Motion,
    AllHosts,
    ExternalEditor,
    Weather,
    PairPhone,
    PairedDevices,
    Relay,
    PairingExpiry,
    WorkerLinks,
    FilePreviews,
    WorktreeHooks,
    RemoteSshAlias,
    HostName,
    Startup,
    PushAlerts,
    IdleSessions,
    SessionTitles,
    WorkerCeiling,
    Updates,
    CommandLine,
    StartingMode,
    DefaultRoute,
    WorkerRequests,
    CacheTtlCompaction,
}

impl SearchField {
    pub(crate) const ALL: [Self; 32] = [
        Self::SendMessages,
        Self::SharedRewind,
        Self::DuringTurn,
        Self::OptionKey,
        Self::MultilinePaste,
        Self::WorktreeRemoval,
        Self::Theme,
        Self::Font,
        Self::Motion,
        Self::AllHosts,
        Self::ExternalEditor,
        Self::Weather,
        Self::PairPhone,
        Self::PairedDevices,
        Self::Relay,
        Self::PairingExpiry,
        Self::WorkerLinks,
        Self::FilePreviews,
        Self::WorktreeHooks,
        Self::RemoteSshAlias,
        Self::HostName,
        Self::Startup,
        Self::PushAlerts,
        Self::IdleSessions,
        Self::SessionTitles,
        Self::WorkerCeiling,
        Self::Updates,
        Self::CommandLine,
        Self::StartingMode,
        Self::DefaultRoute,
        Self::WorkerRequests,
        Self::CacheTtlCompaction,
    ];

    /// The name the page shows, the page, and other words that find it.
    const fn entry(self) -> (&'static str, Page, &'static str) {
        match self {
            Self::SharedRewind => (
                "Allow rewind in shared checkouts",
                Page::Behavior,
                "checkpoint restore files",
            ),
            Self::DuringTurn => (
                "During a turn",
                Page::Behavior,
                "queue next steer now follow-up",
            ),
            Self::SendMessages => (
                "Send messages",
                Page::Behavior,
                "enter return shift newline composer key",
            ),
            Self::OptionKey => (
                "Terminal Option key",
                Page::Behavior,
                "alt meta compose keyboard",
            ),
            Self::MultilinePaste => (
                "Unbracketed multiline paste",
                Page::Behavior,
                "terminal confirm clipboard",
            ),
            Self::WorktreeRemoval => (
                "Remove a worktree holding local files",
                Page::Behavior,
                "ask first removal confirm delete checkout",
            ),
            Self::Theme => (
                "Theme",
                Page::Behavior,
                "light dark color appearance system",
            ),
            Self::Font => ("Text size", Page::Behavior, "font larger smaller zoom"),
            Self::Motion => ("Animation", Page::Behavior, "reduce motion"),
            Self::AllHosts => (
                "All hosts overview",
                Page::Behavior,
                "sidebar scope recent window rows order reorder sort",
            ),
            Self::ExternalEditor => (
                "External editor",
                Page::Behavior,
                "ide open line column zed vscode cursor neovim rustrover xcode",
            ),
            Self::Weather => (
                "Live weather",
                Page::Behavior,
                "forecast location coordinates timezone",
            ),
            Self::PairPhone => ("Pair a device", Page::Remote, "phone scan qr code"),
            Self::PairedDevices => ("Paired devices", Page::Remote, "revoke unpair rename"),
            Self::Relay => ("Relay", Page::Remote, "iroh connection server"),
            Self::PairingExpiry => ("Pairing expiry", Page::Remote, "expire days unused"),
            Self::WorkerLinks => ("Worker links", Page::Hosts, "delegate remote workers grant"),
            Self::FilePreviews => (
                "Previews outside workspaces",
                Page::Hosts,
                "file image html",
            ),
            Self::WorktreeHooks => (
                "Repository hooks",
                Page::Hosts,
                "codeox trust automatic setup cleanup sha256 approve scripts",
            ),
            Self::RemoteSshAlias => (
                "Remote SSH alias",
                Page::Hosts,
                "ssh remote uri jump target",
            ),
            Self::HostName => ("Host name and labels", Page::Hosts, "rename computer"),
            Self::Startup => (
                "Start at login",
                Page::Hosts,
                "background host launch boot automatically",
            ),
            Self::PushAlerts => (
                "Phone push alerts",
                Page::Hosts,
                "notifications apns service",
            ),
            Self::IdleSessions => (
                "End idle sessions",
                Page::Sessions,
                "timeout minutes hours reaper never",
            ),
            Self::SessionTitles => (
                "Automatic session titles",
                Page::Sessions,
                "generate names thread",
            ),
            Self::WorkerCeiling => (
                "Terminal worker permission ceiling",
                Page::Sessions,
                "limit yolo maximum",
            ),
            Self::Updates => (
                "OX updates",
                Page::About,
                "automatic manual install version channel stable dev",
            ),
            Self::CommandLine => ("The ox command", Page::About, "path terminal cli shell"),
            Self::StartingMode => (
                "Starting mode",
                Page::NewThreads,
                "default permission approval yolo auto-review read only write",
            ),
            Self::DefaultRoute => ("Default model", Page::NewThreads, "route new thread"),
            Self::WorkerRequests => (
                "Worker requests",
                Page::NewThreads,
                "parent agent answers approvals",
            ),
            Self::CacheTtlCompaction => (
                "Prompt-cache TTL compaction",
                Page::Accounts,
                "tokens compact suggestion chip expiry",
            ),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        self.entry().0
    }

    pub(crate) fn page(self) -> Page {
        self.entry().1
    }

    pub(crate) fn keywords(self) -> &'static str {
        self.entry().2
    }

    /// Whether this computer shows the setting at all.
    pub(crate) fn offered(self) -> bool {
        self != Self::OptionKey || cfg!(target_os = "macos")
    }

    pub(super) fn matches(self, filter: &str) -> bool {
        let (label, _, keywords) = self.entry();
        let label = label.to_lowercase();
        !filter.trim().is_empty()
            && filter
                .split_whitespace()
                .all(|word| label.contains(word) || keywords.contains(word))
    }
}

/// Something the filter finds: a page, or one setting on a page.
#[derive(Clone, Copy)]
pub(super) enum Hit {
    Page(RailEntry),
    Field(SearchField),
}

impl Hit {
    pub(super) fn is_page(self, page: Page) -> bool {
        matches!(self, Self::Page(entry) if entry.page == page)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Page(entry) => entry.title,
            Self::Field(field) => field.label(),
        }
    }

    /// Lower comes first: the name itself, then names with every word, then what
    /// only other words find. A page wins by name; a setting is the closer answer
    /// to another word.
    fn rank(self, filter: &str) -> u8 {
        let title = self.title().to_lowercase();
        let page = matches!(self, Self::Page(_));
        if title == filter.trim() {
            u8::from(!page)
        } else if filter.split_whitespace().all(|word| title.contains(word)) {
            2 + u8::from(!page)
        } else {
            4 + u8::from(page)
        }
    }
}

/// Every page and setting a lowercase filter finds, best first. The rail lists
/// them in this order and Enter opens the first.
pub(super) fn search(filter: &str, available: impl Fn(Page) -> bool) -> Vec<Hit> {
    if filter.trim().is_empty() {
        return vec![];
    }
    let pages = RAIL_GROUPS
        .iter()
        .flat_map(|(_, entries)| *entries)
        .filter(|entry| rail_matches(**entry, filter) && available(entry.page))
        .map(|entry| Hit::Page(*entry));
    let fields = SearchField::ALL
        .into_iter()
        .filter(|field| field.matches(filter) && field.offered() && available(field.page()))
        .map(Hit::Field);
    let mut found: Vec<_> = pages.chain(fields).collect();
    found.sort_by_key(|hit| hit.rank(filter));
    found
}

pub(super) fn rail_matches(item: RailEntry, filter: &str) -> bool {
    let title = item.title.to_lowercase();
    filter
        .split_whitespace()
        .all(|word| title.contains(word) || item.keywords.contains(word))
}

/// The rail groups that survive the filter. The active page stays reachable even
/// when its own words do not match, so filtering cannot hide where you are.
pub(super) fn visible_rail(
    filter: &str,
    active: Page,
    available: impl Fn(Page) -> bool,
) -> Vec<(&'static str, Vec<RailEntry>)> {
    RAIL_GROUPS
        .iter()
        .filter_map(|(group, items)| {
            let items: Vec<RailEntry> = items
                .iter()
                .copied()
                .filter(|item| available(item.page))
                .filter(|item| item.page == active || rail_matches(*item, filter))
                .collect();
            (!items.is_empty()).then_some((*group, items))
        })
        .collect()
}

pub(super) fn settings_loading_text(initial_loading: bool) -> Option<&'static str> {
    initial_loading.then_some("Loading settings…")
}

/// What the background work the header's pill reports is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Activity {
    Reading,
    Saving,
    Testing,
}

/// The header's one status: work in flight, then a page with edits still to
/// save, then the last save.
pub(super) fn settings_pill(
    p: Palette,
    activity: Option<Activity>,
    unsaved: bool,
    saved: bool,
) -> Option<(&'static str, u32)> {
    if let Some(activity) = activity {
        let label = match activity {
            Activity::Reading => "LOADING",
            Activity::Saving => "SYNCING",
            Activity::Testing => "TESTING",
        };
        Some((label, p.warning))
    } else if unsaved {
        Some(("UNSAVED", p.warning))
    } else if saved {
        Some(("SAVED", p.success))
    } else {
        None
    }
}

pub(super) fn form_input(
    editor: &Entity<gpui_component::input::InputState>,
    disabled: bool,
) -> Div {
    div()
        .h(px(crate::kit::CONTROL_HEIGHT))
        .rounded(px(CONTROL_RADIUS))
        .overflow_hidden()
        .child(gpui_component::input::Input::new(editor).disabled(disabled))
}

pub(super) fn rail_heading(p: Palette, title: &'static str) -> Div {
    crate::kit::row()
        .flex_shrink_0()
        .gap_2()
        .pt_2()
        .pb_1()
        .child(div().w(px(12.)).h(px(2.)).flex_shrink_0().bg(rgb(p.accent)))
        .child(
            div()
                .font_family(crate::appearance::LABEL_FONT)
                .text_size(p.text(Step::Label))
                .text_color(rgb(p.quiet()))
                .child(title),
        )
}

pub(super) fn settings_status_pill(p: Palette, label: &'static str, color: u32) -> Div {
    crate::kit::row()
        .gap(px(6.))
        .px(px(8.))
        .py(px(2.))
        .rounded(px(crate::kit::CONTROL_RADIUS))
        .bg(rgb(crate::appearance::mix(p.panel, color, 16)))
        .border_1()
        .border_color(rgb(crate::appearance::mix(p.line, color, 45)))
        .child(
            div()
                .size(px(6.))
                .flex_shrink_0()
                .rounded(px(1.))
                .bg(rgb(color)),
        )
        .child(
            div()
                .font_family(crate::appearance::LABEL_FONT)
                .text_size(p.text(Step::Label))
                .text_color(rgb(color))
                .child(label),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        Activity, Hit, Page, RailEntry, SearchField, page_title, search, settings_loading_text,
        settings_pill, visible_rail,
    };

    fn all(_: Page) -> bool {
        true
    }

    fn without_legacy(page: Page) -> bool {
        page != Page::Legacy
    }

    fn item_titles(groups: &[(&'static str, Vec<RailEntry>)]) -> String {
        groups
            .iter()
            .flat_map(|(_, items)| items.iter().map(|item| item.title))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    fn group_names(groups: &[(&'static str, Vec<RailEntry>)]) -> String {
        groups
            .iter()
            .map(|(group, _)| *group)
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn task_language_finds_the_field_and_its_settings_page() {
        for (query, field, page) in [
            ("font", SearchField::Font, Page::Behavior),
            ("pair phone", SearchField::PairPhone, Page::Remote),
            ("start at login", SearchField::Startup, Page::Hosts),
            ("default model", SearchField::DefaultRoute, Page::NewThreads),
            ("all hosts", SearchField::AllHosts, Page::Behavior),
            ("recent rows", SearchField::AllHosts, Page::Behavior),
            ("reorder", SearchField::AllHosts, Page::Behavior),
            ("sort hosts", SearchField::AllHosts, Page::Behavior),
            ("host order", SearchField::AllHosts, Page::Behavior),
            ("idle sessions", SearchField::IdleSessions, Page::Sessions),
            ("worktree", SearchField::WorktreeRemoval, Page::Behavior),
            ("starting mode", SearchField::StartingMode, Page::NewThreads),
            ("ox updates", SearchField::Updates, Page::About),
            ("relay", SearchField::Relay, Page::Remote),
            ("revoke", SearchField::PairedDevices, Page::Remote),
            ("reduce motion", SearchField::Motion, Page::Behavior),
            ("zed", SearchField::ExternalEditor, Page::Behavior),
            ("ssh", SearchField::RemoteSshAlias, Page::Hosts),
            ("repository hooks", SearchField::WorktreeHooks, Page::Hosts),
            (
                "ttl compaction",
                SearchField::CacheTtlCompaction,
                Page::Accounts,
            ),
        ] {
            assert_eq!(
                SearchField::ALL
                    .into_iter()
                    .filter(|f| f.matches(query))
                    .count(),
                1,
                "{query}"
            );
            assert!(field.matches(query));
            assert_eq!(field.page(), page);
        }
        assert!(!SearchField::Font.matches(""));
        assert!(!SearchField::PairPhone.matches("pair worker"));
    }

    #[test]
    fn rail_groups_keep_the_four_arcade_sections_in_order() {
        let groups = visible_rail("", Page::Hosts, all);
        assert_eq!(
            group_names(&groups),
            "HOST & FLEET | ACCOUNTS & MODELS | WORKSPACE | ADVANCED"
        );
        assert_eq!(
            item_titles(&groups),
            "Hosts | Remote access | Sessions | Updates & about | Accounts | Providers & models | API keys | \
             Starred models | Web search | Appearance & input | Notifications | New threads | \
             Memory | Advanced configuration | Legacy Codex provider"
        );
    }

    #[test]
    fn rail_filter_matches_labels_and_keywords_and_keeps_the_active_page() {
        let brave = visible_rail("brave", Page::Hosts, all);
        assert_eq!(group_names(&brave), "HOST & FLEET | ACCOUNTS & MODELS");
        assert_eq!(item_titles(&brave), "Hosts | Web search");

        let provider = visible_rail("provider", Page::Hosts, all);
        assert_eq!(
            group_names(&provider),
            "HOST & FLEET | ACCOUNTS & MODELS | ADVANCED"
        );
        assert_eq!(
            item_titles(&provider),
            "Hosts | Providers & models | Legacy Codex provider"
        );

        let active = visible_rail("nothing", Page::Memory, all);
        assert_eq!(group_names(&active), "WORKSPACE");
        assert_eq!(item_titles(&active), "Memory");
    }

    #[test]
    fn rail_omits_pages_the_host_does_not_offer() {
        let groups = visible_rail("", Page::Hosts, without_legacy);
        assert!(
            !groups
                .iter()
                .flat_map(|(_, items)| items)
                .any(|item| item.page == Page::Legacy)
        );
    }

    #[test]
    fn saving_never_wipes_the_page_and_reports_a_status_pill() {
        let p = crate::appearance::Palette::house(false);
        assert!(settings_loading_text(true).is_some());
        assert!(settings_loading_text(false).is_none());
        assert!(settings_pill(p, None, false, false).is_none());
        let label =
            |activity, unsaved, saved| settings_pill(p, activity, unsaved, saved).unwrap().0;
        assert_eq!(label(Some(Activity::Saving), true, false), "SYNCING");
        assert_eq!(label(Some(Activity::Reading), false, false), "LOADING");
        assert_eq!(label(None, true, true), "UNSAVED");
        assert_eq!(label(None, false, true), "SAVED");
    }

    #[test]
    fn every_setting_the_filter_names_lives_on_a_page_the_rail_lists() {
        for (i, field) in SearchField::ALL.into_iter().enumerate() {
            assert_ne!(page_title(field.page()), "Settings", "{field:?}");
            assert!(field.matches(&field.label().to_lowercase()), "{field:?}");
            assert!(!SearchField::ALL[..i].contains(&field), "{field:?} twice");
        }
    }

    #[test]
    fn the_name_typed_is_the_first_answer() {
        let titles = |query: &str| {
            search(query, all)
                .into_iter()
                .map(Hit::title)
                .collect::<Vec<_>>()
        };
        let first = |query: &str| titles(query)[0];
        // Pages by name, before settings that share the word.
        assert_eq!(titles("hosts")[..2], ["Hosts", "All hosts overview"]);
        assert_eq!(
            titles("notifications"),
            ["Notifications", "Phone push alerts"]
        );
        assert_eq!(first("rewind"), "Allow rewind in shared checkouts");
        assert_eq!(first("sessions"), "Sessions");
        assert_eq!(first("updates"), "Updates & about");
        // Settings by name, and by words only their keywords have.
        assert_eq!(first("starting mode"), "Starting mode");
        assert_eq!(first("theme"), "Theme");
        assert_eq!(first("font"), "Text size");
        assert_eq!(first("brave"), "Web search");
        assert!(titles("  ").is_empty());
        assert!(titles("no such setting").is_empty());
        assert!(
            !search("legacy", without_legacy)
                .iter()
                .any(|hit| hit.is_page(Page::Legacy))
        );
    }

    #[test]
    fn moved_settings_are_found_only_where_they_are() {
        let page = |query: &str| {
            item_titles(&visible_rail(query, Page::Legacy, |page| {
                page != Page::Legacy
            }))
        };
        assert_eq!(page("updates"), "Updates & about");
        assert_eq!(page("idle"), "Sessions");
        assert_eq!(page("yolo"), "New threads");
        assert_eq!(page("worktree"), "Appearance & input");
    }
}
