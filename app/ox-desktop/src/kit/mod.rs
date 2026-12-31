//! Shared keyboard-accessible controls for the workspace and preferences.
pub(crate) mod file_drop;
#[path = "../../../common/home_scene.rs"]
pub(crate) mod home_scene;
pub(crate) mod selectable;
pub(crate) mod syntax;
use crate::appearance::{AccentColor, Palette, Step, mix};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, ElementId, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, px, rgb,
};
use gpui_component::{
    Disableable, Selectable as _,
    button::{Button, ButtonVariant, ButtonVariants},
    menu::{ContextMenuExt, PopupMenu},
};
use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Three control heights on the 4 px grid: inline pills 24, secondary and icon
/// controls 28, primary buttons and inputs 32.
pub const CHIP_HEIGHT: f32 = 24.;
pub const ICON_SIZE: f32 = 28.;
pub const CONTROL_HEIGHT: f32 = 32.;
/// One fixed pitch for every item in the virtual session catalog.
pub const ROW_HEIGHT: f32 = 40.;
/// A choice toggle is always this tall, so selecting one never changes the
/// height of the row it sits in or competes with the screen's primary CTA.
pub const CHOICE_HEIGHT: f32 = ICON_SIZE;
/// The signature OX Arcade key-cap bevel under a primary CTA.
pub const KEYCAP_BEVEL: f32 = 2.;
/// The sidebar keyline: every sidebar control box starts and ends this far from its edge,
/// and its text sits `SPACE_S` further in.
pub const GUTTER: f32 = 12.;
/// Controls and list rows take 4 px. Overlays and the composer card take 8 px.
pub const CONTROL_RADIUS: f32 = 4.;
pub const OVERLAY_RADIUS: f32 = 8.;
/// Spacing steps on the 4 px grid.
pub const SPACE_XS: f32 = 4.;
pub const SPACE_S: f32 = 8.;
pub const SPACE_M: f32 = 12.;
pub const SPACE_L: f32 = 16.;

/// The two text buttons: `primary` (accent fill, 32 px, a 2 px `accent_dim`
/// key-cap bevel, at most one per screen) or quiet (a calm raised surface
/// with a 1 px line, 28 px).
pub fn button(
    palette: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let variant = if primary {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    let (id, label) = (id.into(), label.into());
    let button = Button::new(id.clone())
        .with_variant(variant)
        .label(label.clone())
        .h(px(if primary { CONTROL_HEIGHT } else { ICON_SIZE }))
        .px(px(if primary { SPACE_M } else { SPACE_S + 2. }))
        .rounded(px(CONTROL_RADIUS))
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click);
    // A disabled primary dims with the rest of the control: the bright key-cap
    // bevel would otherwise read as an enabled CTA.
    let button = if primary && enabled {
        button
            .border_b(px(KEYCAP_BEVEL))
            .border_color(rgb(palette.accent_dim))
    } else if enabled {
        // The line keeps the button visible on a card that shares its fill.
        button.border_1().border_color(rgb(palette.line))
    } else {
        button
    };
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}

/// Text on a disabled ghost control. The muted ink of an enabled one would look pressable.
fn ghost_ink(p: Palette, enabled: bool) -> u32 {
    if enabled {
        p.muted
    } else {
        mix(p.nav, p.muted, 55)
    }
}

/// How a choice toggle paints. Selected wears the raised fill and accent
/// border; unselected stays a quiet ghost. Both are the same height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChoiceStyle {
    pub background: Option<u32>,
    pub border: Option<u32>,
    pub foreground: u32,
}

pub fn choice_style(palette: Palette, selected: bool) -> ChoiceStyle {
    if selected {
        ChoiceStyle {
            background: Some(palette.raised),
            border: Some(palette.accent),
            foreground: palette.fg,
        }
    } else {
        ChoiceStyle {
            background: None,
            border: Some(palette.line),
            foreground: palette.muted,
        }
    }
}

/// A uniform 28 px choice toggle for non-primary selected controls. Selection
/// changes the fill and border, never the height, so rows stay put and only
/// the one primary CTA carries the key-cap.
pub fn choice_button(
    palette: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let style = (enabled).then(|| choice_style(palette, selected));
    let button = Button::new(id.clone())
        .with_variant(if selected {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .label(label.clone())
        .h(px(CHOICE_HEIGHT))
        .px(px(SPACE_S + 2.))
        .rounded(px(CONTROL_RADIUS))
        .selected(selected)
        .when_some(style, |button, style| {
            button.text_color(rgb(style.foreground))
        })
        .when_some(
            style.and_then(|style| style.background),
            |button, background| button.bg(rgb(background)),
        )
        .when_some(style.and_then(|style| style.border), |button, border| {
            button.border_1().border_color(rgb(border))
        })
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click);
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}

/// A destructive or high-risk action: a quiet button with error-coloured text.
pub fn danger_button(
    palette: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    button(palette, id, label, false, enabled, click).text_color(rgb(palette.error))
}

/// A ghost control: no fill until hovered. Retains Button's tab stop, accessible label,
/// and activation behavior.
pub fn toolbar_button(
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let label = label.into();
    toolbar_content(p, id, label.clone(), enabled, click).label(label)
}

/// A toolbar button with custom content and a spoken label.
pub fn toolbar_content(
    p: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let button = Button::new(id.clone())
        .ghost()
        .accessibility_label(label.clone())
        .h(px(ICON_SIZE))
        .px(px(SPACE_S))
        .rounded(px(CONTROL_RADIUS))
        .text_color(rgb(ghost_ink(p, enabled)))
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click);
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}

/// The one chip: a borderless 24 px ghost pill showing a value and a caret. A non-empty
/// `label` is a quiet prefix for values that need one ("Effort", "Speed"). `tooltip`
/// carries the full text when the value is truncated.
pub fn chip(
    p: Palette,
    id: impl Into<ElementId>,
    label: &'static str,
    value: impl Into<SharedString>,
    active: bool,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let value: SharedString = value.into();
    let id: ElementId = id.into();
    let probe: SharedString = match (label.is_empty(), value.is_empty()) {
        (_, true) => label.into(),
        (true, false) => value.clone(),
        (false, false) => format!("{label} {value}").into(),
    };
    let button = Button::new(id.clone())
        .ghost()
        .h(px(CHIP_HEIGHT))
        .px(px(SPACE_S))
        .rounded(px(CONTROL_RADIUS))
        .when(active, |b| b.bg(rgb(p.hover)))
        .text_color(rgb(p.muted))
        .disabled(!enabled)
        .tab_stop(enabled)
        .accessibility_label(probe.clone())
        .on_click(click)
        .child(
            row()
                .gap(px(SPACE_XS))
                .min_w_0()
                .when(!label.is_empty(), |r| {
                    r.child(
                        gpui::div()
                            .flex_shrink_0()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.quiet()))
                            .child(label),
                    )
                })
                .when(!value.is_empty(), |d| {
                    d.child(
                        gpui::div()
                            .min_w_0()
                            .truncate()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(value),
                    )
                })
                .child(caret(p)),
        );
    crate::platform::layout_probe::mark(button, &id, &probe, enabled)
}

/// The quiet ▾ that marks a ghost control as a picker.
pub fn caret(p: Palette) -> gpui::Div {
    gpui::div()
        .flex_shrink_0()
        .text_size(p.text(Step::Label))
        .text_color(rgb(p.quiet()))
        .child("▾")
}

/// Functional labels inherit the system face and scale alongside the controls they describe.
pub fn micro_label(p: Palette, text: impl Into<SharedString>) -> gpui::Div {
    gpui::div()
        .flex_shrink_0()
        .text_size(p.text(Step::Label))
        .text_color(rgb(p.quiet()))
        .child(text.into())
}

/// The keys of a shortcut, drawn as a key.
pub fn keycap(p: Palette, keys: impl Into<SharedString>) -> gpui::Div {
    gpui::div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(p.line_strong))
        .bg(rgb(p.nav))
        .font_family(crate::appearance::LABEL_FONT)
        .text_size(p.text(Step::Label))
        .text_color(rgb(p.muted))
        .child(keys.into())
}

/// A text input on the control grid that grows with the native editor at large text sizes.
pub fn input(editor: &gpui::Entity<gpui_component::input::InputState>) -> gpui::Div {
    gpui::div()
        .min_h(px(CONTROL_HEIGHT))
        .flex_shrink_0()
        .rounded(px(CONTROL_RADIUS))
        .overflow_hidden()
        .child(gpui_component::input::Input::new(editor))
}

pub use gpui_component::menu::{DropdownMenu, PopupMenuItem};

/// A menu item the layout probe can find and press by its label. Without the probe it
/// is the plain label item.
pub fn menu_item(label: impl Into<SharedString>) -> PopupMenuItem {
    let label: SharedString = label.into();
    if !crate::platform::layout_probe::active() {
        return PopupMenuItem::new(label);
    }
    let id: ElementId = SharedString::from(format!("menu-item {label}")).into();
    PopupMenuItem::element(move |_, _| {
        crate::platform::layout_probe::mark_element(
            gpui::div().child(label.clone()),
            &id,
            &label,
            true,
        )
    })
}

/// A sentence inside a menu. Plain menu labels stay on one line and run past the menu's
/// edge, so anything longer than a few words goes here and wraps.
pub fn menu_note(text: impl Into<SharedString>) -> PopupMenuItem {
    let text: SharedString = text.into();
    PopupMenuItem::element(move |_, cx| {
        let p = Palette::get(cx);
        gpui::div()
            .max_w(px(320.))
            .py(px(SPACE_XS))
            .whitespace_normal()
            .text_size(p.text(Step::Meta))
            .text_color(rgb(p.muted))
            .child(text.clone())
    })
    .disabled(true)
}

pub fn row() -> gpui::Div {
    gpui::div().flex().flex_row().items_center()
}
pub fn col() -> gpui::Div {
    gpui::div().flex().flex_col()
}
/// Reading width shared by fleet screens and their controls. At tiled widths the
/// column fills the available pane, keeping a gutter on both edges.
pub fn page_column() -> gpui::Div {
    col()
        .mx_auto()
        .w_full()
        .max_w(px(820.))
        .px(px(SPACE_L))
        .py(px(SPACE_L))
        .gap(px(SPACE_M))
}

pub fn status_badge(p: Palette, color: u32, label: &'static str) -> gpui::Div {
    micro_label(p, label)
        .px(px(SPACE_S))
        .py(px(2.))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(rgb(color))
        .bg(rgb(p.panel))
        .text_color(rgb(color))
}

pub fn small(p: Palette, label: impl Into<SharedString>) -> gpui::Div {
    gpui::div()
        .text_size(p.text(Step::Meta))
        .text_color(rgb(p.muted))
        .child(label.into())
}
/// A banner in a caller-chosen semantic colour, with no dismiss control. Use
/// it for active in-progress states; use [`banner_tone_dismiss`] when the user
/// can dismiss the notice.
pub fn banner_tone(
    p: Palette,
    id: &'static str,
    color: u32,
    message: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    row()
        .id(id)
        .flex_shrink_0()
        .gap(px(SPACE_S))
        .p(px(SPACE_S))
        .border_1()
        .border_color(rgb(color))
        .bg(rgb(p.panel))
        .child(
            gpui::div()
                .flex_1()
                .min_w_0()
                .text_size(p.text(Step::Meta))
                .text_color(rgb(color))
                .child(message.into()),
        )
}
/// A banner in a caller-chosen semantic colour with a close control.
pub fn banner_tone_dismiss(
    p: Palette,
    id: &'static str,
    dismiss_id: &'static str,
    color: u32,
    message: impl Into<SharedString>,
    dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    banner_tone(p, id, color, message).child(icon_button(p, dismiss_id, "×", "Dismiss", dismiss))
}
/// Fixed-width leading column for starred rows, so names line up whether or not they are starred.
pub fn star_column(p: Palette, starred: bool) -> gpui::Div {
    gpui::div()
        .w(px(16.))
        .flex_shrink_0()
        .text_color(rgb(p.accent))
        .child(if starred { "★" } else { "" })
}

pub fn copy_message(p: Palette, id: &'static str, key: String, message: &str) -> Button {
    let text = message.to_owned();
    let copied = copied_recently(&key);
    toolbar_button(
        p,
        id,
        if copied { "Copied ✓" } else { "Copy" },
        true,
        move |_, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
            mark_copied(key.clone(), cx);
        },
    )
    .accessibility_label("Copy request")
    .tooltip("Copy request")
}

/// An error banner the user can put away once read. Dismiss sits with Copy and Send to
/// agent; the caller clears the error, and the next one shows again.
#[allow(clippy::too_many_arguments)]
pub fn error_banner_dismiss<T: 'static>(
    p: Palette,
    (id, copy_label): (&'static str, &'static str),
    message: &str,
    source: (&str, Option<std::path::PathBuf>),
    send: impl Fn(&mut T, ox_desk_core::error_report::ErrorReport, &mut Window, &mut gpui::Context<T>)
    + 'static,
    dismiss_id: &'static str,
    dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &mut gpui::Context<T>,
) -> gpui::Stateful<gpui::Div> {
    let dismiss = toolbar_button(p, dismiss_id, "Dismiss", true, dismiss);
    col()
        .id(id)
        .gap(px(SPACE_XS))
        .p(px(SPACE_S))
        .min_w_0()
        // In a column with a flexible transcript, a shrinking banner draws over it.
        .flex_shrink_0()
        .border_1()
        .border_color(rgb(p.error))
        .bg(rgb(p.panel))
        .child(
            gpui::div()
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.error))
                .child(message.to_owned()),
        )
        .child(
            diagnostic_actions(p, ("error-actions", copy_label), message, source, send, cx)
                .child(dismiss),
        )
}

pub fn send_to_agent(
    p: Palette,
    id: impl Into<ElementId>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    toolbar_button(p, id, "Send to agent", true, click)
}

pub fn diagnostic_actions<T: 'static>(
    p: Palette,
    (id, copy_label): (&'static str, &'static str),
    message: &str,
    source: (&str, Option<std::path::PathBuf>),
    send: impl Fn(&mut T, ox_desk_core::error_report::ErrorReport, &mut Window, &mut Context<T>)
    + 'static,
    cx: &mut Context<T>,
) -> gpui::Stateful<gpui::Div> {
    let (location, project) = source;
    use std::hash::{Hash, Hasher};
    let mut digest = std::hash::DefaultHasher::new();
    (cx.entity_id(), message, location, &project).hash(&mut digest);
    let copy_key = format!("{id}:{}", digest.finish());
    let original = message.to_owned();
    let copy_text = original.clone();
    let where_it_appeared = location.to_owned();
    let copy_label = if copied_recently(&copy_key) {
        "Copied ✓"
    } else {
        copy_label
    };
    row()
        .id(id)
        .flex_wrap()
        .gap(px(SPACE_XS))
        .child(toolbar_button(
            p,
            "copy",
            copy_label,
            true,
            move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                mark_copied(copy_key.clone(), cx);
            },
        ))
        .child(send_to_agent(
            p,
            "send-to-agent",
            cx.listener(move |view, _, window, cx| {
                let report = ox_desk_core::error_report::ErrorReport::new(
                    &original,
                    &where_it_appeared,
                    project.clone(),
                );
                send(view, report, window, cx);
            }),
        ))
}

/// How long an inline copy confirmation stays up.
pub const COPIED_FOR: Duration = Duration::from_millis(1_500);

fn copy_feedback() -> &'static Mutex<HashMap<String, Instant>> {
    static FEEDBACK: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    FEEDBACK.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether `key` was copied recently enough to still show "Copied ✓".
pub fn copied_recently(key: &str) -> bool {
    action_recently(key)
}

pub fn action_recently(key: &str) -> bool {
    copied_recently_at(key, Instant::now())
}

fn copied_recently_at(key: &str, now: Instant) -> bool {
    copy_feedback()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(key)
        .is_some_and(|at| now.saturating_duration_since(*at) < COPIED_FOR)
}

/// Show "Copied ✓" on the control with this key and clear it after
/// [`COPIED_FOR`]. The timer refreshes every window so the label reverts even
/// when nothing else redrew.
pub fn mark_copied(key: impl Into<String>, cx: &mut App) {
    mark_action(key, cx);
}

pub fn mark_action(key: impl Into<String>, cx: &mut App) {
    let key = key.into();
    let now = Instant::now();
    copy_feedback()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key.clone(), now);
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        cx.update(|cx| {
            {
                let mut feedback = copy_feedback()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                // A second copy during the first timer keeps its newer timestamp.
                if feedback.get(&key).is_some_and(|at| *at <= now) {
                    feedback.remove(&key);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}
/// A 28 px square ghost control showing a text glyph. `label` is its tooltip, its
/// accessible name and its layout-probe label.
pub fn icon_button(
    p: Palette,
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let button = icon_base(p, id.clone(), label.clone(), true, click).label(glyph);
    crate::platform::layout_probe::mark(button, &id, &label, true)
}

/// A 28 px square ghost control showing a line icon. `label` is its tooltip, its
/// accessible name and its layout-probe label.
pub fn icon(
    p: Palette,
    id: impl Into<ElementId>,
    icon: gpui_component::IconName,
    label: impl Into<SharedString>,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let button = icon_base(p, id.clone(), label.clone(), enabled, click).icon(icon);
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}

fn icon_base(
    p: Palette,
    id: ElementId,
    label: SharedString,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .ghost()
        .size(px(ICON_SIZE))
        .p_0()
        .rounded(px(CONTROL_RADIUS))
        .text_color(rgb(ghost_ink(p, enabled)))
        .accessibility_label(label.clone())
        .tooltip(label)
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click)
}

/// A full-width quiet row control for the sidebar: a ghost button whose content starts
/// on the text keyline. Children supply the content.
pub fn nav_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    height: f32,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let (id, label) = (id.into(), label.into());
    let button = Button::new(id.clone())
        .ghost()
        .w_full()
        .h(px(height))
        .px(px(SPACE_S))
        .justify_start()
        .rounded(px(CONTROL_RADIUS))
        .accessibility_label(label.clone())
        .disabled(!enabled)
        .tab_stop(enabled)
        .on_click(click);
    crate::platform::layout_probe::mark(button, &id, &label, enabled)
}
/// Docked surface. The caller owns scrolling so actions can stay pinned.
pub fn inline_sheet(p: Palette, id: &'static str) -> gpui::Stateful<gpui::Div> {
    col()
        .id(id)
        .w_full()
        .min_w_0()
        .gap(px(SPACE_XS))
        .p(px(SPACE_S))
        .rounded(px(OVERLAY_RADIUS))
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.panel))
}
pub fn field(
    initial: &str,
    hint: &str,
    secure: bool,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Entity<gpui_component::input::InputState> {
    use gpui_component::input::InputState;
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(initial.to_owned())
            .masked(secure)
            .placeholder(hint.to_owned())
    })
}

pub type RowMenuBuilder = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
pub type BranchToggle = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Visual role of a subordinate session (host-owned worker or native runtime subagent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubordinateKind {
    Worker,
    Subagent,
}

impl SubordinateKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Worker => "Worker",
            Self::Subagent => "Subagent",
        }
    }
}

/// Inline summary and toggle for a lead row's worker/subagent subtree.
pub struct BranchBadge {
    pub count: usize,
    pub running: usize,
    pub waiting: usize,
    pub expanded: bool,
    pub toggle: BranchToggle,
}

impl BranchBadge {
    pub fn label(&self) -> String {
        let chevron = if self.expanded { "▾" } else { "▸" };
        if self.waiting > 0 {
            format!("{chevron} {} · {} waiting", self.count, self.waiting)
        } else if self.running > 0 {
            format!("{chevron} {} · {} live", self.count, self.running)
        } else {
            format!(
                "{chevron} {} {}",
                self.count,
                if self.count == 1 { "worker" } else { "workers" }
            )
        }
    }
}

pub struct ListRow {
    pub cartridge: crate::activity::Cartridge,
    pub title: String,
    pub route: String,
    pub search_detail: Option<String>,
    pub age: String,
    pub status: Option<&'static str>,
    pub result: Option<&'static str>,
    pub selected: bool,
    /// Nesting under a parent session; indents the content by one step per level.
    pub depth: usize,
    /// True when this nested row is the final sibling under its parent, ending the rail at the elbow.
    pub is_last_child: bool,
    /// Subordinate role (worker or subagent). Kept even at depth 0 (pinned, finished shelf, or orphaned).
    pub subordinate: Option<SubordinateKind>,
    /// Inline collapsible worker/subagent summary pill for lead rows with children.
    pub branch: Option<BranchBadge>,
    /// Whether this row is in the Pinned section.
    pub pinned: bool,
    /// Optional custom arcade colour stripe on the left edge.
    pub accent: Option<AccentColor>,
    /// Short project tag for rows outside their project folder.
    pub project_tag: Option<String>,
}
impl Default for ListRow {
    fn default() -> Self {
        Self {
            cartridge: crate::activity::Cartridge::Codex,
            title: String::new(),
            route: String::new(),
            search_detail: None,
            age: String::new(),
            status: None,
            result: None,
            selected: false,
            depth: 0,
            is_last_child: false,
            subordinate: None,
            branch: None,
            pinned: false,
            accent: None,
            project_tag: None,
        }
    }
}
impl ListRow {
    fn secondary(&self) -> String {
        let mut label = self.route.clone();
        for part in self
            .status
            .into_iter()
            .chain(self.result)
            .chain(self.search_detail.as_deref())
            .chain(Some(self.age.as_str()))
            .filter(|s| !s.is_empty())
        {
            label.push_str(" · ");
            label.push_str(part);
        }
        label
    }
    /// The title owns the first line. Project, exceptions, worker disclosure and age
    /// share a second baseline. The square action also opens from the context menu.
    pub fn render_with_menu(
        self,
        p: Palette,
        id: impl Into<ElementId>,
        menu_builder: Option<RowMenuBuilder>,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> gpui::Div {
        use gpui::prelude::FluentBuilder;
        let hint = format!("{}\n{}", self.title, self.secondary());
        let name = SharedString::from(match self.subordinate {
            Some(kind) => format!("{}: {}", kind.label(), self.title),
            None => self.title.clone(),
        });
        let is_subordinate = self.depth > 0 || self.subordinate.is_some();
        let running = self.status == Some("Running");
        let marker = match self.status {
            Some("Needs you") => Some((p.warning, "Needs you")),
            Some("Error") => Some((p.error, "Error")),
            Some("Running") => Some((p.success, "Live")),
            Some("Unread") => Some((p.accent, "Unread")),
            Some("Live in Codex" | "Live in Claude Code") => Some((p.success, "Live")),
            _ => None,
        };
        let stripe_color = self
            .accent
            .map(|c| p.thread_accent(c))
            .or(self.selected.then_some(p.accent));
        let indent = self.depth.min(3) as f32 * 12.;
        let title = gpui::div()
            .w_full()
            .min_w_0()
            .truncate()
            .text_size(p.text(Step::Ui))
            .line_height(p.text(Step::Ui) + px(1.))
            .text_color(rgb(if is_subordinate && !self.selected {
                p.muted
            } else {
                p.fg
            }))
            .font_weight(if self.selected {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .child(self.title);
        let id = id.into();
        let action_group = SharedString::from(format!("session-actions-{id}"));
        let rail_color = match self.status {
            Some("Needs you") => p.warning,
            Some("Running") => p.success,
            _ => p.line_strong,
        };
        let branch_chip = self.branch.map(|branch| {
            let label = branch.label();
            let toggle = branch.toggle;
            let ink = if branch.waiting > 0 {
                p.warning
            } else if branch.running > 0 {
                p.success
            } else {
                p.muted
            };
            let branch_id = ElementId::Name(format!("branch-{id}").into());
            let tip = format!(
                "{} {} worker{}",
                if branch.expanded { "Hide" } else { "Show" },
                branch.count,
                if branch.count == 1 { "" } else { "s" }
            );
            gpui::div()
                .id(branch_id)
                .flex_shrink_0()
                .cursor_pointer()
                .text_size(p.text(Step::Meta))
                .line_height(p.text(Step::Meta))
                .text_color(rgb(ink))
                .hover(move |d| d.text_color(rgb(p.fg)).underline())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    toggle(event, window, cx);
                })
                .child(label)
        });
        // Metadata stays on one baseline even for deeply nested workers in a narrow tile.
        // Search matches and results remain available in full in the row tooltip.
        let context = self.search_detail.or(self.project_tag);
        let metadata = row()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(SPACE_XS))
            .text_size(p.text(Step::Meta))
            .line_height(p.text(Step::Meta))
            .text_color(rgb(p.muted))
            .child(crate::activity::cartridge(
                p,
                self.cartridge,
                self.selected || running,
            ))
            .when_some(marker, |meta, (ink, state)| {
                meta.child(
                    row()
                        .flex_shrink_0()
                        .gap(px(3.))
                        .text_color(rgb(ink))
                        .child(gpui::div().size(px(4.)).bg(rgb(ink)))
                        .child(state),
                )
            })
            .when_some(self.result, |meta, result| {
                meta.child(
                    gpui::div()
                        .flex_shrink_0()
                        .text_color(rgb(if result == "Failed" {
                            p.error
                        } else {
                            p.accent
                        }))
                        .child(result),
                )
            })
            .when(self.pinned, |meta| {
                meta.child(gpui::div().text_color(rgb(p.accent)).child("★"))
            })
            .when_some(branch_chip, |meta, chip| meta.child(chip))
            .when_some(self.subordinate, |meta, kind| meta.child(kind.label()))
            .child(gpui::div().flex_1().min_w_0().truncate().children(context))
            .when(!self.age.is_empty(), |meta| {
                meta.child(
                    gpui::div()
                        .flex_shrink_0()
                        .when(menu_builder.is_some(), |age| {
                            age.group_hover(action_group.clone(), |s| s.opacity(0.))
                        })
                        .child(self.age),
                )
            });
        let track = row()
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(indent + SPACE_XS))
            .when_some(stripe_color, |track, color| {
                track.child(
                    gpui::div()
                        .absolute()
                        .left(px(0.))
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(2.))
                        .rounded(px(1.))
                        .bg(rgb(color)),
                )
            })
            .when(self.depth > 0, |track| {
                let stem_x = (indent - 10.0).max(2.0);
                track
                    // Continuous vertical tree rail for non-final siblings, half-height for the last sibling.
                    .child(
                        gpui::div()
                            .absolute()
                            .left(px(stem_x))
                            .top_0()
                            .h(px(if self.is_last_child {
                                ROW_HEIGHT / 2.0
                            } else {
                                ROW_HEIGHT
                            }))
                            .w(px(1.))
                            .bg(rgb(rail_color)),
                    )
                    // Horizontal branch connector from the rail to the worker cartridge.
                    .child(
                        gpui::div()
                            .absolute()
                            .left(px(stem_x))
                            .top(px(ROW_HEIGHT / 2.0))
                            .w(px(8.))
                            .h(px(1.))
                            .bg(rgb(rail_color)),
                    )
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(title)
                    .child(metadata),
            );
        let selected_bg = crate::appearance::mix(p.nav, p.accent, 16);
        let button = Button::new(id.clone())
            .ghost()
            .tab_stop(true)
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(SPACE_S))
            .rounded(px(CONTROL_RADIUS))
            .when(self.selected, |b| b.bg(rgb(selected_bg)))
            .child(track)
            .accessibility_label(name.clone())
            .tooltip(hint)
            .on_click(click);
        let button = crate::platform::layout_probe::mark(button, &id, &name, true);
        let action_button: Option<AnyElement> = menu_builder.as_ref().map(|build| {
            let build = build.clone();
            let menu_id = ElementId::Name(format!("row-menu-{id}").into());
            let menu_btn = icon_button(
                p,
                menu_id,
                "⋯",
                format!("Thread actions for {name}"),
                |_, _, _| {},
            )
            .size(px(20.))
            .bg(rgb(if self.selected { selected_bg } else { p.nav }))
            .opacity(0.)
            .group_hover(action_group.clone(), |s| s.opacity(1.))
            .focus(|s| s.opacity(1.))
            .dropdown_menu(move |menu, window, cx| build(menu, window, cx));
            gpui::div()
                .absolute()
                .right(px(4.))
                .bottom(px(1.))
                .child(menu_btn)
                .into_any_element()
        });
        let row_element: AnyElement = match menu_builder {
            Some(build) => button
                .context_menu(move |menu, window, cx| build(menu, window, cx))
                .into_any_element(),
            None => button.into_any_element(),
        };
        col()
            .group(action_group)
            .relative()
            .h(px(ROW_HEIGHT))
            .justify_center()
            .child(row_element)
            .children(action_button)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    // Snapshot the same two labels and selection state passed to the native list control.
    fn text_tree(row: &ListRow) -> String {
        format!(
            "list row\n  button{} {}\n  text {}",
            if row.selected { " [selected]" } else { "" },
            row.title,
            row.secondary()
        )
    }
    #[test]
    fn selected_thread_and_background_approval_have_distinct_labels() {
        let mut row = ListRow {
            cartridge: crate::activity::Cartridge::Codex,
            title: "Refactor".into(),
            route: "ChatGPT subscription".into(),
            age: "3m".into(),
            status: None,
            selected: true,
            depth: 0,
            ..Default::default()
        };
        assert_eq!(
            text_tree(&row),
            "list row\n  button [selected] Refactor\n  text ChatGPT subscription · 3m"
        );
        row.selected = false;
        row.status = Some("Needs you");
        row.route = "OX API · fixture/demo".into();
        assert_eq!(
            text_tree(&row),
            "list row\n  button Refactor\n  text OX API · fixture/demo · Needs you · 3m"
        );
    }

    #[test]
    fn choice_toggle_keeps_one_height_and_paints_selection_without_a_cta() {
        let p = Palette::default();
        assert_eq!(CHOICE_HEIGHT, ICON_SIZE);
        assert_eq!(CHOICE_HEIGHT, 28.);

        let idle = choice_style(p, false);
        assert_eq!(idle.background, None);
        assert_eq!(idle.border, Some(p.line));
        assert_eq!(idle.foreground, p.muted);

        let selected = choice_style(p, true);
        assert_eq!(selected.background, Some(p.raised));
        assert_eq!(selected.border, Some(p.accent));
        assert_eq!(selected.foreground, p.fg);
    }

    #[test]
    fn primary_keycap_bevel_is_two_pixels_and_choices_do_not_wear_it() {
        assert_eq!(KEYCAP_BEVEL, 2.);
        assert_ne!(CHOICE_HEIGHT, CONTROL_HEIGHT);
    }

    #[test]
    fn copied_confirmation_is_scoped_to_one_control_and_expires() {
        let key = "kit-test-copied";
        let other = "kit-test-other";
        copy_feedback()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
        let now = Instant::now();
        copy_feedback()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key.to_owned(), now);
        assert!(copied_recently_at(key, now));
        assert!(!copied_recently_at(other, now));
        assert!(copied_recently_at(
            key,
            now + COPIED_FOR - Duration::from_millis(1)
        ));
        assert!(!copied_recently_at(key, now + COPIED_FOR));
    }
}
