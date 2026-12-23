//! How terminals look and take text on this phone.
use super::{Mobile, button};
use crate::{
    arcade::{self, Palette, Tone},
    preferences,
    terminal_grid_view::{Display, mobile_fonts},
    terminal_touch::Kind,
};
use gpui::{
    Context, IntoElement, ParentElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::{Selectable as _, switch::Switch};

impl Mobile {
    pub(super) fn terminal_settings(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let zoom = preferences::terminal_zoom();
        let confirm_paste = preferences::confirm_multiline_terminal_paste();
        arcade::card(palette)
            .child(arcade::eyebrow(palette, Tone::Muted, "TERMINAL", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(format!("Text size · {}%", zoom_percent(zoom))),
                    )
                    .children(
                        [
                            ("terminal-size-smaller", "−", "Smaller terminal text", -1),
                            ("terminal-size-larger", "+", "Larger terminal text", 1),
                        ]
                        .map(|(id, label, accessible, step)| {
                            button(id, label)
                                .min_w(px(arcade::TOUCH_TARGET))
                                .accessibility_label(accessible)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let mut display = Display::with_zoom(zoom);
                                    display.zoom(step);
                                    app.saved_terminal_setting(
                                        preferences::save_terminal_zoom(display.zoom_level()),
                                        cx,
                                    );
                                }))
                        }),
                    ),
            )
            .child(self.terminal_fonts(palette, cx))
            .children([Kind::Agent, Kind::Shell].map(|kind| {
                let (id, label) = match kind {
                    Kind::Agent => ("terminal-compose-agents", "Compose line for agents"),
                    Kind::Shell => ("terminal-compose-shells", "Compose line for shells"),
                };
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new(id)
                            .label(label)
                            .checked(preferences::terminal_composes(kind))
                            .on_change(cx.listener(move |app, compose: &bool, _, cx| {
                                app.saved_terminal_setting(
                                    preferences::save_terminal_composes(kind, *compose),
                                    cx,
                                );
                            })),
                    )
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Write with autocorrect and send whole. The Aa key switches it."),
            )
            .child(self.terminal_spelling(palette, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new("terminal-multiline-paste-setting")
                            .label("Ask before pasting lines that may run")
                            .checked(confirm_paste)
                            .on_change(cx.listener(|app, confirm: &bool, _, cx| {
                                app.saved_terminal_setting(
                                    preferences::save_confirm_multiline_terminal_paste(*confirm),
                                    cx,
                                );
                            })),
                    ),
            )
    }

    /// The fonts this phone has. The terminal's own menu takes any other name.
    fn terminal_fonts(&self, palette: Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let saved = preferences::terminal_font().filter(|font| !font.trim().is_empty());
        let mut fonts: Vec<String> = mobile_fonts(cx).into_iter().map(str::to_owned).collect();
        if let Some(saved) = &saved
            && !fonts.contains(saved)
        {
            fonts.push(saved.clone());
        }
        let choices = std::iter::once(None).chain(fonts.into_iter().map(Some));
        div().flex().flex_col().gap_1().child("Font").child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(choices.enumerate().map(|(index, font)| {
                    let selected = font == saved;
                    button(
                        ("terminal-font-choice", index),
                        font.clone().unwrap_or_else(|| "Default".into()),
                    )
                    .selected(selected)
                    .when(selected, |choice| choice.border_color(rgb(palette.accent)))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.saved_terminal_setting(
                            preferences::save_terminal_font(font.as_deref().unwrap_or_default()),
                            cx,
                        );
                    }))
                })),
        )
    }

    /// Whether a misspelled word in an agent's prompt gets a chip that fixes it.
    fn terminal_spelling(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let suggest = preferences::terminal_spelling();
        let ignored = preferences::terminal_ignored_words().len();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child("Spelling in agent terminals")
            .child(
                div().flex().flex_wrap().gap_1().children(
                    [
                        ("terminal-spelling-off", "Off", false),
                        ("terminal-spelling-suggest", "Suggest", true),
                    ]
                    .map(|(id, label, choice)| {
                        let selected = suggest == choice;
                        button(id, label)
                            .accessibility_label(format!("Spelling in agent terminals: {label}"))
                            .selected(selected)
                            .when(selected, |choice| choice.border_color(rgb(palette.accent)))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.saved_terminal_setting(
                                    preferences::save_terminal_spelling(choice),
                                    cx,
                                );
                            }))
                    }),
                ),
            )
            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                "Suggest shows a fix beside the terminal keys. Tap it to change the word, or hold it for more. It uses this phone's spell checker and works in Claude Code, Codex and OpenCode.",
            ))
            .when(ignored > 0, |setting| {
                setting.child(
                    div().flex().child(
                        button(
                            "terminal-spelling-forget",
                            format!("Clear ignored words · {ignored}"),
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.saved_terminal_setting(
                                preferences::save_terminal_ignored_words(""),
                                cx,
                            );
                        })),
                    ),
                )
            })
    }

    fn saved_terminal_setting(&mut self, saved: std::io::Result<()>, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.error = saved
            .err()
            .map(|_| "Could not save the terminal setting.".into());
        cx.notify();
    }
}

fn zoom_percent(zoom: i8) -> i32 {
    (100. * 1.1_f32.powi(i32::from(zoom))).round() as i32
}
