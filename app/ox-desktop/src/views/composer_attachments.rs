//! What the draft carries besides its text: image chips, `@file` chips, their preview, and
//! files dropped on the conversation.
use super::{
    mention_menu::{image_size_label, mentions_in_text, remove_mention_from_text},
    workbench::Workbench,
};
use crate::{
    appearance::{LABEL_FONT, Palette, Step},
    kit::{col, row},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    Disableable as _,
    button::{Button, ButtonVariants as _},
};
use ox_desk_core::{actions::Action as DeskAction, mentions::ImageInput};
use std::{path::PathBuf, sync::Arc};

const THUMBNAIL: f32 = 40.;

/// Decoded pictures of the pasted images in the visible draft, so that a chip shows the
/// picture and scrolling does not decode it again.
#[derive(Default)]
pub(super) struct PastedImages(Vec<(Arc<str>, Arc<Image>)>);

impl PastedImages {
    /// Keep one picture per pasted image in `draft` and free the others.
    fn sync(&mut self, draft: &[ImageInput], cx: &mut App) {
        let pasted: Vec<_> = draft
            .iter()
            .filter_map(|input| match input {
                ImageInput::Clipboard(mime, data) => Some((mime, data)),
                _ => None,
            })
            .collect();
        self.0.retain(|(kept, image)| {
            let used = pasted.iter().any(|(_, data)| Arc::ptr_eq(data, kept));
            if !used {
                image.clone().remove_asset(cx);
            }
            used
        });
        for (mime, data) in pasted {
            if self.get(data).is_none()
                && let Some(image) = decode(mime, data)
            {
                self.0.push((data.clone(), Arc::new(image)));
            }
        }
    }

    fn get(&self, data: &Arc<str>) -> Option<&Arc<Image>> {
        self.0
            .iter()
            .find_map(|(kept, image)| Arc::ptr_eq(kept, data).then_some(image))
    }

    fn source(&self, input: &ImageInput) -> Option<ImageSource> {
        match input {
            ImageInput::File(path) => Some(path.clone().into()),
            ImageInput::Clipboard(_, data) => self.get(data).cloned().map(Into::into),
            ImageInput::Document { .. } => None,
        }
    }
}

/// The attachment shown larger above the composer.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct OpenAttachment {
    input: ImageInput,
    /// The conversation it was sent in, or none for one in the draft.
    sent_in: Option<String>,
}

impl OpenAttachment {
    /// Whether what it belongs to is still on screen.
    fn is_current(&self, selected: Option<&str>, draft: &[ImageInput]) -> bool {
        match &self.sent_in {
            Some(thread) => selected == Some(thread),
            None => draft.contains(&self.input),
        }
    }
}

fn decode(mime: &str, data: &str) -> Option<Image> {
    let encoded = data.split_once(',').map_or(data, |(_, encoded)| encoded);
    let bytes = STANDARD.decode(encoded).ok()?;
    Some(Image::from_bytes(ImageFormat::from_mime_type(mime)?, bytes))
}

fn image_name(input: &ImageInput) -> String {
    match input {
        ImageInput::File(_) | ImageInput::Document { .. } => input.label(),
        ImageInput::Clipboard(mime, _) => format!(
            "{} image",
            mime.trim_start_matches("image/").to_ascii_uppercase()
        ),
    }
}

/// The path an `@file` tag names, without its quotes.
fn tagged_path(tag: &str) -> PathBuf {
    let path = tag.strip_prefix('@').unwrap_or(tag);
    serde_json::from_str::<String>(path)
        .unwrap_or_else(|_| path.to_owned())
        .into()
}

/// The picture, name and size of an attachment. A picture that cannot be read leaves its name.
pub(super) fn attachment_face(
    p: Palette,
    picture: Option<ImageSource>,
    name: impl Into<SharedString>,
    size: String,
) -> Div {
    row()
        .min_w_0()
        .gap(px(crate::kit::SPACE_S))
        .children(picture.map(|picture| {
            gpui::img(picture)
                .flex_shrink_0()
                .size(px(THUMBNAIL))
                .rounded(px(2.))
                .object_fit(ObjectFit::Cover)
                .with_fallback(move || {
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(p.muted))
                        .child(gpui_component::Icon::new(gpui_component::IconName::File))
                        .into_any_element()
                })
        }))
        .child(
            col()
                .min_w_0()
                .items_start()
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.fg))
                        .child(name.into()),
                )
                .when(!size.is_empty(), |text| {
                    text.child(
                        div()
                            .font_family(LABEL_FONT)
                            .text_size(p.text(Step::Label))
                            .text_color(rgb(p.muted))
                            .child(size),
                    )
                }),
        )
}

/// A chip whose body opens the attachment and whose × takes it out of the draft.
fn chip(p: Palette, open: Button, remove: Button) -> Div {
    row()
        .max_w_full()
        .min_w_0()
        .rounded(px(crate::kit::CONTROL_RADIUS))
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.raised))
        .child(open.flex_1().min_w_0())
        .child(remove.size(px(crate::kit::CHIP_HEIGHT)).flex_shrink_0())
}

impl Workbench {
    /// Bring the pasted pictures and the open preview in line with the draft on screen.
    pub(super) fn sync_attachments(&mut self, cx: &mut App) {
        let selected = self.store.as_ref().and_then(|store| store.selected());
        let draft = self
            .store
            .as_ref()
            .map_or(&[][..], |store| store.draft_images(selected));
        self.pasted_images.sync(draft, cx);
        if self
            .attachment_preview
            .as_ref()
            .is_some_and(|shown| !shown.is_current(selected, draft))
        {
            self.attachment_preview = None;
        }
    }

    /// Show `attachment` larger, or close it when it is already shown.
    fn toggle_attachment_preview(&mut self, attachment: OpenAttachment, cx: &mut Context<Self>) {
        self.attachment_preview =
            (self.attachment_preview.as_ref() != Some(&attachment)).then_some(attachment);
        cx.notify();
    }

    /// Show a picture on this computer that a message in the selected conversation carried.
    pub(super) fn preview_sent_picture(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let selected = self.store.as_ref().and_then(|store| store.selected());
        let Some(thread) = selected.map(str::to_owned) else {
            return;
        };
        let attachment = OpenAttachment {
            input: ImageInput::File(path),
            sent_in: Some(thread),
        };
        self.toggle_attachment_preview(attachment, cx);
    }

    pub(super) fn close_attachment_preview(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.attachment_preview.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    pub(super) fn attachment_preview(
        &self,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let input = &self.attachment_preview.as_ref()?.input;
        let source = self.pasted_images.source(input)?;
        let p = Palette::get(cx);
        Some(
            col()
                .id("attachment-preview")
                .gap(px(crate::kit::SPACE_XS))
                .child(
                    row()
                        .justify_between()
                        .child(crate::kit::small(p, image_name(input)).min_w_0().truncate())
                        .child(crate::kit::icon_button(
                            p,
                            "close-attachment-preview",
                            "×",
                            "Close preview",
                            cx.listener(|s, _, _, cx| {
                                s.close_attachment_preview(cx);
                            }),
                        )),
                )
                .child(
                    gpui::img(source)
                        .w_full()
                        .h(height)
                        .object_fit(ObjectFit::ScaleDown)
                        .with_fallback(move || {
                            crate::kit::small(p, "This picture could not be opened.")
                                .into_any_element()
                        }),
                ),
        )
    }

    pub(super) fn attachment_chips(&self, cx: &mut Context<Self>) -> Option<Div> {
        let store = self.store.as_ref()?;
        let owner = store.selected().map(str::to_owned);
        let images = store.draft_images(owner.as_deref());
        let mentions = mentions_in_text(store.draft(owner.as_deref()));
        if images.is_empty() && mentions.is_empty() {
            return None;
        }
        let p = Palette::get(cx);
        let mut chips = row().gap(px(crate::kit::SPACE_XS)).flex_wrap();
        for (index, input) in images.iter().enumerate() {
            let name = image_name(input);
            let size = image_size_label(input, &self.file_size_cache);
            let source = self.pasted_images.source(input);
            let shown = OpenAttachment {
                input: input.clone(),
                sent_in: None,
            };
            let target = owner.clone();
            let removed = input.clone();
            let id = ElementId::from(("attached-image", index));
            let label = SharedString::from(format!("Preview {name}"));
            let open = Button::new(id.clone())
                .ghost()
                .h_auto()
                .p(px(crate::kit::SPACE_XS))
                .accessibility_label(label.clone())
                .disabled(source.is_none())
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.toggle_attachment_preview(shown.clone(), cx);
                }))
                .child(attachment_face(p, source, name.clone(), size));
            let remove = crate::kit::icon_button(
                p,
                ("remove-image", index),
                "×",
                format!("Remove {name}"),
                cx.listener(move |s, _, _, cx| {
                    let Some(store) = &mut s.store else { return };
                    // The row may have shifted since this chip was drawn.
                    if store.draft_images(target.as_deref()).get(index) == Some(&removed) {
                        store.remove_image(target.as_deref(), index);
                        cx.notify();
                    }
                }),
            );
            chips = chips.child(chip(
                p,
                crate::platform::layout_probe::mark(open, &id, &label, true),
                remove,
            ));
        }
        for (index, tag) in mentions.into_iter().enumerate() {
            let path = tagged_path(&tag);
            let target = owner.clone();
            let removed = tag.clone();
            let open = crate::kit::toolbar_button(
                p,
                ("attached-mention", index),
                tag.clone(),
                true,
                cx.listener(move |s, _, window, cx| s.preview_path(&path, None, window, cx)),
            )
            .h(px(crate::kit::CHIP_HEIGHT))
            .text_color(rgb(p.fg));
            let remove = crate::kit::icon_button(
                p,
                ("remove-mention", index),
                "×",
                format!("Remove {tag}"),
                cx.listener(move |s, _, window, cx| {
                    let Some(store) = &mut s.store else { return };
                    let next = remove_mention_from_text(store.draft(target.as_deref()), &removed);
                    let _ = store.dispatch(DeskAction::DraftEdit(target.clone(), next.clone()));
                    if let Some(editor) = s.editors.get(&target) {
                        editor.update(cx, |edit, cx| edit.set_value(next, window, cx));
                    }
                    cx.notify();
                }),
            );
            chips = chips.child(chip(p, open, remove));
        }
        Some(chips)
    }
}

impl crate::kit::file_drop::FileDrop for Workbench {
    fn held_files(&mut self) -> &mut Option<Vec<PathBuf>> {
        &mut self.file_hover
    }

    fn takes_files_at(&self, position: Point<Pixels>) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        let owner = store.selected();
        self.can_pick_files(store, owner)
            && store.can_compose(owner)
            && !self.image_work.contains_key(&owner.map(str::to_owned))
            && self
                .inline_terminal_bounds
                .get()
                .is_none_or(|terminal| !terminal.contains(&position))
    }

    fn drop_files(&mut self, paths: Vec<PathBuf>, _: &mut Window, cx: &mut Context<Self>) {
        let owner = self
            .store
            .as_ref()
            .and_then(|store| store.selected())
            .map(str::to_owned);
        self.attach_files(owner.as_deref(), &paths, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageFormat, ImageInput, OpenAttachment, PathBuf, decode, tagged_path};
    use base64::{Engine, engine::general_purpose::STANDARD};

    #[test]
    fn a_file_chip_opens_the_path_its_tag_names() {
        assert_eq!(tagged_path("@src/lib.rs"), PathBuf::from("src/lib.rs"));
        assert_eq!(
            tagged_path(&ox_desk_core::mentions::tag("my docs/a \"b\".md")),
            PathBuf::from("my docs/a \"b\".md")
        );
    }

    #[test]
    fn a_picture_closes_with_the_draft_or_conversation_it_belongs_to() {
        let input = ImageInput::File("/work/a.webp".into());
        let draft = std::slice::from_ref(&input);
        let open = |sent_in: Option<&str>| OpenAttachment {
            input: input.clone(),
            sent_in: sent_in.map(str::to_owned),
        };
        assert!(open(None).is_current(Some("one"), draft));
        assert!(!open(None).is_current(Some("one"), &[]));
        // Sending clears the draft, and a sent picture does not depend on it.
        assert!(open(Some("one")).is_current(Some("one"), &[]));
        assert!(!open(Some("one")).is_current(Some("two"), draft));
        assert!(!open(Some("one")).is_current(None, draft));
    }

    #[test]
    fn a_pasted_image_keeps_its_bytes_and_format() {
        let data = format!("data:image/png;base64,{}", STANDARD.encode(b"pixels"));
        let image = decode("image/png", &data).unwrap();
        assert_eq!(
            (image.format, image.bytes()),
            (ImageFormat::Png, &b"pixels"[..])
        );
        assert!(decode("image/png", "data:image/png;base64,%").is_none());
        assert!(decode("text/plain", &data).is_none());
    }
}
