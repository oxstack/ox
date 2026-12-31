//! The parts the conversation, its approvals and the arcade gallery share:
//! message cards, quiet Copy buttons, choices, and the reader's place.
pub(crate) use super::literal_view::selectable;
use super::{Mobile, column};
use crate::{
    arcade::{self, Palette, Tone},
    code_copy,
    conversation_view::{self as view, CopyPart},
    turn_review,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FollowMode, IntoElement as _, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::button::Button;
use ox_desk_core::transcript::{ItemKey, item::Item};

/// How far above the end the reader is before the jump control appears.
const AWAY_FROM_END: f32 = 120.;

/// The person's own prompt. Keep the full action strip in normal flow
/// below the text so wrapped controls never overlap the eyebrow or border.
pub(crate) fn prompt_card(
    p: Palette,
    id: &str,
    label: impl Into<SharedString>,
    text: impl Into<SharedString>,
    actions: Option<AnyElement>,
    footer: Option<AnyElement>,
    cx: &App,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .rounded(px(arcade::CARD_RADIUS))
        .bg(rgb(p.panel))
        .border_1()
        .border_color(rgb(p.line))
        .child(arcade::stripe(p.accent))
        .child(
            column()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .pl(px(9.))
                .pr(px(12.))
                .py(px(10.))
                .child(arcade::eyebrow(p, Tone::Accent, label, cx))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(p.fg))
                        .child(selectable(format!("prompt-text-{id}"), text)),
                )
                .children(footer)
                .children(actions),
        )
}

pub(crate) fn relay_card(
    p: Palette,
    id: &str,
    message: ox_desk_core::session_message::Relay,
    actions: Option<gpui::Div>,
    cx: &App,
) -> gpui::Div {
    use ox_desk_core::{cartridge::RELAY_PIXELS, session_message::Signal};
    let tone = match message.signal {
        Signal::Message => Tone::Muted,
        Signal::Success => Tone::Success,
        Signal::Attention => Tone::Warning,
        Signal::Failure => Tone::Error,
    };
    let ink = tone.color(p);
    let header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(arcade::pixel_icon(RELAY_PIXELS, ink))
        .child(arcade::eyebrow(p, tone, "A2A", cx))
        .child(arcade::status_pill(p, tone, message.status, cx));
    arcade::card(p)
        .min_w_0()
        .gap(px(6.))
        .border_l(px(3.))
        .border_color(rgb(arcade::mix(p.line, ink, 32)))
        .bg(rgb(arcade::mix(p.panel, ink, 4)))
        .child(header)
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_sm()
                .text_color(rgb(p.muted))
                .child(selectable(format!("relay-source-{id}"), message.sender)),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_color(rgb(p.fg))
                .child(selectable(format!("prompt-text-{id}"), message.text)),
        )
        .children(actions)
}

pub(crate) fn message_actions(quote: Button, side: Option<Button>, copy: Button) -> gpui::Div {
    div()
        .flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .child(quote)
        .children(side)
        .child(copy)
}

pub(crate) fn quote_button(id: impl Into<gpui::ElementId>, p: Palette, quoted: bool) -> Button {
    code_copy::quiet_action(
        id,
        arcade::pixel_icon(
            ox_desk_core::cartridge::QUOTE_PIXELS,
            if quoted { p.success } else { p.accent },
        ),
        if quoted { "Quoted" } else { "Quote" },
        if quoted {
            "Quoted in composer"
        } else {
            "Quote in composer"
        },
        if quoted { p.success } else { p.muted },
    )
}

pub(crate) fn side_button(id: impl Into<gpui::ElementId>, p: Palette) -> Button {
    code_copy::quiet_action(
        id,
        arcade::pixel_icon(ox_desk_core::cartridge::SIDE_CHAT_PIXELS, p.muted),
        "Side chat",
        "Ask in side chat",
        p.muted,
    )
}

/// One answer to a question: a mark, the whole label, and what it means.
pub(crate) fn option_row(
    p: Palette,
    id: impl Into<gpui::ElementId>,
    label: &str,
    description: &str,
    selected: bool,
    multi: bool,
) -> Stateful<gpui::Div> {
    let description = description.trim();
    let spoken = if description.is_empty() {
        label.to_owned()
    } else {
        format!("{label}. {description}")
    };
    arcade::tappable_card(id, p, selected)
        .role(gpui::Role::Button)
        .aria_label(spoken)
        .aria_selected(selected)
        .w_full()
        .flex_row()
        .items_start()
        .gap(px(10.))
        .child(
            div()
                .pt(px(2.))
                .child(arcade::choice_mark(p, selected, multi)),
        )
        .child(
            column()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_color(rgb(p.fg))
                        .child(label.to_owned()),
                )
                .when(!description.is_empty(), |text| {
                    text.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(description.to_owned()),
                    )
                }),
        )
}

/// Floats over the end of the transcript, so showing it never moves a row.
pub(crate) fn jump_pill(p: Palette, unseen: usize) -> Button {
    let spoken = match unseen {
        0 => "Jump to latest".to_owned(),
        1 => "Jump to latest, 1 new".to_owned(),
        count => format!("Jump to latest, {count} new"),
    };
    super::button("jump-to-latest", view::jump_label(unseen))
        .icon(gpui_component::IconName::ArrowDown)
        .accessibility_label(spoken)
        .border_1()
        .border_color(rgb(if unseen > 0 { p.accent } else { p.line_strong }))
}

impl Mobile {
    /// A quiet Copy for one part of a transcript row. The text is read when the
    /// person taps, so a long reply is not cloned on every frame. `bytes` is the
    /// length of that text.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn copy_part(
        &self,
        key: &ItemKey,
        part: CopyPart,
        label: &'static str,
        bytes: usize,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Button {
        // Android refuses a larger copy, so the button says it takes the end.
        let label = if turn_review::FILE_COPY_LIMIT.is_some_and(|limit| bytes > limit) {
            "Copy last part"
        } else {
            label
        };
        let feedback = code_copy::scoped_key(
            &self.origin,
            self.owner().unwrap_or_default(),
            &key.turn,
            &key.item,
            None,
            part.key(),
        );
        let target = match part {
            CopyPart::Message => "message",
            CopyPart::Output => "command output",
        };
        let key = key.clone();
        code_copy::quiet_copy(
            SharedString::from(format!("copy-{}-{}-{}", part.key(), key.turn, key.item)),
            Palette::get(cx),
            &feedback,
            label,
            target,
        )
        .on_click(
            window.listener_for(entity, move |app, _: &ClickEvent, _, cx| {
                app.copy_row(&key, part, feedback.clone(), cx);
            }),
        )
    }

    fn copy_row(&self, key: &ItemKey, part: CopyPart, feedback: String, cx: &mut Context<Self>) {
        let Some((owner, store)) = self.owner().zip(self.store()) else {
            return;
        };
        let Some(transcript) = store.transcript(owner) else {
            return;
        };
        let Some(entry) = transcript.entry(key) else {
            return;
        };
        let Some(text) = view::copy_source(&entry.item, &entry.output, part) else {
            return;
        };
        // A continued thread's first message shows only the person's request.
        let request = matches!(entry.item, Item::UserMessage { .. })
            .then(|| ox_desk_core::handoff::fold(store.origin(owner), transcript, key, &text))
            .flatten()
            .map(|(_, request)| request);
        let text = request.unwrap_or(&text);
        let (text, _) = view::clipboard_tail(text, turn_review::FILE_COPY_LIMIT);
        code_copy::copy_text(feedback, text, cx);
    }

    /// Hold the rows where they are before one of them grows. A list that
    /// follows its end would push the tapped row off the top. Following resumes
    /// by itself once the end is back in view.
    pub(super) fn hold_place(&self) {
        let height = self.list.viewport_bounds().size.height;
        if self.list.is_following_tail() && height > px(0.) {
            self.list.scroll_by(-height);
        }
    }

    /// The way back to the newest rows, once the reader has left them.
    pub(super) fn jump_to_latest(
        &self,
        rows: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.list.is_following_tail() {
            self.seen_rows.set(rows);
            return None;
        }
        let end = self.list.max_offset_for_scrollbar().y;
        if end <= px(0.) {
            return None;
        }
        let unseen = rows.saturating_sub(self.seen_rows.get());
        let below = end + self.list.scroll_px_offset_for_scrollbar().y;
        // Rows the list has not measured yet are missing from `below`. Older rows
        // above the reader do not count: they are unmeasured in any long chat.
        let measured = (self.list.logical_scroll_top().item_ix..self.list.item_count())
            .all(|row| self.list.bounds_for_item(row).is_some());
        if unseen == 0 && below < px(AWAY_FROM_END) && measured {
            return None;
        }
        Some(
            div()
                .absolute()
                .bottom(px(6.))
                .right(px(6.))
                .child(jump_pill(p, unseen).on_click(cx.listener(|app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.list.set_follow_mode(FollowMode::Tail);
                    cx.notify();
                })))
                .into_any_element(),
        )
    }
}

/// Room for a Copy button below a reply without a full empty line around it.
pub(crate) fn copy_footer(copy: Button) -> AnyElement {
    div()
        .flex()
        .justify_end()
        .mt(px(-6.))
        .mb(px(-8.))
        .mr(px(-8.))
        .child(copy)
        .into_any_element()
}
