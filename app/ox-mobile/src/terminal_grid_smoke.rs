use crate::{
    arcade::{self, Palette},
    terminal_grid_view,
};
use gpui::{Context, IntoElement, ParentElement, Render, Styled, Window, canvas, px, size};
use gpui_component::ActiveTheme as _;
use ox_host_web::terminal_protocol::Grid;

#[cfg(target_os = "ios")]
pub(crate) fn requested() -> bool {
    std::env::args_os().any(|arg| arg == "--terminal-grid-test")
}

#[cfg(target_os = "android")]
pub(crate) fn requested() -> bool {
    launch_flag("ox-terminal-grid-test")
}

/// A boolean extra of the intent that started the debug app.
#[cfg(target_os = "android")]
pub(crate) fn launch_flag(name: &str) -> bool {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::{jni_sig, jni_str, objects::JValue};

    with_env(|env| {
        let activity = activity(env)?;
        let intent = env
            .call_method(
                &activity,
                jni_str!("getIntent"),
                jni_sig!("()Landroid/content/Intent;"),
                &[],
            )
            .and_then(|value| value.l())
            .map_err(|error| error.to_string())?;
        let key = env.new_string(name).map_err(|error| error.to_string())?;
        env.call_method(
            &intent,
            jni_str!("getBooleanExtra"),
            jni_sig!("(Ljava/lang/String;Z)Z"),
            &[JValue::Object(&key), JValue::Bool(false)],
        )
        .and_then(|value| value.z())
        .map_err(|error| error.to_string())
    })
    .unwrap_or(false)
}

pub(crate) struct TerminalGridSmoke(Grid, terminal_grid_view::Display);

impl TerminalGridSmoke {
    pub(crate) fn new() -> Self {
        let grid = serde_json::from_str(
            r#"{
            "size":[5,8],
            "cursor":[1,6],
            "rows":[
                {"cells":[{"t":"R","f":[255,0,0],"b":[0,0,255]},{"t":"E"},{"t":"D"},{},{},{},{},{}]},
                {"cells":[{"t":"界","w":"d"},{"w":"c"},{"t":"é","v":true},{"t":"👩‍💻","w":"d"},{"w":"c"},{"t":"→","b":[0,0,255]},{"t":"X"},{"t":"󰆍"}]},
                {"cells":[{"t":"┌"},{"t":"─"},{"t":"┬"},{"t":"─"},{"t":"┐"},{},{},{}]},
                {"cells":[{"t":"└"},{"t":"─"},{"t":"┴"},{"t":"─"},{"t":"┘"},{},{},{}]},
                {"cells":[{"t":"W"},{"t":"i"},{"t":"0"},{"t":"."},{"t":"l"},{"t":"M"},{"t":"W"},{"t":"i"}]}
            ]
        }"#,
        )
        .expect("decode terminal grid fixture");
        Self(grid, terminal_grid_view::Display::default())
    }
}

impl Render for TerminalGridSmoke {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let font = self.1.mobile_font(cx);
        let font_size = cx.theme().mono_font_size;
        let width = terminal_grid_view::cell_advance(window, &font, font_size);
        // An untracked run provides independent positions from CoreText or cosmic-text.
        // A proportional family or an extra device-scale/zoom factor breaks this comparison.
        let text = window.text_system();
        let sample = "Wi0.lMWi";
        for size in [font_size, font_size * 1.1] {
            let advance = terminal_grid_view::cell_advance(window, &font, size);
            let line = text.shape_line(
                sample.into(),
                size,
                &[gpui::TextRun {
                    len: sample.len(),
                    font: font.clone(),
                    ..Default::default()
                }],
                None,
            );
            for column in 0..=sample.len() {
                let x = line.x_for_index(column);
                assert!(
                    (x - advance * column as f32).abs() < px(0.1),
                    "{} {size:?}, column {column}: shaped x={x:?}, cell={advance:?}",
                    font.family
                );
            }
        }
        let family = font.family.clone();
        arcade::mono_well(palette, cx)
            .w_full()
            .gap_0()
            .child(self.1.view(
                &self.0,
                [palette.fg, palette.nav, palette.accent],
                font,
                font_size,
                size(width, font_size * 1.35),
                palette.motion,
                cx,
            ))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), _, _| {
                        assert!(bounds.size.width > px(0.));
                        #[cfg(target_os = "ios")]
                        eprintln!("OX Mobile painted the terminal grid: {family} {font_size:?}, cell {width:?}");
                        #[cfg(target_os = "android")]
                        log::info!("OX Mobile painted the terminal grid: {family} {font_size:?}, cell {width:?}");
                    },
                )
                .w_full()
                .h(px(1.)),
            )
    }
}
