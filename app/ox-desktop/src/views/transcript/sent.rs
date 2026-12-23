//! What a message carried besides its words: pictures and files.
use super::Workbench;
use crate::{
    appearance::Palette,
    kit::{SPACE_S, row},
    views::{composer_attachments::attachment_face, mention_menu::file_image},
};
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use ox_desk_core::transcript::item::Content;
use std::path::{Path, PathBuf};

/// Stands in for a picture whose contents the runtime does not report.
pub(super) const IMAGE: &str = "Attached image";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Attachment<'a> {
    File(&'a str),
    Image,
}

/// The words of a message, and what was attached to them.
pub(super) fn split(content: &[Content]) -> (String, Vec<Attachment<'_>>) {
    let mut words = Vec::new();
    let mut attached = Vec::new();
    for part in content {
        match (&part.text, &part.path) {
            (Some(text), _) => words.push(text.as_str()),
            (None, Some(path)) => attached.push(Attachment::File(path)),
            (None, None) => attached.push(Attachment::Image),
        }
    }
    (words.join("\n"), attached)
}

/// The picture at `path`, when this machine has it. `folder` is the conversation's, or `None`
/// when it runs on another host.
fn picture(path: &str, folder: Option<&Path>) -> Option<PathBuf> {
    let path = folder?.join(path);
    file_image(&path).then_some(path)
}

pub(super) fn attachments(
    p: Palette,
    index: usize,
    attached: &[Attachment<'_>],
    folder: Option<&Path>,
    cx: &Context<Workbench>,
) -> Option<Div> {
    if attached.is_empty() {
        return None;
    }
    let chips = attached.iter().enumerate().map(|(place, attachment)| {
        let chip = div()
            .max_w_full()
            .min_w_0()
            .rounded(px(crate::kit::CONTROL_RADIUS))
            .border_1()
            .border_color(rgb(p.line))
            .bg(rgb(p.raised));
        match attachment {
            Attachment::Image => {
                chip.px_2()
                    .py_1()
                    .child(attachment_face(p, None, IMAGE, String::new()))
            }
            Attachment::File(path) => {
                let name = Path::new(path)
                    .file_name()
                    .map_or((*path).into(), |name| name.to_string_lossy())
                    .into_owned();
                let picture = picture(path, folder);
                let source = picture.clone().map(ImageSource::from);
                let target = PathBuf::from(path);
                chip.child(
                    Button::new(SharedString::from(format!("sent-file-{index}-{place}")))
                        .ghost()
                        .h_auto()
                        .max_w_full()
                        .p(px(crate::kit::SPACE_XS))
                        .accessibility_label(format!("Preview {name}"))
                        .tooltip((*path).to_owned())
                        // The file preview shows no picture format but PNG, and says when a
                        // file is gone.
                        .on_click(cx.listener(move |s, _, window, cx| match &picture {
                            Some(picture) if picture.is_file() => {
                                s.preview_sent_picture(picture.clone(), cx)
                            }
                            _ => s.preview_path(&target, None, window, cx),
                        }))
                        .child(attachment_face(p, source, name, String::new())),
                )
            }
        }
    });
    Some(row().gap(px(SPACE_S)).flex_wrap().children(chips))
}

#[cfg(test)]
mod tests {
    use super::{Attachment, picture, split};
    use ox_desk_core::transcript::item::Content;
    use std::path::Path;

    #[test]
    fn an_image_only_message_still_shows_what_was_sent() {
        let part = |text: Option<&str>, path: Option<&str>| Content {
            text: text.map(str::to_owned),
            path: path.map(str::to_owned),
        };
        assert_eq!(
            split(&[part(None, None)]),
            (String::new(), vec![Attachment::Image])
        );
        let mixed = [
            part(Some("Compare these"), None),
            part(None, Some("/tmp/before.png")),
            part(None, None),
        ];
        assert_eq!(
            split(&mixed),
            (
                "Compare these".to_owned(),
                vec![Attachment::File("/tmp/before.png"), Attachment::Image]
            )
        );
    }

    #[test]
    fn only_local_pictures_are_read_for_a_thumbnail() {
        let folder = Path::new("/work");
        assert_eq!(
            picture("shots/a.png", Some(folder)).as_deref(),
            Some(Path::new("/work/shots/a.png"))
        );
        assert_eq!(picture("/remote/a.png", None), None);
        assert_eq!(picture("notes.md", Some(folder)), None);
    }
}
