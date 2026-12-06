use crate::{
    arcade::{self, Palette},
    terminal_grid_view,
};
use gpui::{Context, IntoElement, ParentElement, Render, Styled, Window, canvas, div, px};
use ox_host_web::terminal_protocol::Grid;

#[cfg(target_os = "ios")]
pub(crate) fn requested() -> bool {
    std::env::args_os().any(|arg| arg == "--terminal-grid-test")
}

#[cfg(target_os = "android")]
pub(crate) fn requested() -> bool {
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
        let key = env
            .new_string("ox-terminal-grid-test")
            .map_err(|error| error.to_string())?;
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

pub(crate) struct TerminalGridSmoke(Grid);

impl TerminalGridSmoke {
    pub(crate) fn new() -> Self {
        let grid = serde_json::from_str(
            r#"{
            "size":[3,6],
            "cursor":[2,2],
            "rows":[
                {"cells":[{"t":"R","f":[255,0,0],"b":[0,0,255]},{"t":"E"},{"t":"D"},{},{},{}]},
                {"cells":[{"t":"界","w":"d"},{"w":"c"},{"t":"é"},{},{},{}]},
                {"cells":[{"t":">"},{},{},{},{},{}]}
            ]
        }"#,
        )
        .expect("decode terminal grid fixture");
        Self(grid)
    }
}

impl Render for TerminalGridSmoke {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let rows = terminal_grid_view::rows(&self.0, palette.fg, palette.nav, palette.accent);
        assert_eq!(rows.len(), 3);
        arcade::mono_well(palette, cx)
            .w_full()
            .gap_0()
            .children(rows.into_iter().map(|row| div().h(px(20.)).child(row)))
            .child(
                canvas(
                    |_, _, _| {},
                    |bounds, (), _, _| {
                        assert!(bounds.size.width > px(0.));
                        #[cfg(target_os = "ios")]
                        eprintln!("OX Mobile painted the terminal grid");
                        #[cfg(target_os = "android")]
                        log::info!("OX Mobile painted the terminal grid");
                    },
                )
                .w_full()
                .h(px(1.)),
            )
    }
}
