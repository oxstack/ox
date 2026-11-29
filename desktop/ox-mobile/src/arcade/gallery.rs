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
    Permissions,
}

impl GalleryScene {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Conversation => "conversation",
            Self::Permissions => "permissions",
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Projects => "Projects",
            Self::Conversation => "Conversation",
            Self::Permissions => "Session permissions",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "projects" => Some(Self::Projects),
            "conversation" => Some(Self::Conversation),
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
        mobile::{button, column, scroll},
    };
    use gpui::{App, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px, rgb};
    use gpui_component::{ActiveTheme as _, Selectable as _, button::ButtonVariants as _};
    use ox_desk_core::cartridge::Cartridge;
    use std::sync::atomic::{AtomicBool, Ordering};

    static LOGGED: AtomicBool = AtomicBool::new(false);

    pub(crate) fn render(scene: GalleryScene, cx: &App) -> impl IntoElement {
        if !LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!("OX Mobile arcade gallery laid out: {}", scene.slug());
        }
        let p = Palette::get(cx);
        match scene {
            GalleryScene::Projects => render_projects(p, cx).into_any_element(),
            GalleryScene::Conversation => render_conversation(p, cx).into_any_element(),
            GalleryScene::Permissions => render_permissions(p, cx).into_any_element(),
        }
    }

    fn render_projects(p: Palette, cx: &App) -> impl IntoElement {
        scroll("gallery-projects")
            .child(arcade::section_rule(p, "HOST & DISCOVERY", cx))
            .child(
                arcade::card(p)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(arcade::eyebrow(p, Tone::Accent, "PAIRED HOST", cx))
                            .child(arcade::status_pill(p, Tone::Success, "CONNECTED", cx)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child("studio-mac.tailnet"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button("gal-switch", "Switch host"))
                            .child(button("gal-live", "Live sessions"))
                            .child(button("gal-browse", "Browse folders")),
                    ),
            )
            .child(arcade::section_rule(p, "PROJECTS", cx))
            .child(project_card(
                p,
                "ox",
                "/Users/oscar/Work/ox",
                Cartridge::Codex,
                Some((Tone::Warning, "NEEDS YOU")),
                cx,
            ))
            .child(project_card(
                p,
                "arcade-synth",
                "/Users/oscar/Work/arcade-synth",
                Cartridge::Claude,
                Some((Tone::Success, "LIVE")),
                cx,
            ))
            .child(project_card(
                p,
                "mobile-client",
                "/Users/oscar/Work/mobile-client",
                Cartridge::Antigravity,
                None,
                cx,
            ))
            .child(
                arcade::card(p)
                    .items_center()
                    .py(px(16.))
                    .child(arcade::ox(p, 0, 2.))
                    .child(arcade::eyebrow(p, Tone::Accent, "READY · PRESS START", cx))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child("Tap any project to jump straight into a route."),
                    ),
            )
    }

    fn project_card(
        p: Palette,
        name: &'static str,
        path: &'static str,
        cartridge: Cartridge,
        badge: Option<(Tone, &'static str)>,
        cx: &App,
    ) -> gpui::Div {
        let mut card = arcade::card(p);
        if let Some((Tone::Warning, _)) = badge {
            card = card.border_color(rgb(p.warning));
        }
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(arcade::cartridge(p, cartridge, true))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(name),
                    ),
            );
        if let Some((tone, label)) = badge {
            row = row.child(arcade::status_pill(p, tone, label, cx));
        }
        card.child(row).child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .truncate()
                .text_color(rgb(p.muted))
                .child(path),
        )
    }

    fn render_conversation(p: Palette, cx: &App) -> impl IntoElement {
        scroll("gallery-conversation")
            .child(
                arcade::card(p)
                    .p(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(arcade::cartridge(p, Cartridge::Codex, true))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Ship OX Arcade mobile design"),
                            )
                            .child(button("gal-tools", "Tools")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(button("gal-perms", "Permissions"))
                            .child(button("gal-model", "Model"))
                            .child(button("gal-workers", "Workers (2)"))
                            .child(button("gal-find", "Find")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(px(arcade::CARD_RADIUS))
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.line))
                    .child(div().w(px(3.)).flex_shrink_0().bg(rgb(p.accent)))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .p(px(12.))
                            .child(arcade::eyebrow(p, Tone::Accent, "YOU", cx))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(p.fg))
                                    .child("Run the mobile test suite and verify dark + light contrast."),
                            ),
                    ),
            )
            .child(
                arcade::card(p)
                    .child(arcade::eyebrow(p, Tone::Success, "AGENT", cx))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(p.fg))
                            .child("All 342 host tests pass. Ready to run the full iOS simulator check on the host."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .rounded(px(arcade::CARD_RADIUS))
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.warning))
                    .child(div().w(px(3.)).flex_shrink_0().bg(rgb(p.warning)))
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .p(px(12.))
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
                                    .child("cargo test --locked -p ox-mobile"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .child(button("gal-copy-cmd", "Copy command")),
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
            .gap_1()
            .p(px(8.))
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
            GalleryScene::Permissions,
        ] {
            assert_eq!(GalleryScene::parse(scene.slug()), Some(scene));
            assert!(!scene.title().is_empty());
        }
    }
}
