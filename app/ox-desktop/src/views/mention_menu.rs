use super::workbench::Workbench;
use crate::{
    appearance::Palette,
    kit::{col, small},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::*;
use gpui_component::input::{Textarea, TextareaState};
use ox_desk_core::{
    actions::Action as DeskAction,
    mentions::{ImageInput, token},
    runtime::Runtime,
    store::Store,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

pub(super) fn file_image(path: &Path) -> bool {
    path.is_absolute()
        && path.extension().and_then(|v| v.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif"
            )
        })
}

fn file_heic(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "heic" | "heif"))
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub(super) fn image_size_label(
    img: &ImageInput,
    file_sizes: &std::collections::HashMap<PathBuf, Option<u64>>,
) -> String {
    match img {
        ImageInput::File(path) => file_sizes
            .get(path)
            .copied()
            .flatten()
            .map(format_bytes)
            .unwrap_or_default(),
        ImageInput::Document { data, .. } => format_bytes(data.len() as u64 * 3 / 4),
        ImageInput::Clipboard(_, data) => {
            let b64_len = data.split_once(',').map_or(data.len(), |(_, b)| b.len());
            format_bytes((b64_len as u64 * 3) / 4)
        }
    }
}

pub fn format_file_mention_tag(project: &Path, path: &Path) -> String {
    let display = path.strip_prefix(project).unwrap_or(path).to_string_lossy();
    ox_desk_core::mentions::tag(&display)
}

fn mention_spans_in_text(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find('@') {
        let start = offset + rel;
        let before_ok = start == 0
            || text[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        let after_at = start + 1;
        if !before_ok || after_at >= text.len() {
            offset = after_at;
            continue;
        }
        let rest = &text[after_at..];
        let mention = if rest.starts_with('"') {
            let mut end = 1;
            let bytes = rest.as_bytes();
            while end < bytes.len() {
                if bytes[end] == b'\\' {
                    end += 2;
                    continue;
                }
                if bytes[end] == b'"' {
                    end += 1;
                    break;
                }
                end += 1;
            }
            &rest[..end.min(rest.len())]
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            &rest[..end]
        };
        if !mention.is_empty() {
            let end = after_at + mention.len();
            out.push((start..end, format!("@{mention}")));
            offset = end;
        } else {
            offset = after_at;
        }
    }
    out
}

pub fn mentions_in_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (_, tag) in mention_spans_in_text(text) {
        if !out.contains(&tag) {
            out.push(tag);
        }
    }
    out
}

/// Removes every complete parsed mention token matching `target_tag` (plus one trailing space if present),
/// without touching longer mentions that share a prefix or email addresses.
pub fn remove_mention_from_text(text: &str, target_tag: &str) -> String {
    let spans: Vec<std::ops::Range<usize>> = mention_spans_in_text(text)
        .into_iter()
        .filter(|(_, tag)| tag == target_tag)
        .map(|(range, _)| range)
        .collect();
    if spans.is_empty() {
        return text.to_owned();
    }
    let mut result = text.to_owned();
    for range in spans.into_iter().rev() {
        let mut end = range.end;
        if result[end..].starts_with(' ') {
            end += 1;
        }
        result.replace_range(range.start..end, "");
    }
    result
}

fn mime(format: ImageFormat) -> Option<&'static str> {
    Some(match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Webp => "image/webp",
        _ => return None,
    })
}
impl Workbench {
    pub(super) fn search_mention(
        &mut self,
        owner: Option<String>,
        editor: Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        let read = editor.read(cx);
        let value = read.value();
        let Some(store) = &mut self.store else {
            return;
        };
        if store.selected() != owner.as_deref() || !store.can_mention() {
            return;
        }
        let range = token(&value, read.cursor());
        self.mention_task = None;
        let Some(range) = range else {
            let _ = store.find_mention(owner.as_deref(), None);
            return;
        };
        let query = value[range.start + 1..range.end].to_owned();
        self.mention_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(110))
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Some(store) = &mut s.store
                    && store.selected() == owner.as_deref()
                    && store.can_mention()
                {
                    if let Err(err) = store.find_mention(owner.as_deref(), Some(&query)) {
                        s.launch_error = Some(err.to_string());
                    }
                    let _ = s.wake.try_send(());
                    cx.notify();
                }
            });
        }));
    }
    /// Convert local Codex image selections before carrying the draft to ACP.
    pub(super) fn prepare_route_images(
        &mut self,
        route: &ox_desk_core::runtime::Route,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        if route.runtime != Runtime::Antigravity
            || self.route == *route
            || store.selected().is_some()
        {
            return false;
        }
        let draft = store.draft_images(None);
        let paths: Vec<_> = draft
            .iter()
            .filter_map(|i| match i {
                ImageInput::File(path) => Some(path.clone()),
                _ => None,
            })
            .collect();
        if paths.is_empty() {
            return false;
        }
        if self.link.remote().is_some() {
            self.launch_error =
                Some("Choose these images on this desktop before switching models.".into());
            cx.notify();
            return true;
        }
        let original = draft.to_vec();
        let destination = route.clone();
        *self.image_work.entry(None).or_default() += 1;
        let task = cx.background_spawn(async move {
            let mut converted =
                crate::platform::attachments::read_files(&paths, true, false)?.into_iter();
            let updated: Vec<_> = original
                .iter()
                .map(|input| {
                    if matches!(input, ImageInput::File(_)) {
                        converted.next().expect("one image per selected path")
                    } else {
                        input.clone()
                    }
                })
                .collect();
            crate::platform::attachments::check_draft(&[], &updated)?;
            Ok::<_, String>((original, updated))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.finish_image_work(&None);
                if let Some(store) = &mut s.store
                    && s.front
                    && store.selected().is_none()
                {
                    match result {
                        Ok((original, converted)) if store.draft_images(None) == original => {
                            while !store.draft_images(None).is_empty() {
                                store.remove_image(None, 0);
                            }
                            for image in converted {
                                store.attach_image(None, image);
                            }
                            cx.emit(super::route_chip::NewModelRoute(destination));
                        }
                        Err(error) => s.launch_error = Some(error),
                        _ => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn finish_image_work(&mut self, owner: &Option<String>) {
        if let Some(count) = self.image_work.get_mut(owner) {
            *count -= 1;
            if *count == 0 {
                self.image_work.remove(owner);
            }
        }
    }
    pub(super) fn can_pick_files(&self, store: &Store, owner: Option<&str>) -> bool {
        store.replica_can_attach_image(owner)
            || store.replica_can_attach_file(owner)
            || self.link.remote().is_none()
    }
    pub(super) fn prompt_attach_files(
        &mut self,
        owner: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach images or files".into()),
        });
        cx.spawn_in(window, async move |s, cx| {
            let result = choice.await;
            let _ = s.update_in(cx, |s, _, cx| match result {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    s.attach_files(owner.as_deref(), &paths, cx);
                }
                Ok(Err(err)) => {
                    s.launch_error = Some(err.to_string());
                    cx.notify();
                }
                _ => (),
            });
        })
        .detach();
    }

    pub(super) fn attach_files(
        &mut self,
        owner: Option<&str>,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let Some(store) = &mut self.store else {
            return;
        };
        let inline_images = store.replica_can_attach_image(owner);
        let documents = store.replica_can_attach_file(owner);
        if store.selected() != owner
            || !(store.can_compose(owner) || owner.is_some_and(|t| store.can_queue(t)))
        {
            return;
        }
        if self.link.remote().is_some() {
            if !inline_images && !documents {
                return;
            }
            let paths = paths.to_vec();
            let task = cx.background_spawn(async move {
                crate::platform::attachments::read_files(&paths, inline_images, documents)
            });
            self.prepare_images(owner.map(str::to_owned), task, cx);
            return;
        }
        let owner_key = owner.map(str::to_owned);
        let mut heic_paths = Vec::new();
        let mut mention_tags = Vec::new();
        let mut inline_paths = Vec::new();
        for path in paths {
            if inline_images
                && self.route.runtime == Runtime::Antigravity
                && (file_image(path) || file_heic(path))
            {
                inline_paths.push(path.clone());
            } else if inline_images && file_image(path) {
                let meta_len = std::fs::metadata(path).ok().map(|meta| meta.len());
                if let Some(len) = meta_len
                    && len > MAX_IMAGE_BYTES
                {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.launch_error = Some(format!(
                        "{name} is {} (limit is {}).",
                        format_bytes(len),
                        format_bytes(MAX_IMAGE_BYTES)
                    ));
                    continue;
                }
                self.file_size_cache.insert(path.clone(), meta_len);
                store.attach_image(owner, ImageInput::File(path.clone()));
            } else if inline_images && file_heic(path) {
                if let Ok(meta) = std::fs::metadata(path)
                    && meta.len() > MAX_IMAGE_BYTES * 2
                {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.launch_error = Some(format!(
                        "{name} is {} (limit is {}).",
                        format_bytes(meta.len()),
                        format_bytes(MAX_IMAGE_BYTES * 2)
                    ));
                    continue;
                }
                heic_paths.push(path.clone());
            } else if path.is_absolute() {
                mention_tags.push(format_file_mention_tag(&project, path));
            } else {
                self.launch_error = Some("Choose a PNG, JPEG, GIF or WebP image.".into());
            }
        }
        if !mention_tags.is_empty() {
            let mut draft = store.draft(owner).to_owned();
            let mut existing = mentions_in_text(&draft);
            for tag in mention_tags {
                if !existing.contains(&tag) {
                    if !draft.is_empty() && !draft.ends_with(char::is_whitespace) {
                        draft.push(' ');
                    }
                    draft.push_str(&tag);
                    draft.push(' ');
                    existing.push(tag);
                }
            }
            let _ = store.dispatch(DeskAction::DraftEdit(owner_key.clone(), draft));
        }
        if !inline_paths.is_empty() {
            let task = cx.background_spawn(async move {
                crate::platform::attachments::read_files(&inline_paths, true, false)
            });
            self.prepare_images(owner_key.clone(), task, cx);
        }
        if !heic_paths.is_empty() {
            *self.image_work.entry(owner_key.clone()).or_default() += 1;
            let convert = cx.background_spawn(async move {
                let mut converted = Vec::new();
                let mut errors = Vec::new();
                for path in heic_paths {
                    match crate::platform::convert_heic_to_png(&path) {
                        Ok(bytes) => {
                            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                                let name = path.file_name().unwrap_or_default().to_string_lossy();
                                errors.push(format!(
                                    "Converted {name} is {} (limit is {}).",
                                    format_bytes(bytes.len() as u64),
                                    format_bytes(MAX_IMAGE_BYTES)
                                ));
                            } else {
                                converted.push(ImageInput::Clipboard(
                                    "image/png".into(),
                                    Arc::from(format!(
                                        "data:image/png;base64,{}",
                                        STANDARD.encode(bytes)
                                    )),
                                ));
                            }
                        }
                        Err(err) => errors.push(err),
                    }
                }
                (converted, errors)
            });
            cx.spawn(async move |this, cx| {
                let (inputs, errors) = convert.await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(store) = &mut s.store {
                        for image in inputs {
                            store.attach_image(owner_key.as_deref(), image);
                        }
                    }
                    if let Some(err) = errors.into_iter().next() {
                        s.launch_error = Some(err);
                    }
                    s.finish_image_work(&owner_key);
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }
    fn paste_images(
        &mut self,
        owner: Option<String>,
        clip: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        if store.selected() != owner.as_deref()
            || !(store.can_compose(owner.as_deref())
                || owner
                    .as_deref()
                    .is_some_and(|thread| store.can_queue(thread)))
        {
            return false;
        }
        let inline_images = store.replica_can_attach_image(owner.as_deref());
        let can_pick = self.can_pick_files(store, owner.as_deref());
        if store.replica_can_attach_file(owner.as_deref())
            && let Some(text) = clip.text()
            && let Some(store) = self.store.as_mut()
        {
            match store.attach_pasted_document(owner.as_deref(), &text) {
                Ok(false) => {}
                Ok(true) => {
                    self.schedule_draft_save(cx);
                    cx.notify();
                    return true;
                }
                Err(error) => {
                    self.launch_error = Some(error.to_string());
                    cx.notify();
                    return true;
                }
            }
        }
        let mut images = vec![];
        let mut handled = false;
        for entry in clip.entries() {
            match entry {
                ClipboardEntry::Image(image) if inline_images => {
                    handled = true;
                    if let Some(mime) = mime(image.format) {
                        if image.bytes.len() as u64 > MAX_IMAGE_BYTES {
                            self.launch_error = Some(format!(
                                "Pasted image is {} (limit is {}).",
                                format_bytes(image.bytes.len() as u64),
                                format_bytes(MAX_IMAGE_BYTES)
                            ));
                            continue;
                        }
                        images.push((mime, image.bytes.clone()));
                    } else {
                        self.launch_error = Some("Paste a PNG, JPEG, GIF or WebP image.".into());
                    }
                }
                ClipboardEntry::ExternalPaths(paths) if can_pick && !paths.paths().is_empty() => {
                    self.attach_files(owner.as_deref(), paths.paths(), cx);
                    handled = true;
                }
                _ => {}
            }
        }
        if !images.is_empty() {
            let bounded =
                self.link.remote().is_some() || self.route.runtime == Runtime::Antigravity;
            let convert = cx.background_spawn(async move {
                if bounded {
                    crate::platform::attachments::check_limits(
                        images.len(),
                        images.iter().map(|(_, b)| b.len()).sum(),
                    )?;
                }
                Ok(images
                    .into_iter()
                    .map(|(mime, bytes)| crate::platform::attachments::encode(mime, &bytes))
                    .collect())
            });
            self.prepare_images(owner, convert, cx);
        }
        if handled {
            cx.notify();
        }
        handled
    }
    pub(super) fn probe_file_sizes(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.file_size_cache.len() > 64 {
            self.file_size_cache.clear();
        }
        let mut to_probe = Vec::new();
        for path in paths {
            if !self.file_size_cache.contains_key(&path) {
                self.file_size_cache.insert(path.clone(), None);
                to_probe.push(path);
            }
        }
        if to_probe.is_empty() {
            return;
        }
        let task = cx.background_spawn(async move {
            to_probe
                .into_iter()
                .map(|path| {
                    let size = std::fs::metadata(&path).ok().map(|m| m.len());
                    (path, size)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            let _ = this.update(cx, |s, cx| {
                let mut changed = false;
                for (path, size) in results {
                    if size.is_some() {
                        s.file_size_cache.insert(path, size);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn prepare_images(
        &mut self,
        owner: Option<String>,
        task: Task<Result<Vec<ImageInput>, String>>,
        cx: &mut Context<Self>,
    ) {
        *self.image_work.entry(owner.clone()).or_default() += 1;
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if let Some(store) = &mut s.store {
                    let result = result.and_then(|added| {
                        if !accepted_attachments(store, owner.as_deref(), &added) {
                            return Err(
                                "The current model or host can no longer accept this attachment."
                                    .into(),
                            );
                        }
                        if s.link.remote().is_some() || s.route.runtime == Runtime::Antigravity {
                            crate::platform::attachments::check_draft(
                                store.draft_images(owner.as_deref()),
                                &added,
                            )?;
                        }
                        Ok(added)
                    });
                    match result {
                        Ok(images) => {
                            for image in images {
                                store.attach_image(owner.as_deref(), image);
                            }
                        }
                        Err(error) => s.launch_error = Some(error),
                    }
                }
                s.finish_image_work(&owner);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
pub(super) fn accepted_attachments(
    store: &Store,
    owner: Option<&str>,
    inputs: &[ImageInput],
) -> bool {
    inputs.iter().all(|input| match input {
        ImageInput::Document { .. } => store.replica_can_attach_file(owner),
        ImageInput::Clipboard(..) => store.replica_can_attach_image(owner),
        ImageInput::File(_) => {
            store.profile().route.runtime != Runtime::Antigravity
                && store.replica_can_attach_image(owner)
        }
    })
}

pub(super) fn needs_model_schema(store: &Store, inputs: &[ImageInput]) -> bool {
    matches!(
        store.profile().route.runtime,
        Runtime::Codex | Runtime::Claude
    ) && inputs
        .iter()
        .any(|input| !matches!(input, ImageInput::Document { .. }))
}
/// The text field with what the draft carries under it.
pub(super) fn composer_input(
    view: &Workbench,
    editor: &Entity<TextareaState>,
    cx: &mut Context<Workbench>,
) -> Option<Div> {
    let store = view.store.as_ref()?;
    let owner = store.selected().map(str::to_owned);
    let p = Palette::get(cx);
    let weak = cx.weak_entity();
    let pasted = owner.clone();
    let mut panel = col()
        .gap_1()
        .child(
            Textarea::new(editor)
                .appearance(false)
                .on_paste(move |clip, _, cx| {
                    weak.update(cx, |s, cx| s.paste_images(pasted.clone(), clip, cx))
                        .unwrap_or(false)
                }),
        );
    let value = editor.read(cx).value();
    if let Some(range) = token(&value, editor.read(cx).cursor()) {
        let query = &value[range.start + 1..range.end];
        let (_, error) = store.mention_matches(owner.as_deref(), query);
        if let Some(error) =
            error.filter(|error| view.dismissed_mention_error.as_deref() != Some(*error))
        {
            let dismissed = error.to_owned();
            panel = panel.child(crate::kit::banner_tone_dismiss(
                p,
                "mention-error",
                "mention-error-dismiss",
                p.error,
                error.to_owned(),
                cx.listener(move |s, _, _, cx| {
                    s.dismissed_mention_error = Some(dismissed.clone());
                    cx.notify();
                }),
            ));
        }
    }
    if view.image_work.contains_key(&owner) {
        panel = panel.child(small(p, "Preparing attachment…"));
    }
    panel = panel.children(view.attachment_chips(cx));
    let images = store.draft_images(owner.as_deref());
    if !images.is_empty() {
        if !accepted_attachments(store, owner.as_deref(), images) {
            panel = panel.child(small(
                p,
                "This model or host cannot accept these attachments.",
            ));
        } else if needs_model_schema(store, images)
            && (!store.has_command_schema() || store.commands_loading())
        {
            panel = panel.child(small(p, "Checking model image support…"));
        }
        if let Some(warning) = store.image_model_warning(owner.as_deref()) {
            panel = panel.child(small(p, warning));
        }
    }
    Some(panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn formats_byte_sizes_and_extracts_mentions_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");

        let project = Path::new("/work/ox");
        assert_eq!(
            format_file_mention_tag(project, Path::new("/work/ox/docs/spec.pdf")),
            "@docs/spec.pdf"
        );
        assert_eq!(
            format_file_mention_tag(project, Path::new("/work/ox/my docs/spec.pdf")),
            r#"@"my docs/spec.pdf""#
        );
        assert_eq!(
            format_file_mention_tag(project, Path::new("/tmp/report.pdf")),
            "@/tmp/report.pdf"
        );
        assert_eq!(
            mentions_in_text(
                r#"Please check @docs/spec.pdf and @"my docs/notes.md" (not user@example.com)"#
            ),
            vec![
                "@docs/spec.pdf".to_owned(),
                r#"@"my docs/notes.md""#.to_owned()
            ]
        );
        assert_eq!(
            remove_mention_from_text("Compare @src/foo @src/foo_test and foo@src/foo", "@src/foo"),
            "Compare @src/foo_test and foo@src/foo"
        );
    }

    #[core::prelude::v1::test]
    fn image_size_label_uses_cached_file_sizes_without_disk_io() {
        let missing = PathBuf::from("/nonexistent/ox-cache-probe-image.png");
        let mut cache = std::collections::HashMap::new();
        // Uncached file returns empty label without touching the filesystem.
        assert_eq!(
            image_size_label(&ImageInput::File(missing.clone()), &cache),
            ""
        );
        // Cached size renders directly from the map even for a path that does not exist on disk.
        cache.insert(missing.clone(), Some(4096));
        assert_eq!(image_size_label(&ImageInput::File(missing), &cache), "4 KB");
    }
}
