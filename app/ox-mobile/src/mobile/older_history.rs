//! Earlier transcript pages load as the reader scrolls near the top.
//!
//! The list keeps the reader's place when a page is prepended: `splice`
//! moves its scroll anchor past the inserted rows. Nothing is shown at the top
//! unless a page is loading or failed while the reader is there.
use super::{Mobile, Screen, button};
use crate::arcade::{self, Palette, Tone};
use gpui::{
    AnyElement, Context, IntoElement as _, ListScrollEvent, ListState, ParentElement as _,
    Styled as _, canvas, div, px, rgb,
};
use gpui_component::button::ButtonVariants as _;
use ox_desk_core::{
    actions::Action,
    transcript::older::{self, OlderStatus},
};
use std::time::Instant;

impl Mobile {
    /// Watch the transcript list's scrolling. The handler only compares row
    /// indexes; it measures pixels once it is within a screen's rows of the top.
    pub(super) fn watch_older_history(list: &ListState, cx: &mut Context<Self>) {
        list.set_scroll_handler(cx.listener(|app, event: &ListScrollEvent, _, cx| {
            let rows_visible = event.visible_range.len();
            if event.visible_range.start > rows_visible.max(1) {
                if app.older_near_top {
                    app.older_near_top = false;
                    cx.notify();
                }
                return;
            }
            // The list is still borrowed here: measure once it is free.
            let mobile = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = mobile.update(cx, |app, cx| app.scrolled_near_top(rows_visible, cx));
            });
        }));
    }

    fn scrolled_near_top(&mut self, rows_visible: usize, cx: &mut Context<Self>) {
        let rows_above = self.list.logical_scroll_top().item_ix;
        let px_above = -self.list.scroll_px_offset_for_scrollbar().y;
        let viewport = self.list.viewport_bounds().size.height;
        let near = older::near_top(
            rows_above,
            rows_visible,
            f32::from(px_above),
            f32::from(viewport),
        );
        if near != self.older_near_top {
            self.older_near_top = near;
            cx.notify();
        }
        if near {
            self.load_older(false, cx);
        }
    }

    /// Request the page before the loaded rows, once. `retry` is the user's tap
    /// after a failure.
    pub(super) fn load_older(&mut self, retry: bool, cx: &mut Context<Self>) {
        if !matches!(self.screen, Screen::Conversation | Screen::FindTranscript) {
            return;
        }
        let Some(owner) = self.owner().map(str::to_owned) else {
            return;
        };
        let Some(transcript) = self
            .session
            .as_ref()
            .and_then(|session| session.store.transcript(&owner))
        else {
            return;
        };
        let now = Instant::now();
        let send = if retry {
            self.older_pages.retry(transcript, now)
        } else {
            self.older_pages.request(transcript, now)
        };
        if !send {
            return;
        }
        let sent = self
            .store_mut()
            .map(|store| store.dispatch(Action::LoadOlder(owner)));
        match sent {
            Some(Ok(_)) => {}
            // An automatic request fails quietly into the compact retry.
            Some(Err(error)) => {
                self.older_pages.send_failed();
                if retry {
                    self.failure(error, cx);
                }
            }
            None => self.older_pages.send_failed(),
        }
        cx.notify();
    }

    /// Keep the request's state current as the transcript changes.
    pub(super) fn observe_older_history(&mut self, owner: Option<&str>, reset: bool) {
        if reset {
            self.older_pages.reset();
            self.older_near_top = false;
        }
        if let Some(transcript) = owner.and_then(|id| self.session.as_ref()?.store.transcript(id)) {
            self.older_pages.observe(transcript);
        }
    }

    /// Rows that do not fill the screen cannot be scrolled, so no scroll asks
    /// for more. This runs after the list's prepaint has measured the rows it
    /// drew, and only while the last frame's rows fit and a page is available.
    /// A page with no rows to show (a tail of records the transcript does not
    /// render) has no list at all, so it loads the earlier page straight away.
    pub(super) fn older_history_fill(&self, owner: &str, cx: &Context<Self>) -> Option<AnyElement> {
        let transcript = self.store()?.transcript(owner)?;
        let empty = transcript.is_empty();
        if !transcript.has_older()
            || transcript.is_loading()
            || self.older_pages.status(transcript) != OlderStatus::Idle
            || (!empty && self.list.max_offset_for_scrollbar().y > px(0.))
        {
            return None;
        }
        let list = self.list.clone();
        let mobile = cx.weak_entity();
        Some(
            canvas(
                move |_, _, cx| {
                    if empty
                        || (list.viewport_bounds().size.height > px(0.)
                            && list.max_offset_for_scrollbar().y <= px(0.))
                    {
                        cx.defer(move |cx| {
                            let _ = mobile.update(cx, |app, cx| {
                                app.older_near_top = true;
                                app.load_older(false, cx);
                            });
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
            .into_any_element(),
        )
    }

    /// A small marker over the top of the transcript while the reader is
    /// there: a pill while a page loads, a compact retry if it failed.
    pub(super) fn older_history_marker(
        &self,
        owner: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.older_near_top {
            return None;
        }
        let transcript = self.store()?.transcript(owner)?;
        let marker = match self.older_pages.status(transcript) {
            OlderStatus::Idle => return None,
            OlderStatus::Loading => {
                arcade::status_pill(palette, Tone::Muted, "LOADING EARLIER", cx).into_any_element()
            }
            OlderStatus::Failed => arcade::card(palette)
                .flex_row()
                .items_center()
                .gap(px(4.))
                .py_0()
                .pr_0()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Earlier messages did not load"),
                )
                .child(button("older-retry", "Retry").ghost().on_click(cx.listener(
                    |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.load_older(true, cx);
                    },
                )))
                .into_any_element(),
        };
        Some(
            div()
                .absolute()
                .top(px(6.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(marker)
                .into_any_element(),
        )
    }
}
