//! Deterministic mock-data visual gallery for verifying OX Arcade screens
//! across phone widths, Dark/Light palettes, and Dynamic Type sizes in CI.
//!
//! Activated only by explicit launch arguments (`--arcade-gallery=<scene>`,
//! optional `--arcade-light`, optional `--arcade-text=largest`), never in
//! normal interactive launches.

use std::ffi::OsStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GalleryScene {
    Projects,
    Conversation,
    Approval,
    Permissions,
}

impl GalleryScene {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Conversation => "conversation",
            Self::Approval => "approval",
            Self::Permissions => "permissions",
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Projects => "Home",
            Self::Conversation => "Conversation",
            Self::Approval => "File approval",
            Self::Permissions => "Session permissions",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "projects" => Some(Self::Projects),
            "conversation" => Some(Self::Conversation),
            "approval" => Some(Self::Approval),
            "permissions" => Some(Self::Permissions),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GalleryConfig {
    pub(crate) scene: GalleryScene,
    pub(crate) light: bool,
    pub(crate) largest_text: bool,
}

/// Parse `--arcade-gallery=<scene>` plus optional `--arcade-light` and
/// `--arcade-text=largest` from a launch argument slice.
pub(crate) fn parse_args<I, S>(args: I) -> Option<GalleryConfig>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut scene = None;
    let mut light = false;
    let mut largest_text = false;
    for arg in args {
        let Some(text) = arg.as_ref().to_str() else {
            continue;
        };
        if let Some(raw) = text.strip_prefix("--arcade-gallery=") {
            scene = GalleryScene::parse(raw);
        } else if text == "--arcade-light" {
            light = true;
        } else if text == "--arcade-text=largest" {
            largest_text = true;
        }
    }
    scene.map(|scene| GalleryConfig {
        scene,
        light,
        largest_text,
    })
}

#[cfg(target_os = "ios")]
pub(crate) fn from_env() -> Option<GalleryConfig> {
    parse_args(std::env::args_os())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod gpui_gallery {
    use super::GalleryScene;
    use crate::{
        arcade::{self, Palette, Tone},
        code_copy, file_change,
        mobile::{Mobile, button, column, conversation_rows as rows, scroll},
    };
    use gpui::{App, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px, rgb};
    use gpui_component::{ActiveTheme as _, Selectable as _, button::ButtonVariants as _};
    use ox_desk_core::cartridge::Cartridge;
    use std::sync::atomic::{AtomicBool, Ordering};

    const COMMAND: &str = "cargo test --locked -p ox-mobile";

    const OUTPUT: &str =
        "test contrast_light ... FAILED\ntest result: FAILED. 341 passed; 1 failed";
    const CHANGES: &str = "src/arcade.rs\n@@ -12,2 +12,2 @@\n-    muted: 0x8b8fa3,\n+    muted: 0x5b5f73,\n     fg: 0x1b1c26,";

    static LOGGED: AtomicBool = AtomicBool::new(false);

    pub(crate) fn render(scene: GalleryScene, cx: &App) -> impl IntoElement {
        if !LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!("OX Mobile arcade gallery laid out: {}", scene.slug());
        }
        let p = Palette::get(cx);
        match scene {
            GalleryScene::Projects => render_projects(p, cx).into_any_element(),
            GalleryScene::Conversation => render_conversation(p, cx).into_any_element(),
            GalleryScene::Approval => render_approval(p, cx).into_any_element(),
            GalleryScene::Permissions => render_permissions(p, cx).into_any_element(),
        }
    }

    fn render_projects(p: Palette, cx: &App) -> impl IntoElement {
        let projects: [(&str, &str, Option<(Tone, &str)>); 12] = [
            ("ox", "…/Work/ox", Some((Tone::Warning, "NEEDS YOU"))),
            (
                "arcade-synth",
                "…/Work/arcade-synth",
                Some((Tone::Success, "LIVE")),
            ),
            ("mobile-client", "…/Work/mobile-client", None),
            ("relay-server", "…/Work/relay-server", None),
            ("design-tokens", "…/Work/design-tokens", None),
            ("cli-runner", "…/Work/cli-runner", None),
            ("testflight-ops", "…/Work/testflight-ops", None),
            ("docs-site", "…/Work/docs-site", None),
            ("eval-harness", "…/Work/eval-harness", None),
            ("audio-engine", "…/Work/audio-engine", None),
            ("mesh-router", "…/Work/mesh-router", None),
            ("pixel-sprites", "…/Work/pixel-sprites", None),
        ];
        scroll("gallery-projects")
            .child(
                arcade::card(p)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(arcade::status_pill(p, Tone::Success, "HOST", cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.fg))
                                    .child("studio-mac"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button("gal-hosts", "Hosts").flex_1())
                            .child(button("gal-browse", "Browse").flex_1())
                            .child(button("gal-refresh", "Refresh").flex_1()),
                    ),
            )
            .child(arcade::section_rule(p, "PROJECTS · 12", cx))
            .children(
                projects
                    .into_iter()
                    .map(|(name, path, badge)| project_card(p, name, path, badge, cx)),
            )
    }

    fn project_card(
        p: Palette,
        name: &'static str,
        path: &'static str,
        badge: Option<(Tone, &'static str)>,
        cx: &App,
    ) -> gpui::Div {
        let border = match badge {
            Some((Tone::Warning, _)) => p.warning,
            Some((Tone::Success, _)) => p.success,
            _ => p.line,
        };
        let mut right = div().flex().items_center().gap_2();
        if let Some((tone, label)) = badge {
            right = right.child(arcade::status_pill(p, tone, label, cx));
        }
        right = right.child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .text_color(rgb(p.muted))
                .child("›"),
        );
        arcade::card(p)
            .min_h(px(58.))
            .py(px(10.))
            .px(px(12.))
            .gap(px(4.))
            .border_color(rgb(border))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(name),
                    )
                    .child(right),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(p.muted))
                    .child(path),
            )
    }

    fn render_conversation(p: Palette, cx: &App) -> impl IntoElement {
        let actions = |id: &'static str, quoted| {
            rows::message_actions(
                rows::quote_button(gpui::SharedString::from(format!("quote-{id}")), p, quoted),
                Some(rows::side_button(
                    gpui::SharedString::from(format!("side-{id}")),
                    p,
                )),
                code_copy::quiet_copy(id, p, id, "Copy", "message"),
            )
        };
        scroll("gallery-conversation")
            .child(
                arcade::card(p)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(arcade::cartridge(p, Cartridge::Codex, true))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Ship OX Arcade mobile design"),
                            )
                            .child(
                                gpui_component::button::Button::new("gal-tools")
                                    .h(px(arcade::TOUCH_TARGET))
                                    .min_w(px(arcade::TOUCH_TARGET))
                                    .ghost()
                                    .accessibility_label("Tools")
                                    .child(arcade::tab_icon(p, arcade::TabIcon::Tools, false)),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(22.))
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child("ChatGPT subscription · Codex"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(button("gal-perms", "Permissions"))
                            .child(button("gal-model", "Codex · gpt-5.4"))
                            .child(button("gal-workers", "Workers (2)"))
                            .child(button("gal-find", "Find")),
                    ),
            )
            .child(rows::prompt_card(
                p,
                "gallery",
                "YOU",
                "Run the mobile test suite and verify dark + light contrast.",
                Some(actions("gal-copy-prompt", false).into_any_element()),
                None,
                cx,
            ))
            .child(
                arcade::card(p)
                    .child(arcade::eyebrow(p, Tone::Success, "AGENT", cx))
                    .child(
                        div()
                            .text_color(rgb(p.fg))
                            .child("All 342 host tests pass. Ready to run the full iOS simulator check on the host."),
                    )
                    .child(actions("gal-copy-reply", true)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .rounded(px(arcade::CARD_RADIUS))
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.warning))
                    .child(arcade::stripe(p.warning))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .pl(px(9.))
                            .pr(px(12.))
                            .py(px(12.))
                            .child(div().flex().items_center().child(arcade::status_pill(
                                p,
                                Tone::Warning,
                                "NEEDS YOU · INSERT COIN",
                                cx,
                            )))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.fg))
                                    .child("Run shell command"),
                            )
                            .child(
                                arcade::mono_well(p, cx)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(arcade::eyebrow(p, Tone::Muted, "COMMAND", cx))
                                            .child(code_copy::copy_pill(
                                                "gal-copy-cmd",
                                                p,
                                                p.nav,
                                                "gal-command".into(),
                                                COMMAND.into(),
                                                "command",
                                                false,
                                                cx,
                                            )),
                                    )
                                    .child(COMMAND),
                            )
                            .child(arcade::primary_keycap(
                                button("gal-allow", "Allow once"),
                                p,
                            ))
                            .child(
                                button("gal-deny", "Deny")
                                    .danger()
                                    .h(px(arcade::PRIMARY_HEIGHT)),
                            ),
                    ),
            )
    }

    /// The rest of a conversation: a finished command, the changes an edit asks
    /// to make, a question, and the way back to the newest row.
    fn render_approval(p: Palette, cx: &App) -> impl IntoElement {
        scroll("gallery-approval")
            .child(
                arcade::card(p)
                    .child(
                        div()
                            .flex()
                            .child(arcade::status_pill(p, Tone::Error, "EXIT 101", cx)),
                    )
                    .child(
                        arcade::mono_well(p, cx)
                            .child(arcade::eyebrow(p, Tone::Muted, "OUTPUT", cx))
                            .child(rows::selectable("gal-output", OUTPUT)),
                    ),
            )
            .child(
                arcade::card(p)
                    .border_color(rgb(p.warning))
                    .child(div().flex().child(arcade::status_pill(
                        p,
                        Tone::Warning,
                        "FILE CHANGE",
                        cx,
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(arcade::eyebrow(p, Tone::Muted, "CHANGES", cx))
                            .child(code_copy::copy_pill(
                                "gal-copy-changes",
                                p,
                                p.panel,
                                "gal-changes".into(),
                                CHANGES.into(),
                                "changes",
                                false,
                                cx,
                            )),
                    )
                    .child(Mobile::patch_block(
                        "gal-changes".into(),
                        file_change::page([CHANGES], 0, file_change::PAGE_LINES),
                        cx,
                    )),
            )
            .child(
                arcade::card(p)
                    .child(arcade::eyebrow(p, Tone::Warning, "WHICH CHECK FIRST?", cx))
                    .child(rows::option_row(
                        p,
                        "gal-option-simulator",
                        "Simulator check",
                        "Runs the whole app. Takes longer.",
                        true,
                        false,
                    ))
                    .child(rows::option_row(
                        p,
                        "gal-option-unit",
                        "Unit tests only",
                        "Skips the screens.",
                        false,
                        false,
                    )),
            )
            .child(div().flex().justify_end().child(rows::jump_pill(p, 2)))
    }

    fn render_permissions(p: Palette, cx: &App) -> impl IntoElement {
        scroll("gallery-permissions").child(
            arcade::card(p)
                .border_color(rgb(p.warning))
                .child(arcade::section_rule(p, "SESSION PERMISSIONS", cx))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button("gal-scope-this", "This session").selected(true))
                        .child(button("gal-scope-next", "Next conversation")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(p, Tone::Muted, "THIS SESSION", cx))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(arcade::flame(p, 0))
                                .child(arcade::status_pill(p, Tone::Warning, "YOLO", cx)),
                        ),
                )
                .child(mode_option(
                    p,
                    "gal-mode-read",
                    "Read only",
                    "Read files. Ask before writing or running outside the sandbox.",
                    false,
                    false,
                    cx,
                ))
                .child(mode_option(
                    p,
                    "gal-mode-workspace",
                    "Workspace",
                    "Edit the workspace. Ask you before leaving the sandbox.",
                    false,
                    false,
                    cx,
                ))
                .child(mode_option(
                    p,
                    "gal-mode-yolo",
                    "YOLO",
                    "Full filesystem and network access. Run commands without approval.",
                    true,
                    true,
                    cx,
                ))
                .child(arcade::primary_keycap(button("gal-apply", "Apply"), p)),
        )
    }

    fn mode_option(
        p: Palette,
        id: &'static str,
        label: &'static str,
        description: &'static str,
        selected: bool,
        yolo: bool,
        cx: &App,
    ) -> gpui::Div {
        let border = if selected && yolo {
            p.warning
        } else if selected {
            p.accent
        } else {
            p.line
        };
        let mut row = column()
            .gap(px(6.))
            .p(px(12.))
            .rounded(px(arcade::CONTROL_RADIUS))
            .bg(rgb(p.nav))
            .border_1()
            .border_color(rgb(border))
            .child(button(id, label).w_full().selected(selected));
        if yolo {
            row = row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(arcade::flame(p, 0))
                    .child(arcade::status_pill(
                        p,
                        Tone::Warning,
                        "BYPASSES APPROVALS",
                        cx,
                    )),
            );
        }
        row.child(div().text_xs().text_color(rgb(p.muted)).child(description))
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use gpui_gallery::render;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gallery_scene_theme_and_text_size_flags() {
        assert_eq!(parse_args(["ox-mobile"]), None);
        assert_eq!(parse_args(["ox-mobile", "--arcade-gallery=unknown"]), None);
        assert_eq!(
            parse_args(["ox-mobile", "--arcade-gallery=projects"]),
            Some(GalleryConfig {
                scene: GalleryScene::Projects,
                light: false,
                largest_text: false,
            })
        );
        assert_eq!(
            parse_args([
                "ox-mobile",
                "--arcade-gallery=permissions",
                "--arcade-light",
                "--arcade-text=largest",
            ]),
            Some(GalleryConfig {
                scene: GalleryScene::Permissions,
                light: true,
                largest_text: true,
            })
        );
    }

    #[test]
    fn every_gallery_scene_round_trips_by_slug() {
        for scene in [
            GalleryScene::Projects,
            GalleryScene::Conversation,
            GalleryScene::Approval,
            GalleryScene::Permissions,
        ] {
            assert_eq!(GalleryScene::parse(scene.slug()), Some(scene));
            assert!(!scene.title().is_empty());
        }
    }
}
