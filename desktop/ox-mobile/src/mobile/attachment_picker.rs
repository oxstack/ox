use super::{Mobile, Scope, Screen, button, column};
use crate::{
    arcade::{self, Palette, Tone},
    image_attachments,
};
use gpui::{
    Context, FontWeight, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::button::ButtonVariants as _;
use ox_desk_core::{mentions::ImageInput, store::Connection};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

pub(super) struct Event {
    request: u64,
    result: Result<Option<Vec<u8>>, &'static str>,
}

static EVENTS: Mutex<Option<flume::Sender<Event>>> = Mutex::new(None);
static SERIAL: AtomicU64 = AtomicU64::new(1);

pub(super) fn events() -> flume::Receiver<Event> {
    let (sender, receiver) = flume::bounded(1);
    *EVENTS.lock().expect("image picker event slot poisoned") = Some(sender);
    receiver
}

#[cfg(target_os = "ios")]
unsafe extern "C" {
    fn ox_mobile_pick_image(
        request: u64,
        budget: usize,
        callback: unsafe extern "C" fn(u64, i32, *const u8, usize),
    );
}

#[cfg(target_os = "ios")]
unsafe extern "C" fn receive(request: u64, status: i32, bytes: *const u8, len: usize) {
    let bytes = (!bytes.is_null() && len <= image_attachments::MAX_BYTES).then(|| {
        // UIKit keeps the coordinated read alive for this callback.
        unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec()
    });
    report(request, status, bytes);
}

#[cfg(target_os = "ios")]
fn open_picker(request: u64, budget: usize) {
    // Presentation and callback are both dispatched to the UIKit main thread.
    unsafe { ox_mobile_pick_image(request, budget, receive) }
}

#[cfg(target_os = "android")]
fn open_picker(request: u64, budget: usize) {
    use jni::objects::JValue;
    let result = gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class =
            gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXImagePickerActivity")?;
        env.call_static_method(
            &class,
            jni::jni_str!("open"),
            jni::jni_sig!("(Landroid/app/Activity;JI)V"),
            &[
                JValue::Object(&activity),
                JValue::Long(request as i64),
                JValue::Int(budget as i32),
            ],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
    if result.is_err() {
        report(request, 3, None);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ox_mobile_OXImagePickerActivity_nativeResult<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    request: i64,
    status: i32,
    data: jni::objects::JByteArray<'local>,
) {
    let result = if status == 0 {
        env.with_env(|env| -> jni::errors::Result<Option<Vec<u8>>> {
            if data.is_null() || data.len(env)? > image_attachments::MAX_BYTES {
                return Ok(None);
            }
            env.convert_byte_array(data).map(Some)
        })
        .resolve::<jni::errors::LogErrorAndDefault>()
    } else {
        None
    };
    report(request as u64, status, result);
}

fn report(request: u64, status: i32, bytes: Option<Vec<u8>>) {
    let failed = "Could not read this image. Choose a locally available image and try again.";
    let result = match status {
        0 => bytes.map(Some).ok_or(failed),
        1 => Ok(None),
        2 => Err("Choose up to four images totaling 6 MiB or less."),
        _ => Err(failed),
    };
    if let Some(sender) = EVENTS
        .lock()
        .expect("image picker event slot poisoned")
        .as_ref()
    {
        let _ = sender.try_send(Event { request, result });
    }
}

#[derive(Default)]
pub(super) struct Picker {
    pending: Option<Pending>,
}

struct Pending {
    request: u64,
    binding: Option<Binding>,
}

#[derive(Clone, PartialEq, Eq)]
struct Binding {
    pairing: u64,
    scope: Scope,
    owner: Option<String>,
}

impl Picker {
    pub(super) fn invalidate(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            // Keep one native picker/read in flight until the platform reports it.
            pending.binding = None;
        }
    }
}

impl Mobile {
    fn attachment_binding(&self) -> Option<Binding> {
        if self.screen != Screen::Conversation
            || self
                .session_actions
                .thread()
                .is_some_and(|thread| self.owner() == Some(thread))
            || self.access_picker.belongs_to(self.owner())
        {
            return None;
        }
        Some(Binding {
            pairing: self.pairing_epoch,
            scope: self.scope.clone()?,
            owner: self.owner().map(str::to_owned),
        })
    }

    fn attachment_budget(&self) -> Option<usize> {
        if !self.can_submit() {
            return None;
        }
        let store = self.store()?;
        let owner = self.owner();
        (store.state() == &Connection::Ready && store.replica_can_attach_image(owner))
            .then(|| image_attachments::remaining(store.draft_images(owner)))
    }

    pub(super) fn can_attach_from_composer(&self) -> bool {
        self.attachment_binding().is_some()
            && self.image_picker.pending.is_none()
            && self.attachment_budget().is_some_and(|budget| budget > 0)
    }

    pub(super) fn pick_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binding) = self.attachment_binding() else {
            return;
        };
        let Some(budget) = self.attachment_budget().filter(|budget| *budget > 0) else {
            return;
        };
        if self.image_picker.pending.is_some() {
            return;
        }
        let request = SERIAL.fetch_add(1, Ordering::Relaxed);
        self.image_picker.pending = Some(Pending {
            request,
            binding: Some(binding),
        });
        self.clear_error();
        window.blur(cx);
        open_picker(request, budget);
        cx.notify();
    }

    pub(super) fn finish_image_pick(&mut self, event: Event, cx: &mut Context<Self>) {
        let Some(pending) = self.image_picker.pending.as_ref() else {
            return;
        };
        if pending.request != event.request {
            return;
        }
        let pending = self.image_picker.pending.take().unwrap();
        cx.notify();
        if pending.binding.is_none() || pending.binding != self.attachment_binding() {
            return;
        }
        let Some(budget) = self.attachment_budget() else {
            return;
        };
        match event.result.and_then(|bytes| {
            bytes
                .map(|bytes| image_attachments::encode(&bytes, budget))
                .transpose()
        }) {
            Ok(Some(image)) => {
                let owner = self.owner().map(str::to_owned);
                if let Some(store) = self.store_mut() {
                    store.attach_image(owner.as_deref(), image);
                }
            }
            Ok(None) => {}
            Err(message) => self.failure(std::io::Error::other(message), cx),
        }
    }

    pub(super) fn attachment_controls(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let binding = self.attachment_binding()?;
        let store = self.store()?;
        let owner = binding.owner.as_deref();
        let images = store.draft_images(owner);
        let budget = self.attachment_budget();
        if budget.is_none() && images.is_empty() {
            return None;
        }
        let picker_open = self.image_picker.pending.is_some();
        let warning = store.image_model_warning(owner);
        // The native iOS composer and Android composer row host the photo
        // attach control right next to the message box; keep this area focused
        // on attached image chips, picker feedback, and model warnings.
        if images.is_empty() && !picker_open && warning.is_none() {
            return None;
        }
        let p = Palette::get(cx);
        Some(
            column()
                .when(self.conversation_tools_open, |footer| {
                    footer.flex_shrink_0()
                })
                .when(!images.is_empty(), |view| {
                    view.child(arcade::card(p).py(px(8.)).child(
                        div().flex().flex_wrap().items_center().gap_2().children(
                            images.iter().enumerate().map(|(index, image)| {
                                let expected = image.clone();
                                let binding = binding.clone();
                                let kind = match image {
                                    ImageInput::Clipboard(mime, _) => {
                                        mime.trim_start_matches("image/").to_uppercase()
                                    }
                                    ImageInput::File(_) => "IMAGE".to_owned(),
                                };
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .pl(px(8.))
                                    .pr(px(4.))
                                    .py(px(2.))
                                    .rounded(px(arcade::CONTROL_RADIUS))
                                    .bg(rgb(p.nav))
                                    .border_1()
                                    .border_color(rgb(p.line))
                                    .child(arcade::status_pill(p, Tone::Accent, kind, cx))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.fg))
                                            .child(format!("#{}", index + 1)),
                                    )
                                    .child(
                                        button(("remove-attached-image", index), "×")
                                            .ghost()
                                            .accessibility_label(format!(
                                                "Remove image {}",
                                                index + 1
                                            ))
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                if app.attachment_binding().as_ref()
                                                    != Some(&binding)
                                                {
                                                    return;
                                                }
                                                let owner = binding.owner.as_deref();
                                                if let Some(store) = app.store_mut()
                                                    && store
                                                        .draft_images(owner)
                                                        .get(index)
                                                        .is_some_and(|item| {
                                                            same_image(item, &expected)
                                                        })
                                                {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    store.remove_image(owner, index);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            }),
                        ),
                    ))
                })
                .when(picker_open && budget.is_some(), |view| {
                    view.child(arcade::banner(
                        p,
                        Tone::Accent,
                        "PHOTO PICKER",
                        "Choosing image…",
                        cx,
                    ))
                })
                .when_some(warning, |view, message| {
                    view.child(arcade::banner(
                        p,
                        Tone::Warning,
                        "IMAGE WARNING",
                        message,
                        cx,
                    ))
                }),
        )
    }
}

fn same_image(current: &ImageInput, expected: &ImageInput) -> bool {
    match (current, expected) {
        (ImageInput::Clipboard(_, current), ImageInput::Clipboard(_, expected)) => {
            Arc::ptr_eq(current, expected)
        }
        (ImageInput::File(current), ImageInput::File(expected)) => current == expected,
        _ => false,
    }
}
