//! The fixed Settings rail: four arcade groups, the label filter, and the save
//! status the header shows while a background save runs.
use super::Page;
use crate::appearance::{Palette, Step};
use crate::kit::{CONTROL_RADIUS, ICON_SIZE, SPACE_S};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Selectable as _,
    button::{Button, ButtonVariants},
};

/// A segmented choice with one height for every state. The selected item is a
/// raised surface with an accent border; the others stay quiet. Unlike a pair of
/// primary and secondary buttons, selecting one does not move the row by 4 px.
pub(super) const SEGMENTED_HEIGHT: f32 = ICON_SIZE;

fn segmented_background(p: Palette, selected: bool) -> Option<Rgba> {
    selected.then(|| rgb(p.raised))
}

fn segmented_border(p: Palette, selected: bool) -> u32 {
    if selected { p.accent } else { p.line }
}

pub(super) fn segmented_button(
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let button = Button::new(id.clone())
        .ghost()
        .label(label.clone())
        .h(px(SEGMENTED_HEIGHT))
        .px(px(SPACE_S + 2.))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(rgb(segmented_border(p, selected)))
        .when_some(segmented_background(p, selected), |b, bg| b.bg(bg))
        .text_color(rgb(if selected { p.fg } else { p.muted }))
        .when(selected, |b| b.font_weight(FontWeight::MEDIUM))
        // Without this the hover style replaces the accent border until the pointer leaves.
        .selected(selected)
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click);
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}

/// A fixed-width rail item: full width, selected with a raised surface and an
/// accent keyline on its leading edge.
pub(super) fn nav_rail_item(
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    crate::kit::nav_row(id, label.clone(), SEGMENTED_HEIGHT, enabled, click)
        .px(px(SPACE_S + 2.))
        .flex_shrink_0()
        .selected(selected)
        .border_l_2()
        .border_color(if selected {
            Hsla::from(rgb(p.accent))
        } else {
            transparent_black()
        })
        .when_some(segmented_background(p, selected), |b, bg| b.bg(bg))
        .text_color(rgb(if selected { p.fg } else { p.muted }))
        .when(selected, |b| b.font_weight(FontWeight::MEDIUM))
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(p.text(Step::Ui))
                .child(label),
        )
}

/// One entry in the fixed Settings rail, with words that find it in the filter.
#[derive(Clone, Copy)]
pub(super) struct RailEntry {
    pub(super) page: Page,
    pub(super) title: &'static str,
    pub(super) keywords: &'static str,
}

const fn rail(page: Page, title: &'static str, keywords: &'static str) -> RailEntry {
    RailEntry {
        page,
        title,
        keywords,
    }
}

pub(super) const RAIL_GROUPS: &[(&str, &[RailEntry])] = &[
    (
        "HOST & FLEET",
        &[
            rail(
                Page::Hosts,
                "Hosts",
                "hosts fleet pairing computers headless background login service install file previews outside workspace",
            ),
            rail(
                Page::Remote,
                "Remote access",
                "remote phone access headless background login service install",
            ),
            rail(
                Page::Sessions,
                "Sessions",
                "sessions idle processes workers",
            ),
        ],
    ),
    (
        "ACCOUNTS & MODELS",
        &[
            rail(
                Page::Accounts,
                "Accounts",
                "accounts sign in chatgpt claude antigravity agents",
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
                "appearance theme text size input weather idle timeout updates titles motion animation font ceiling enter terminal option alt multiline paste all hosts overview sidebar scope recent window rows order reorder sort",
            ),
            rail(Page::Notifications, "Notifications", "notifications alerts"),
            rail(Page::NewThreads, "New threads", "new threads default route"),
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

pub(super) fn page_title(page: Page) -> &'static str {
    RAIL_GROUPS
        .iter()
        .flat_map(|(_, entries)| *entries)
        .find(|entry| entry.page == page)
        .map_or("Settings", |entry| entry.title)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchField {
    Font,
    PairPhone,
    Startup,
    DefaultRoute,
    AllHosts,
}

impl SearchField {
    pub(super) const ALL: [Self; 5] = [
        Self::Font,
        Self::PairPhone,
        Self::Startup,
        Self::DefaultRoute,
        Self::AllHosts,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Font => "Text size",
            Self::PairPhone => "Pair a device",
            Self::Startup => "Start at login",
            Self::DefaultRoute => "Default model",
            Self::AllHosts => "All hosts overview",
        }
    }

    pub(super) fn page(self) -> Page {
        match self {
            Self::Font => Page::Behavior,
            Self::PairPhone => Page::Remote,
            Self::Startup => Page::Hosts,
            Self::DefaultRoute => Page::NewThreads,
            Self::AllHosts => Page::Behavior,
        }
    }

    pub(super) fn matches(self, filter: &str) -> bool {
        let keywords = match self {
            Self::Font => "text size font larger smaller",
            Self::PairPhone => "pair phone device scan qr code",
            Self::Startup => "start at login background host launch boot automatically",
            Self::DefaultRoute => "default model route new thread",
            Self::AllHosts => {
                "all hosts overview sidebar scope recent idle window rows order reorder sort"
            }
        };
        !filter.trim().is_empty()
            && filter
                .split_whitespace()
                .all(|word| keywords.contains(word))
    }
}

fn rail_matches(item: RailEntry, filter: &str) -> bool {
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

pub(super) fn settings_save_pill(
    p: Palette,
    saving: bool,
    saved: bool,
) -> Option<(&'static str, u32)> {
    if saving {
        Some(("SYNCING", p.warning))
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
    use super::{Page, RailEntry, settings_loading_text, settings_save_pill, visible_rail};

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
        use super::SearchField;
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
        ] {
            assert_eq!(
                SearchField::ALL
                    .into_iter()
                    .filter(|f| f.matches(query))
                    .count(),
                1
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
            "Hosts | Remote access | Sessions | Accounts | Providers & models | API keys | \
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
        assert!(settings_save_pill(p, false, false).is_none());
        assert_eq!(settings_save_pill(p, true, false).unwrap().0, "SYNCING");
        assert_eq!(settings_save_pill(p, false, true).unwrap().0, "SAVED");
    }
}
