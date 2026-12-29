//! Settings › About OX Mobile: which app and host versions are talking. The
//! phone and the host update separately, so a report needs both.
use crate::{
    arcade::{self, Palette, Tone},
    code_copy, device_identity,
    mobile::{Mobile, scroll},
    settings_ui,
};
use gpui::{Context, IntoElement, ParentElement as _, Styled as _, div, rgb};

const PLATFORM: &str = if cfg!(target_os = "ios") {
    "iOS"
} else {
    "Android"
};

/// The Settings row's subtitle.
pub(crate) fn summary() -> String {
    match device_identity::installed() {
        "" => "Version unknown".to_owned(),
        version => format!("Version {version}"),
    }
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let installed = device_identity::installed();
    let host = app
        .updates
        .status
        .as_ref()
        .map(|status| status.installed.clone());
    let details = settings_ui::about_details(installed, PLATFORM, host.as_deref());
    let copy = code_copy::copy_pill(
        "about-copy",
        palette,
        palette.panel,
        "about-details".to_owned(),
        details.into(),
        "version details",
        false,
        cx,
    );
    let line = |label: &'static str, value: String| {
        div()
            .flex()
            .flex_wrap()
            .justify_between()
            .gap_2()
            .child(div().text_color(rgb(palette.muted)).child(label))
            .child(div().text_color(rgb(palette.fg)).child(value))
    };
    let host = match (&app.client, host) {
        (None, _) => "No host open".to_owned(),
        (Some(_), Some(version)) => version,
        (Some(_), None) => "Not read yet".to_owned(),
    };
    scroll("about").child(
        arcade::card(palette)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(palette, Tone::Accent, "VERSIONS", cx))
                    .child(copy),
            )
            .child(line(
                "OX Mobile",
                settings_ui::version_or_unknown(installed).to_owned(),
            ))
            .child(line("Platform", PLATFORM.to_owned()))
            .child(line("OX on the host", host)),
    )
}
