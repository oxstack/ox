//! CI launch of the real mobile terminal with a disposable signed phone pairing.
use crate::terminal::Terminal;
use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled, Task, Window, div,
};
use ox_host_web::client::{self, Invitation, PairedClient};
use serde::Deserialize;
use std::io;

#[derive(Deserialize)]
pub(crate) struct Config {
    origin: String,
    port: u16,
    code: String,
    pub(crate) preview: Option<crate::mobile::preview_smoke::Fixture>,
    /// Open this agent session instead of a shell, with fixes for misspelled
    /// words on, and type what the runner writes to `terminal-smoke-type`.
    session: Option<(ox_desk_core::host_protocol::Scope, String)>,
}

impl Config {
    pub(crate) fn pair(self) -> io::Result<PairedClient> {
        client::know_simulator_host(&self.origin, self.port)?;
        let invitation = Invitation::parse(&self.origin, &self.code)?;
        let (_, identity) = crate::device_identity::local();
        let credential = client::runtime()?.block_on(client::register_phone(
            invitation,
            "Paired terminal smoke",
            &identity,
        ))?;
        Ok(PairedClient::new(&self.origin, &credential)?.with_identity(identity))
    }
}

pub(crate) fn requested() -> Option<Config> {
    launch_argument().map(|value| serde_json::from_str(&value).expect("paired terminal config"))
}

#[cfg(target_os = "ios")]
fn launch_argument() -> Option<String> {
    std::env::args()
        .skip_while(|arg| arg != "--paired-terminal-smoke")
        .nth(1)
}

#[cfg(target_os = "android")]
fn launch_argument() -> Option<String> {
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
            .new_string("ox-paired-terminal-smoke")
            .map_err(|error| error.to_string())?;
        let value = env
            .call_method(
                &intent,
                jni_str!("getStringExtra"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&key)],
            )
            .and_then(|value| value.l())
            .map_err(|error| error.to_string())?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(gpui_mobile::android::jni::get_string(env, &value)))
    })
    .unwrap_or_default()
}

pub(crate) fn report(message: &str) {
    #[cfg(target_os = "ios")]
    eprintln!("OX paired terminal {message}");
    #[cfg(target_os = "android")]
    log::info!("OX paired terminal {message}");
}

pub(crate) struct Smoke {
    terminal: Option<Entity<Terminal>>,
    stage: u8,
    /// The fix last reported to the runner.
    fix: Option<serde_json::Value>,
    /// The software keyboard's inset, as `Mobile` follows it.
    #[cfg(target_os = "android")]
    keyboard_px: i32,
    #[cfg(target_os = "android")]
    _keyboard: Task<()>,
    _pairing: Task<()>,
    _input: Task<()>,
}

impl Smoke {
    pub(crate) fn new(mut config: Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = config.session.take();
        let input = if session.is_some() {
            crate::preferences::save_terminal_spelling(true).expect("save the spelling choice");
            Self::typing(window, cx)
        } else {
            Self::input(window, cx)
        };
        let executor = cx.background_executor().clone();
        // Lay the terminal out against the status bar, navigation bar and
        // keyboard as the app's terminal screen does, so the screenshots show
        // what a user sees.
        #[cfg(target_os = "android")]
        let (keyboard_px, changes) = crate::android_ime::watch();
        #[cfg(target_os = "android")]
        crate::android_ime::install();
        Self {
            terminal: None,
            stage: 0,
            fix: None,
            #[cfg(target_os = "android")]
            keyboard_px,
            #[cfg(target_os = "android")]
            _keyboard: cx.spawn_in(window, async move |this, cx| {
                while let Ok(bottom) = changes.recv_async().await {
                    if this
                        .update(cx, |smoke, cx| {
                            smoke.keyboard_px = bottom;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }),
            _pairing: cx.spawn_in(window, async move |this, cx| {
                let result = executor.spawn(async move { config.pair() }).await;
                let _ = this.update_in(cx, |smoke, window, cx| match result {
                    Ok(client) => {
                        let terminal = cx.new(|cx| match session {
                            Some((scope, thread)) => {
                                Terminal::new_session(client, scope, thread, None, window, cx)
                            }
                            None => Terminal::new_host(client, "CI host".into(), window, cx),
                        });
                        cx.observe(&terminal, |_, _, cx| cx.notify()).detach();
                        smoke.terminal = Some(terminal);
                        cx.notify();
                    }
                    Err(error) => report(&format!("failed pairing: {error}")),
                });
            }),
            _input: input,
        }
    }

    fn input(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        use std::time::Duration;

        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            for step in 0..3 {
                let path = crate::storage::path(&format!("terminal-smoke-input-{step}"))
                    .expect("private smoke input path");
                // Wait until the runner has captured the rendered checkpoint.
                while !path.is_file() {
                    executor.timer(Duration::from_millis(150)).await;
                }
                if step == 1 {
                    let _ = this.update_in(cx, |smoke, window, cx| smoke.compose(window, cx));
                    continue;
                }
                if let Err(error) = submit_input(step) {
                    report(&format!("failed to submit keyboard input: {error}"));
                    return;
                }
            }
        })
    }

    /// Type each text the runner leaves, one letter at a time.
    fn typing(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |_, _| {
            gpui_mobile::show_keyboard();
            let path = crate::storage::path("terminal-smoke-type").expect("private smoke path");
            loop {
                executor.timer(std::time::Duration::from_millis(100)).await;
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                std::fs::remove_file(&path).expect("take the typed text");
                for character in text.chars() {
                    if let Err(error) = type_text(&character.to_string()) {
                        report(&format!("failed to type: {error}"));
                        return;
                    }
                    executor.timer(std::time::Duration::from_millis(30)).await;
                }
            }
        })
    }

    /// Tell the runner what the chip offers and where it is.
    fn report_fix(&mut self, window: &Window, cx: &gpui::App) {
        let Some(terminal) = &self.terminal else {
            return;
        };
        let fix = terminal.read(cx).smoke_fix(window.scale_factor());
        if self.fix.as_ref() != Some(&fix) {
            report(&format!("fix {fix}"));
            self.fix = Some(fix);
        }
    }

    /// Photograph the compose line. The program keeps the focus, so the last
    /// input still reaches it.
    fn compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.terminal {
            terminal.update(cx, |terminal, cx| {
                terminal.smoke_compose("Explain why the last test failed", window, cx);
            });
        }
        window.on_next_frame(|_, _| report("compose"));
        cx.notify();
    }

    /// The iPhone's compose line is UIKit's, which `Mobile` shows in the app.
    #[cfg(target_os = "ios")]
    fn show_composer(&self, cx: &gpui::App) {
        use crate::ios_composer::{self, Controls};
        let draft = self
            .terminal
            .as_ref()
            .and_then(|terminal| terminal.read(cx).composer());
        let shown = draft.is_some();
        ios_composer::show(
            1,
            0,
            Controls {
                visible: shown,
                conversation: shown,
                terminal: shown,
                can_submit: shown,
                running: false,
                // The private question editor uses a GPUI field. UIKit's
                // terminal line never inherits the conversation draft.
                queue_next: false,
                editing: false,
                can_attach_file: false,
                enter_sends: false,
                attachments: false,
                can_attach: false,
                can_read_transcript: false,
            },
            draft.unwrap_or_default(),
            &[],
        );
    }

    fn checkpoint(&mut self, cx: &Context<Self>) -> Option<String> {
        let terminal = self.terminal.as_ref()?.read(cx);
        if self.stage < 3
            && let Some(outcome) = terminal.smoke_outcome()
        {
            let complete = self.stage == 2;
            self.stage = 3;
            return Some(match outcome {
                Ok(()) if complete => "exit 0".into(),
                Ok(()) => "failed: terminal exited before both checkpoints".into(),
                Err(error) => format!("failed: {error}"),
            });
        }
        let label = match self.stage {
            0 => "READY",
            1 => "INPUT OK",
            _ => return None,
        };
        let grid = terminal.smoke_grid()?;
        let rows: Vec<_> = grid
            .rows
            .iter()
            .take(6)
            .map(|row| row.cells.iter().take(10).collect::<Vec<_>>())
            .collect();
        let text: String = rows
            .get(3)?
            .iter()
            .skip(2)
            .map(|cell| cell.text.as_str())
            .collect();
        if text != label || grid.size.0 < 6 || grid.size.1 < 10 {
            return None;
        }
        self.stage += 1;
        Some(format!(
            "grid {}",
            serde_json::json!({
                "label": label, "size": grid.size, "cursor": grid.cursor, "rows": rows,
                "background": grid.presentation.background
            })
        ))
    }
}

impl Render for Smoke {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(message) = self.checkpoint(cx) {
            window.on_next_frame(move |_, _| report(&message));
        }
        self.report_fix(window, cx);
        #[cfg(target_os = "ios")]
        self.show_composer(cx);
        #[cfg(target_os = "android")]
        let insets = crate::screen_insets::android(window, self.keyboard_px);
        #[cfg(target_os = "ios")]
        let insets = gpui::Edges::<gpui::Pixels>::default();
        // The terminal screen's hairline margin in `Mobile::render`.
        let margin = gpui::px(4.);
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(insets.top + margin)
            .pr(insets.right + margin)
            .pb(insets.bottom + margin)
            .pl(insets.left + margin)
            .children(self.terminal.clone())
    }
}

#[cfg(target_os = "ios")]
fn submit_input(index: usize) -> Result<(), String> {
    use core_foundation::{base::TCFType as _, string::CFString};
    use gpui_mobile::ios::ffi::{gpui_ios_get_window, gpui_ios_handle_text_input};

    let window = gpui_ios_get_window();
    if window.is_null() {
        return Err("paired terminal window is unavailable".into());
    }
    for commit in if index == 0 {
        ["ox7", "\n"].as_slice()
    } else {
        &["q"]
    } {
        // CFString is toll-free bridged to NSString. Feed the platform text
        // dispatch that calls the focused terminal input handler.
        let text = CFString::new(commit);
        gpui_ios_handle_text_input(window, text.as_concrete_TypeRef().cast_mut().cast());
    }
    Ok(())
}

#[cfg(target_os = "android")]
fn submit_input(index: usize) -> Result<(), String> {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};
    use jni::{jni_sig, jni_str, objects::JValue};

    if index == 0 {
        gpui_mobile::show_keyboard();
    }
    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, "dev.ox.mobile.PairedTerminalInput")?;
        env.call_static_method(
            &class,
            jni_str!("commit"),
            jni_sig!("(Landroid/app/Activity;Z)V"),
            &[JValue::Object(&activity), JValue::Bool(index == 0)],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
}

#[cfg(target_os = "ios")]
fn type_text(text: &str) -> Result<(), String> {
    use core_foundation::{base::TCFType as _, string::CFString};
    use gpui_mobile::ios::ffi::{gpui_ios_get_window, gpui_ios_handle_text_input};

    let window = gpui_ios_get_window();
    if window.is_null() {
        return Err("paired terminal window is unavailable".into());
    }
    let text = CFString::new(text);
    gpui_ios_handle_text_input(window, text.as_concrete_TypeRef().cast_mut().cast());
    Ok(())
}

#[cfg(target_os = "android")]
fn type_text(text: &str) -> Result<(), String> {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};
    use jni::{jni_sig, jni_str, objects::JValue};

    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, "dev.ox.mobile.PairedTerminalInput")?;
        let text = env.new_string(text).map_err(|error| error.to_string())?;
        env.call_static_method(
            &class,
            jni_str!("type"),
            jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
            &[JValue::Object(&activity), JValue::Object(&text)],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    })
}
