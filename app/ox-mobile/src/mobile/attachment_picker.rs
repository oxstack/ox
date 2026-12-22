use super::{Mobile, Scope, Screen, button, column};
use crate::{
    arcade::{self, Palette, Tone},
    image_attachments,
};
use gpui::{
    AppContext as _, Context, FontWeight, IntoElement, ParentElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::button::ButtonVariants as _;
use ox_desk_core::{mentions::ImageInput, store::Connection};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

pub(super) struct Event {
    request: u64,
    result: Result<Option<Picked>, &'static str>,
}

struct Picked {
    bytes: Vec<u8>,
    name: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Files,
    #[cfg(target_os = "ios")]
    Photos,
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
        photos: bool,
        all_files: bool,
        callback: unsafe extern "C" fn(u64, i32, *const u8, usize, *const std::ffi::c_char),
    );
}

#[cfg(target_os = "ios")]
unsafe extern "C" fn receive(
    request: u64,
    status: i32,
    bytes: *const u8,
    len: usize,
    name: *const std::ffi::c_char,
) {
    let bytes =
        (status == 0 && (len == 0 || !bytes.is_null()) && len <= image_attachments::MAX_BYTES)
            .then(|| {
                // UIKit keeps the coordinated read alive for this callback.
                Picked {
                    bytes: if len == 0 {
                        Vec::new()
                    } else {
                        unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec()
                    },
                    name: (!name.is_null()).then(|| {
                        unsafe { std::ffi::CStr::from_ptr(name) }
                            .to_string_lossy()
                            .into_owned()
                    }),
                }
            });
    report(request, status, bytes);
}

#[cfg(target_os = "ios")]
fn open_picker(request: u64, budget: usize, source: Source, all_files: bool) {
    // Presentation and callback are both dispatched to the UIKit main thread.
    unsafe {
        ox_mobile_pick_image(
            request,
            budget,
            source == Source::Photos,
            all_files,
            receive,
        )
    }
}

#[cfg(target_os = "android")]
fn open_picker(request: u64, budget: usize, _source: Source, all_files: bool) {
    use jni::objects::JValue;
    let result = gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class =
            gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXImagePickerActivity")?;
        env.call_static_method(
            &class,
            jni::jni_str!("open"),
            jni::jni_sig!("(Landroid/app/Activity;JIZ)V"),
            &[
                JValue::Object(&activity),
                JValue::Long(request as i64),
                JValue::Int(budget as i32),
                JValue::Bool(all_files),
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
    name: jni::objects::JString<'local>,
) {
    let result = if status == 0 {
        env.with_env(|env| -> jni::errors::Result<Option<Picked>> {
            if data.is_null() || data.len(env)? > image_attachments::MAX_BYTES {
                return Ok(None);
            }
            let name = if name.is_null() {
                None
            } else {
                Some(name.try_to_string(env)?)
            };
            Ok(Some(Picked {
                bytes: env.convert_byte_array(data)?,
                name,
            }))
        })
        .resolve::<jni::errors::LogErrorAndDefault>()
    } else {
        None
    };
    report(request as u64, status, result);
}

/// Starts reading an image from the clipboard and reports it like a picked
/// one. False when the clipboard holds text or no image.
#[cfg(target_os = "android")]
fn read_copied_image(request: u64, budget: usize) -> bool {
    use jni::objects::JValue;
    gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class =
            gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXImagePickerActivity")?;
        env.call_static_method(
            &class,
            jni::jni_str!("paste"),
            jni::jni_sig!("(Landroid/app/Activity;JI)Z"),
            &[
                JValue::Object(&activity),
                JValue::Long(request as i64),
                JValue::Int(budget as i32),
            ],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or(false)
}

fn report(request: u64, status: i32, bytes: Option<Picked>) {
    let failed = "Could not read this attachment. Try choosing it again.";
    let result = match status {
        0 => bytes.map(Some).ok_or(failed),
        1 => Ok(None),
        2 => Err("Choose up to 10 attachments totaling 24 MiB or less."),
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
    encoding: Option<(u64, gpui::Task<()>)>,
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
    pub(super) fn is_encoding(&self) -> bool {
        self.encoding.is_some()
    }

    pub(super) fn invalidate(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            // Keep one native picker/read in flight until the platform reports it.
            pending.binding = None;
        }
        self.encoding = None;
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
        if !self.can_compose_turn() {
            return None;
        }
        let store = self.store()?;
        let owner = self.owner();
        (store.state() == &Connection::Ready
            && (store.replica_can_attach_image(owner) || store.replica_can_attach_file(owner)))
        .then(|| image_attachments::remaining(store.draft_images(owner)))
    }

    pub(super) fn can_attach_from_composer(&self) -> bool {
        self.attachment_binding().is_some()
            && self.image_picker.pending.is_none()
            && self.image_picker.encoding.is_none()
            && self.attachment_budget().is_some_and(|budget| budget > 0)
    }

    pub(super) fn pick_image(
        &mut self,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = self.attachment_binding() else {
            return;
        };
        let Some(budget) = self.attachment_budget().filter(|budget| *budget > 0) else {
            return;
        };
        if self.image_picker.pending.is_some() || self.image_picker.encoding.is_some() {
            return;
        }
        let store = self.store().expect("attachment budget requires a store");
        let all_files = store.replica_can_attach_file(self.owner());
        let request = SERIAL.fetch_add(1, Ordering::Relaxed);
        self.image_picker.pending = Some(Pending {
            request,
            binding: Some(binding),
        });
        self.clear_error();
        window.blur(cx);
        open_picker(request, budget, source, all_files);
        cx.notify();
    }

    /// Attaches a copied image. False leaves Paste to the message box.
    #[cfg(target_os = "android")]
    pub(super) fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.can_attach_from_composer() {
            return false;
        }
        let (Some(binding), Some(budget)) = (self.attachment_binding(), self.attachment_budget())
        else {
            return false;
        };
        let request = SERIAL.fetch_add(1, Ordering::Relaxed);
        if !read_copied_image(request, budget) {
            return false;
        }
        self.image_picker.pending = Some(Pending {
            request,
            binding: Some(binding),
        });
        self.clear_error();
        cx.notify();
        true
    }

    /// Attaches the image UIKit read for Paste in the native message box.
    /// Empty bytes mean UIKit offered an image and then could not read it.
    #[cfg(target_os = "ios")]
    pub(super) fn paste_image(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if !self.can_attach_from_composer() {
            return;
        }
        let Some(binding) = self.attachment_binding() else {
            return;
        };
        self.clear_error();
        if bytes.is_empty() {
            self.failure(
                std::io::Error::other("Could not read the copied image. Try copying it again."),
                cx,
            );
            return;
        }
        let request = SERIAL.fetch_add(1, Ordering::Relaxed);
        self.attach_picked(request, binding, Picked { bytes, name: None }, cx);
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
        let Some(expected_binding) = pending
            .binding
            .filter(|binding| self.attachment_binding().as_ref() == Some(binding))
        else {
            return;
        };
        let pick = match event.result {
            Ok(Some(pick)) => pick,
            Ok(None) => return,
            Err(message) => {
                self.failure(std::io::Error::other(message), cx);
                return;
            }
        };
        self.attach_picked(event.request, expected_binding, pick, cx);
    }

    fn attach_picked(
        &mut self,
        request: u64,
        expected_binding: Binding,
        pick: Picked,
        cx: &mut Context<Self>,
    ) {
        let Some(budget) = self.attachment_budget() else {
            return;
        };
        let store = self.store().expect("attachment budget requires a store");
        let inline_images = store.replica_can_attach_image(self.owner());
        let all_files = store.replica_can_attach_file(self.owner());
        let pick_len = pick.bytes.len();
        let encode = cx.background_spawn(async move {
            let name = pick
                .name
                .or_else(|| image_attachments::pasted_name(&pick.bytes));
            image_attachments::encode(
                &pick.bytes,
                budget,
                name.as_deref().filter(|_| all_files),
                inline_images,
            )
        });
        let task = cx.spawn(async move |this, cx| {
            let encoded = encode.await;
            let _ = this.update(cx, |app, cx| {
                if !app
                    .image_picker
                    .encoding
                    .as_ref()
                    .is_some_and(|(id, _)| *id == request)
                {
                    return;
                }
                app.image_picker.encoding = None;
                if app.attachment_binding().as_ref() != Some(&expected_binding) {
                    cx.notify();
                    return;
                }
                match encoded {
                    Ok(image) => {
                        let owner = app.owner().map(str::to_owned);
                        let accepted = app.attachment_budget().is_some_and(|remaining| {
                            remaining >= pick_len
                                && app.store().is_some_and(|store| match &image {
                                    ImageInput::Clipboard(..) => {
                                        store.replica_can_attach_image(owner.as_deref())
                                    }
                                    ImageInput::Document { .. } => {
                                        store.replica_can_attach_file(owner.as_deref())
                                    }
                                    ImageInput::File(_) => false,
                                })
                        });
                        if accepted && let Some(store) = app.store_mut() {
                            store.attach_image(owner.as_deref(), image);
                        }
                    }
                    Err(message) => app.failure(std::io::Error::other(message), cx),
                }
                cx.notify();
            });
        });
        self.image_picker.encoding = Some((request, task));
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
        let encoding = self.image_picker.encoding.is_some();
        let warning = store.image_model_warning(owner);
        // The native iOS composer and Android composer row host the photo
        // attach control right next to the message box; keep this area focused
        // on attached image chips, picker feedback, and model warnings.
        if images.is_empty() && !picker_open && !encoding && warning.is_none() {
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
                                    ImageInput::Document { .. } => "FILE".to_owned(),
                                };
                                div()
                                    .max_w_full()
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
                                            .min_w_0()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.fg))
                                            .truncate()
                                            .child(match image {
                                                ImageInput::Document { name, .. } => name.clone(),
                                                _ => format!("#{}", index + 1),
                                            }),
                                    )
                                    .child(
                                        button(("remove-attached-image", index), "×")
                                            .ghost()
                                            .accessibility_label(format!(
                                                "Remove attachment {}",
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
                        "ATTACHMENT",
                        "Choosing attachment…",
                        cx,
                    ))
                })
                .when(!picker_open && encoding && budget.is_some(), |view| {
                    view.child(arcade::banner(
                        p,
                        Tone::Accent,
                        "ATTACHMENT",
                        "Preparing attachment…",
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
        (ImageInput::Document { data: a, .. }, ImageInput::Document { data: b, .. }) => {
            Arc::ptr_eq(a, b)
        }
        _ => false,
    }
}
