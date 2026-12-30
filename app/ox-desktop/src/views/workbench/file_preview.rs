//! Link activation and in-app workspace file preview sheet for Desktop.
//!
//! On the local host, clicking an existing file link opens it directly with the
//! OS default app (`cx.open_with_system`). On a paired remote host (or when a
//! local file is missing, or when preview is explicitly requested), this sheet
//! fetches a bounded read-only preview from the owning host and offers path and
//! content copy actions.
use super::Workbench;
use crate::{
    appearance::{Palette, Step, mix},
    kit::{
        SPACE_S, button, choice_button, col, row,
        selectable::{self, Surface},
        small,
    },
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme, scroll::ScrollableElement, text::TextView};
use ox_desk_core::{
    file_links::{FileLink, LinkTarget, classify, is_markdown_path, preview_window},
    host_protocol::{WorkspaceFile, WorkspacePng},
    settings_protocol::workspace_preview,
};
use std::{
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

const PAGE_LINES: usize = 80;
const LOCAL_PREVIEW_BYTES: usize = 256 * 1024;
const LOCAL_DIR_ENTRIES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    Rendered,
    Source,
}

enum LoadState {
    Loading,
    Loaded(WorkspaceFile),
    Png {
        image: Entity<Arc<RenderImage>>,
        total_bytes: u64,
    },
    OutsideWorkspace {
        message: String,
        saving: bool,
        save_error: Option<String>,
    },
    Error(String),
}

pub(super) struct FilePreview {
    generation: u64,
    link: FileLink,
    resolved_path: PathBuf,
    host_label: String,
    is_local: bool,
    local_exists: bool,
    state: LoadState,
    rendered_text: SharedString,
    line_ranges: Vec<(usize, usize)>,
    view_mode: ViewMode,
    window_start: usize,
    window_len: usize,
    _task: Option<Task<()>>,
}

fn compute_line_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let base = text.as_ptr() as usize;
    for line in text.lines() {
        let start = line.as_ptr() as usize - base;
        ranges.push((start, start + line.len()));
    }
    ranges
}

/// Decode once on the existing reader task. A preview owns its texture so
/// opening a succession of files cannot fill GPUI's process-wide asset cache.
struct PreparedFile {
    file: WorkspaceFile,
    image: Option<Arc<RenderImage>>,
}

impl PreparedFile {
    fn new(mut file: WorkspaceFile, renderer: SvgRenderer) -> Result<Self, String> {
        let image = file
            .png
            .take()
            .map(|png| {
                Image::from_bytes(ImageFormat::Png, png.into_bytes())
                    .to_image_data(renderer)
                    .map_err(|_| "Could not decode this PNG.".to_owned())
            })
            .transpose()?;
        Ok(Self { file, image })
    }
}

impl FilePreview {
    fn apply_loaded(&mut self, prepared: PreparedFile, cx: &mut App) {
        let PreparedFile { file, image } = prepared;
        if file.matched_literal {
            self.link.line = None;
            self.link.path = file.path.clone();
        }
        let line_ranges = file
            .content
            .as_deref()
            .map_or_else(Vec::new, compute_line_ranges);
        let total_lines = line_ranges.len();
        let (start, end) = preview_window(total_lines, self.link.line.as_ref(), PAGE_LINES);
        self.resolved_path = file.path.clone();
        self.view_mode = if !file.is_directory
            && !file.is_binary
            && is_markdown_path(&file.path)
            && self.link.line.is_none()
        {
            ViewMode::Rendered
        } else {
            ViewMode::Source
        };
        self.window_start = start;
        self.window_len = end.saturating_sub(start).max(PAGE_LINES);
        self.line_ranges = line_ranges;
        self.rendered_text = file
            .content
            .as_deref()
            .map(SharedString::new)
            .unwrap_or_default();
        self.state = if let Some(image) = image {
            #[cfg(test)]
            crate::platform::layout_probe::observe_preview_pixels(&image);
            LoadState::Png {
                image: cx.new(|cx| {
                    cx.on_release(|image: &mut Arc<RenderImage>, cx| {
                        cx.drop_image(image.clone(), None)
                    })
                    .detach();
                    image
                }),
                total_bytes: file.total_bytes,
            }
        } else {
            LoadState::Loaded(file)
        };
    }

    fn is_markdown_file(&self) -> bool {
        matches!(
            &self.state,
            LoadState::Loaded(file)
                if !file.is_directory && !file.is_binary && is_markdown_path(&file.path)
        )
    }
}

fn local_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn resolve_local_existing(file: &FileLink, home: Option<&Path>) -> Option<(PathBuf, bool)> {
    let literal = file.literal_path.as_ref().map(|p| {
        if file.tilde
            && let Some(home) = home
            && let Ok(rest) = p.strip_prefix("~")
        {
            ox_desk_core::file_links::normalize_lexical(&home.join(rest))
        } else {
            p.clone()
        }
    });
    file.local_candidates(home)
        .into_iter()
        .find(|candidate| fs::metadata(candidate).is_ok())
        .map(|found| {
            let matched_literal = literal.as_ref().is_some_and(|lit| lit == &found);
            (found, matched_literal)
        })
}

fn read_local_preview(path: &Path, matched_literal: bool) -> Result<WorkspaceFile, String> {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(&canonical).map_err(|_| "File not found on this host.".to_owned())?;
    if meta.is_dir() {
        let entries =
            fs::read_dir(&canonical).map_err(|e| format!("Could not read this folder: {e}"))?;
        let mut names = Vec::new();
        for entry in entries.flatten() {
            let mut name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                name.push('/');
            }
            names.push(name);
        }
        names.sort_unstable();
        let total = names.len() as u64;
        let truncated = names.len() > LOCAL_DIR_ENTRIES;
        names.truncate(LOCAL_DIR_ENTRIES);
        return Ok(WorkspaceFile {
            path: canonical,
            content: Some(names.join("\n")),
            truncated,
            total_bytes: total,
            is_directory: true,
            is_binary: false,
            png: None,
            matched_literal,
        });
    }
    if !meta.is_file() {
        return Err("Only regular files and folders can be previewed.".into());
    }
    let mut file = File::open(&canonical).map_err(|e| format!("Could not open file: {e}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect file: {e}"))?;
    if !opened_meta.is_file() {
        return Err("Only regular files and folders can be previewed.".into());
    }
    let total_bytes = opened_meta.len();
    let mut buf = Vec::with_capacity((total_bytes as usize).min(LOCAL_PREVIEW_BYTES + 1));
    file.by_ref()
        .take((LOCAL_PREVIEW_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Could not read file: {e}"))?;
    if let Some(png) = WorkspacePng::read_after_prefix(&buf, file, total_bytes)
        .map_err(|err| format!("Could not read this PNG: {err}"))?
    {
        return Ok(WorkspaceFile {
            path: canonical,
            content: None,
            truncated: false,
            total_bytes,
            is_directory: false,
            is_binary: true,
            matched_literal,
            png: Some(png),
        });
    }
    let truncated = buf.len() > LOCAL_PREVIEW_BYTES;
    if truncated {
        buf.truncate(LOCAL_PREVIEW_BYTES);
    }
    if buf.contains(&0) {
        return Ok(WorkspaceFile {
            path: canonical,
            content: None,
            truncated: false,
            total_bytes,
            is_directory: false,
            is_binary: true,
            png: None,
            matched_literal,
        });
    }
    let text = match String::from_utf8(buf) {
        Ok(text) => text,
        Err(err) if truncated => {
            let valid_up_to = err.utf8_error().valid_up_to();
            let trailing = err.as_bytes().len().saturating_sub(valid_up_to);
            if trailing < 4 && err.utf8_error().error_len().is_none() {
                let mut bytes = err.into_bytes();
                bytes.truncate(valid_up_to);
                String::from_utf8(bytes).expect("valid UTF-8 prefix")
            } else {
                return Ok(WorkspaceFile {
                    path: canonical,
                    content: None,
                    truncated: false,
                    total_bytes,
                    is_directory: false,
                    is_binary: true,
                    png: None,
                    matched_literal,
                });
            }
        }
        Err(_) => {
            return Ok(WorkspaceFile {
                path: canonical,
                content: None,
                truncated: false,
                total_bytes,
                is_directory: false,
                is_binary: true,
                png: None,
                matched_literal,
            });
        }
    };
    Ok(WorkspaceFile {
        path: canonical,
        content: Some(text),
        truncated,
        total_bytes,
        is_directory: false,
        is_binary: false,
        png: None,
        matched_literal,
    })
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} B")
    }
}

impl Workbench {
    pub(in crate::views) fn close_file_preview(&mut self, cx: &mut Context<Self>) {
        if self.file_preview.take().is_some() {
            cx.notify();
        }
    }

    pub(in crate::views) fn activate_markdown_link(
        &mut self,
        href: &str,
        cwd: &Path,
        preview_local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match classify(href, cwd) {
            LinkTarget::External(url) => {
                cx.open_url(&url);
            }
            LinkTarget::Fragment(_) | LinkTarget::Unsupported => {}
            LinkTarget::File(file) => {
                self.open_file_link(file, preview_local, window, cx);
            }
        }
    }

    /// Preview a file by its path in the selected thread's directory.
    pub(in crate::views) fn preview_path(
        &mut self,
        path: &Path,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .store
            .as_ref()
            .and_then(|store| store.catalog_row(store.selected()?))
            .map_or(self.project.as_path(), |row| row.cwd.as_path());
        let mut file = FileLink::from_exact_path(cwd.join(path));
        file.line = line.map(|start| ox_desk_core::file_links::LineRange {
            start,
            end: None,
            column: None,
        });
        self.open_file_link(file, true, window, cx);
    }

    fn open_file_link(
        &mut self,
        file: FileLink,
        preview_local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_local = self.link.remote().is_none();
        if is_local {
            let home = local_home();
            if let Some((existing, matched_literal)) =
                resolve_local_existing(&file, home.as_deref())
            {
                if !preview_local {
                    cx.open_with_system(&existing);
                    return;
                }
                self.file_preview_generation = self.file_preview_generation.wrapping_add(1);
                let generation = self.file_preview_generation;
                let path = existing.clone();
                let renderer = cx.svg_renderer();
                let task = cx.spawn_in(window, async move |view, cx| {
                    let result = cx
                        .background_spawn(async move {
                            read_local_preview(&path, matched_literal)
                                .and_then(|file| PreparedFile::new(file, renderer))
                        })
                        .await;
                    let _ = view.update(cx, |s, cx| {
                        let Some(preview) = s
                            .file_preview
                            .as_mut()
                            .filter(|p| p.generation == generation)
                        else {
                            return;
                        };
                        match result {
                            Ok(loaded) => preview.apply_loaded(loaded, cx),
                            Err(err) => preview.state = LoadState::Error(err),
                        }
                        cx.notify();
                    });
                });
                self.file_preview = Some(FilePreview {
                    generation,
                    link: file,
                    resolved_path: existing,
                    host_label: "This computer".into(),
                    is_local: true,
                    local_exists: true,
                    state: LoadState::Loading,
                    rendered_text: SharedString::default(),
                    line_ranges: Vec::new(),
                    view_mode: ViewMode::Source,
                    window_start: 0,
                    window_len: PAGE_LINES,
                    _task: Some(task),
                });
                cx.notify();
                return;
            }
            let missing = file.expand_tilde(home.as_deref());
            self.file_preview_generation = self.file_preview_generation.wrapping_add(1);
            self.file_preview = Some(FilePreview {
                generation: self.file_preview_generation,
                link: file,
                resolved_path: missing,
                host_label: "This computer".into(),
                is_local: true,
                local_exists: false,
                state: LoadState::Error("File not found on this host.".into()),
                rendered_text: SharedString::default(),
                line_ranges: Vec::new(),
                view_mode: ViewMode::Source,
                window_start: 0,
                window_len: PAGE_LINES,
                _task: None,
            });
            cx.notify();
            return;
        }

        // Paired remote host: fetch a bounded preview from the owning host.
        let host_label = self
            .link
            .remote()
            .map(|h| h.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "Remote host".into());
        self.file_preview_generation = self.file_preview_generation.wrapping_add(1);
        let generation = self.file_preview_generation;
        let resolved_path = file.path.clone();
        self.file_preview = Some(FilePreview {
            generation,
            link: file,
            resolved_path,
            host_label,
            is_local: false,
            local_exists: false,
            state: LoadState::Loading,
            rendered_text: SharedString::default(),
            line_ranges: Vec::new(),
            view_mode: ViewMode::Source,
            window_start: 0,
            window_len: PAGE_LINES,
            _task: None,
        });
        self.read_remote_preview(window, cx);
    }

    fn read_remote_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.file_preview else {
            return;
        };
        let generation = preview.generation;
        let host = self.link.clone();
        let project = self.project.clone();
        let renderer = cx.svg_renderer();
        let path = preview.link.path.clone();
        let literal = preview.link.literal_path.clone();
        preview.state = LoadState::Loading;
        preview._task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let file = host
                        .read_workspace_file(project, path, literal)
                        .map_err(|e| e.to_string())?;
                    PreparedFile::new(file, renderer)
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                let Some(preview) = s
                    .file_preview
                    .as_mut()
                    .filter(|p| p.generation == generation)
                else {
                    return;
                };
                match result {
                    Ok(file) => preview.apply_loaded(file, cx),
                    Err(message) => {
                        preview.state = if workspace_preview::is_outside_workspace(&message) {
                            LoadState::OutsideWorkspace {
                                message,
                                saving: false,
                                save_error: None,
                            }
                        } else {
                            LoadState::Error(message)
                        };
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn allow_outside_preview(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self
            .file_preview
            .as_mut()
            .filter(|p| p.generation == generation)
        else {
            return;
        };
        let LoadState::OutsideWorkspace {
            saving, save_error, ..
        } = &mut preview.state
        else {
            return;
        };
        if *saving {
            return;
        }
        let Some(host) = self.link.remote().cloned() else {
            return;
        };
        *saving = true;
        *save_error = None;
        let link = self.link.clone();
        let project = self.project.clone();
        preview._task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move { link.workspace_preview_setting(Some(true)) })
                .await;
            let _ = view.update_in(cx, |s, window, cx| {
                if s.project != project
                    || !s
                        .link
                        .remote()
                        .is_some_and(|selected| selected.same_pairing(&host))
                {
                    return;
                }
                let Some(preview) = s
                    .file_preview
                    .as_mut()
                    .filter(|p| p.generation == generation)
                else {
                    return;
                };
                let LoadState::OutsideWorkspace {
                    saving, save_error, ..
                } = &mut preview.state
                else {
                    return;
                };
                *saving = false;
                match result {
                    Ok(status) if status.enabled() => s.read_remote_preview(window, cx),
                    Ok(_) => {
                        *save_error =
                            Some("The host still limits previews to the workspace.".into())
                    }
                    Err(err) => *save_error = Some(err.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn file_preview_sheet(
        &self,
        max_height: Pixels,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let preview = self.file_preview.as_ref()?;
        let p = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        let title = preview.link.file_name();
        let location = preview.link.location_label();
        let path_text = preview.resolved_path.display().to_string();
        let path_copy_key = SharedString::from(format!("file-path:{}", preview.generation));
        let path_copied = crate::kit::copied_recently(&path_copy_key);
        let copy_path = path_text.clone();
        let path_key_for_click = path_copy_key.clone();

        let eyebrow = match &preview.state {
            LoadState::Loaded(file) if file.is_directory => "WORKSPACE FOLDER",
            _ => "WORKSPACE FILE",
        };

        let header = row()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                small(p, eyebrow)
                                    .font_family(crate::appearance::LABEL_FONT)
                                    .text_color(rgb(p.accent)),
                            )
                            .child(small(p, preview.host_label.clone()).truncate()),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(p.text(Step::Ui))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .when_some(location, |r, loc| {
                                r.child(small(p, loc).text_color(rgb(p.accent)))
                            }),
                    ),
            )
            .child(button(
                p,
                "file-preview-close",
                "Close",
                false,
                true,
                cx.listener(|s, _, _, cx| s.close_file_preview(cx)),
            ));

        let path_well = div()
            .w_full()
            .min_w_0()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(p.nav))
            .border_1()
            .border_color(rgb(p.line))
            .font_family(mono.clone())
            .text_size(p.text(Step::Meta))
            .text_color(rgb(p.muted))
            .truncate()
            .child(path_text.clone());

        let body: AnyElement = match &preview.state {
            LoadState::Loading => div()
                .py_2()
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.muted))
                .child("Reading file from host…")
                .into_any_element(),
            LoadState::OutsideWorkspace {
                message,
                saving,
                save_error,
            } => {
                let generation = preview.generation;
                let allow = button(
                    p,
                    "allow-outside-preview",
                    if *saving {
                        "Saving…"
                    } else {
                        "Allow previews outside the workspace"
                    },
                    true,
                    !*saving,
                    cx.listener(move |s, _, window, cx| {
                        s.allow_outside_preview(generation, window, cx)
                    }),
                );
                col()
                    .gap_2()
                    .child(format!("This file is outside the workspace on {}.", preview.host_label))
                    .child(small(p, "Paired devices will be able to preview other files on this host. Change this in Settings → Hosts → Previews outside workspaces."))
                    .child(row().child(allow))
                    .when_some(save_error.as_ref(), |section, err| {
                        section.child(crate::platform::layout_probe::mark_element(
                            div().relative().child(small(p, err.clone()).text_color(rgb(p.warning))),
                            &"file-preview-save-error".into(), &err.clone().into(), false,
                        )).child(small(p, message.clone()))
                    })
                    .into_any_element()
            }
            LoadState::Png { image, total_bytes } => {
                let image = image.read(cx);
                let size = image.size(0);
                let (width, height) = (u32::from(size.width), u32::from(size.height));
                let display_height = px(height as f32).min(max_height * 0.57);
                let image_box = div().relative().w_full().h(display_height).child(
                    img(image.clone())
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(display_height)
                        .object_fit(ObjectFit::ScaleDown),
                );
                col()
                    .w_full()
                    .min_w_0()
                    .gap_1()
                    .child(crate::platform::layout_probe::mark_element(
                        image_box,
                        &"file-preview-image".into(),
                        &"PNG preview".into(),
                        false,
                    ))
                    .child(small(
                        p,
                        format!("{width} × {height} · {}", format_bytes(*total_bytes)),
                    ))
                    .into_any_element()
            }
            LoadState::Error(message) => div()
                .p_2()
                .rounded_md()
                .bg(rgb(mix(p.panel, p.warning, 10)))
                .border_1()
                .border_color(rgb(p.line))
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.fg))
                .child(message.clone())
                .into_any_element(),
            LoadState::Loaded(file) if file.is_binary => div()
                .p_2()
                .rounded_md()
                .bg(rgb(p.nav))
                .border_1()
                .border_color(rgb(p.line))
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.muted))
                .child(format!(
                    "Binary file ({}). Copy the path to open it on the host.",
                    format_bytes(file.total_bytes)
                ))
                .into_any_element(),
            LoadState::Loaded(file) if file.is_directory => {
                let entries: Vec<&str> = file
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .lines()
                    .filter(|name| !name.is_empty())
                    .collect();
                let dir_path = file.path.clone();
                let mut list = col()
                    .w_full()
                    .min_w_0()
                    .gap(px(2.))
                    .p_2()
                    .rounded_md()
                    .bg(rgb(p.nav))
                    .border_1()
                    .border_color(rgb(p.line));
                if entries.is_empty() {
                    list = list.child(
                        div()
                            .font_family(mono.clone())
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("Empty folder."),
                    );
                } else {
                    for (index, entry) in entries.iter().enumerate() {
                        let clean_name = entry.trim_end_matches('/');
                        let child_path = dir_path.join(clean_name);
                        let label = (*entry).to_owned();
                        list = list.child(
                            button(
                                p,
                                ("file-preview-dir-entry", index),
                                label,
                                false,
                                true,
                                cx.listener(move |s, _, window, cx| {
                                    s.open_file_link(
                                        FileLink::from_exact_path(child_path.clone()),
                                        true,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .w_full()
                            .justify_start(),
                        );
                    }
                }
                col()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_S))
                    .child(list)
                    .when(file.truncated, |c| {
                        c.child(small(
                            p,
                            format!(
                                "Showing the first {LOCAL_DIR_ENTRIES} of {} entries.",
                                file.total_bytes
                            ),
                        ))
                    })
                    .into_any_element()
            }
            LoadState::Loaded(file) if preview.view_mode == ViewMode::Rendered => {
                let text = preview.rendered_text.clone();
                let scrollable = text.len() >= 16 * 1024;
                let rendered_height = (max_height - px(140.)).max(px(240.));
                let base_dir = file
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| self.project.clone());
                let workbench = cx.weak_entity();
                let rendered = TextView::markdown(
                    SharedString::from(format!("desktop-file-preview-{}", preview.generation)),
                    text,
                )
                .selectable(true)
                .when(scrollable, |view| view.scrollable(true).h(rendered_height))
                .on_link_click(move |url, event, window, cx| {
                    let activate = match event {
                        ClickEvent::Mouse(click) => {
                            matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
                        }
                        ClickEvent::Keyboard(_) => true,
                        ClickEvent::Touch(click) => !click.long_press,
                    };
                    if !activate {
                        return;
                    }
                    let _ = workbench.update(cx, |s, cx| {
                        s.activate_markdown_link(url.as_ref(), &base_dir, true, window, cx);
                    });
                });
                col()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_S))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .p_3()
                            .rounded_md()
                            .bg(rgb(p.nav))
                            .border_1()
                            .border_color(rgb(p.line))
                            .child(rendered),
                    )
                    .when(file.truncated, |c| {
                        c.child(small(
                            p,
                            format!(
                                "Showing the first {} of {}.",
                                format_bytes(LOCAL_PREVIEW_BYTES as u64),
                                format_bytes(file.total_bytes)
                            ),
                        ))
                    })
                    .into_any_element()
            }
            LoadState::Loaded(file) => {
                let text = file.content.as_deref().unwrap_or("");
                let total_lines = preview.line_ranges.len();
                let start = preview.window_start.min(total_lines);
                let end = (start + preview.window_len).min(total_lines);
                let target_line = preview.link.line.as_ref();
                let show_numbers = !file.is_directory;

                let mut well = col()
                    .w_full()
                    .min_w_0()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(p.nav))
                    .border_1()
                    .border_color(rgb(p.line))
                    .font_family(mono.clone())
                    .text_size(p.text(Step::Meta));

                if total_lines == 0 {
                    well = well.child(div().text_color(rgb(p.muted)).child(if file.is_directory {
                        "Empty folder."
                    } else {
                        "Empty file."
                    }));
                } else {
                    let raw_lines: Vec<&str> = preview.line_ranges[start..end]
                        .iter()
                        .map(|&(ls, le)| &text[ls..le])
                        .collect();
                    let path_hint = file.path.to_string_lossy();
                    let syntax_spans = if show_numbers {
                        crate::kit::syntax::highlight_code_lines(&path_hint, &raw_lines, p, cx)
                    } else {
                        vec![Vec::new(); raw_lines.len()]
                    };
                    let mut lines = selectable::Lines::new(
                        "file-preview-lines",
                        Surface::FilePreview.order(0, 0),
                    );
                    let mut rows = col().w_full().min_w_0();
                    for ((offset, &line), line_highlights) in
                        raw_lines.iter().enumerate().zip(syntax_spans)
                    {
                        let line_no = start + offset + 1;
                        let highlighted = show_numbers
                            && target_line.is_some_and(|range| range.contains(line_no));
                        let mut line_row = row()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .px(px(4.))
                            .when(highlighted, |r| r.bg(rgb(mix(p.nav, p.accent, 18))));
                        if show_numbers {
                            line_row = line_row.child(
                                div()
                                    .w(px(36.))
                                    .flex_shrink_0()
                                    .text_color(rgb(if highlighted { p.accent } else { p.muted }))
                                    .child(format!("{line_no:>4}")),
                            );
                        }
                        let mut styled = lines.line(line.to_owned());
                        if !line_highlights.is_empty() {
                            styled = styled.with_highlights(line_highlights);
                        }
                        line_row = line_row
                            .child(div().flex_1().min_w_0().text_color(rgb(p.fg)).child(styled));
                        rows = rows.child(line_row);
                    }
                    well = well.child(lines.around(rows));
                }

                let has_earlier = start > 0;
                let has_more = end < total_lines;
                col()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_S))
                    .when(has_earlier, |c| {
                        c.child(button(
                            p,
                            "file-preview-earlier",
                            "Show earlier lines",
                            false,
                            true,
                            cx.listener(|s, _, _, cx| {
                                if let Some(preview) = &mut s.file_preview {
                                    let step = preview.window_start.min(PAGE_LINES);
                                    preview.window_start -= step;
                                    preview.window_len += step;
                                    cx.notify();
                                }
                            }),
                        ))
                    })
                    .child(well)
                    .when(has_more, |c| {
                        let remaining = total_lines - end;
                        c.child(button(
                            p,
                            "file-preview-more",
                            format!("Show {} more lines", remaining.min(PAGE_LINES)),
                            false,
                            true,
                            cx.listener(|s, _, _, cx| {
                                if let Some(preview) = &mut s.file_preview {
                                    preview.window_len += PAGE_LINES;
                                    cx.notify();
                                }
                            }),
                        ))
                    })
                    .when(file.truncated, |c| {
                        c.child(small(
                            p,
                            if file.is_directory {
                                format!(
                                    "Showing the first {LOCAL_DIR_ENTRIES} of {} entries.",
                                    file.total_bytes
                                )
                            } else {
                                format!(
                                    "Showing the first {} of {}.",
                                    format_bytes(LOCAL_PREVIEW_BYTES as u64),
                                    format_bytes(file.total_bytes)
                                )
                            },
                        ))
                    })
                    .into_any_element()
            }
        };

        let has_copy_content = matches!(
            &preview.state,
            LoadState::Loaded(file) if file.content.as_deref().is_some_and(|content| !content.is_empty())
        );
        let content_copy_key = SharedString::from(format!("file-content:{}", preview.generation));
        let content_copied = crate::kit::copied_recently(&content_copy_key);
        let ide = crate::app::ide::current(cx);
        let editor = ide.editor;
        let open_line = preview
            .link
            .line
            .as_ref()
            .map(|r| r.start)
            .or_else(|| (preview.window_start > 0).then_some(preview.window_start + 1));
        let open_col = preview.link.line.as_ref().and_then(|r| r.column);
        let remote_ssh_host = (!preview.is_local)
            .then(|| self.link.remote())
            .flatten()
            .and_then(|host| ide.ssh_alias(&host.id).map(str::to_owned))
            .filter(|_| editor.supports_remote_ssh());
        let open_path =
            (preview.is_local && preview.local_exists).then(|| preview.resolved_path.clone());
        let remote_open_path = remote_ssh_host
            .is_some()
            .then(|| preview.resolved_path.clone());
        let reveal_path = open_path.clone();

        let is_markdown = preview.is_markdown_file();
        let view_mode = preview.view_mode;
        let actions = row()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_2()
            .when(is_markdown, |r| {
                r.child(choice_button(
                    p,
                    "file-preview-mode-rendered",
                    "Rendered",
                    view_mode == ViewMode::Rendered,
                    true,
                    cx.listener(|s, _, _, cx| {
                        if let Some(preview) = &mut s.file_preview {
                            preview.view_mode = ViewMode::Rendered;
                            cx.notify();
                        }
                    }),
                ))
                .child(choice_button(
                    p,
                    "file-preview-mode-source",
                    "Source",
                    view_mode == ViewMode::Source,
                    true,
                    cx.listener(|s, _, _, cx| {
                        if let Some(preview) = &mut s.file_preview {
                            preview.view_mode = ViewMode::Source;
                            cx.notify();
                        }
                    }),
                ))
            })
            .when_some(open_path, |r, path| {
                let label = editor.open_button_label(false);
                r.child(button(
                    p,
                    "file-preview-open",
                    label,
                    true,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        if let Err(error) =
                            crate::platform::ide::open_local(editor, &path, open_line, open_col, cx)
                        {
                            if let Some(store) = &mut s.store {
                                let _ = store;
                            }
                            eprintln!("ox-desktop: {error}");
                        }
                    }),
                ))
            })
            .when_some(
                remote_ssh_host.zip(remote_open_path),
                |r, (ssh_host, path)| {
                    let label = editor.open_button_label(true);
                    r.child(button(
                        p,
                        "file-preview-open",
                        label,
                        true,
                        true,
                        move |_, _, cx| {
                            if let Err(error) = crate::platform::ide::open_remote_ssh(
                                editor, &ssh_host, &path, open_line, open_col, cx,
                            ) {
                                eprintln!("ox-desktop: {error}");
                            }
                        },
                    ))
                },
            )
            .when_some(reveal_path, |r, path| {
                r.child(button(
                    p,
                    "file-preview-reveal",
                    "Reveal",
                    false,
                    true,
                    move |_, _, cx| cx.reveal_path(&path),
                ))
            })
            .child(button(
                p,
                "file-preview-copy-path",
                if path_copied {
                    "Copied ✓"
                } else {
                    "Copy path"
                },
                false,
                true,
                move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                    crate::kit::mark_copied(path_key_for_click.clone(), cx);
                },
            ))
            .when(has_copy_content, |r| {
                let key = content_copy_key.clone();
                r.child(button(
                    p,
                    "file-preview-copy-content",
                    if content_copied {
                        "Copied contents ✓"
                    } else {
                        "Copy contents"
                    },
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        if let Some(preview) = &s.file_preview
                            && let LoadState::Loaded(file) = &preview.state
                            && let Some(text) = file.content.as_deref()
                            && !text.is_empty()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
                            crate::kit::mark_copied(key.clone(), cx);
                        }
                    }),
                ))
            });

        let frame = col()
            .id("file-link-sheet")
            .w_full()
            .flex_shrink_0()
            .max_h(max_height)
            .p_3()
            .gap_2()
            .border_t_2()
            .border_color(rgb(p.line_strong))
            .bg(rgb(p.panel));

        Some(
            frame
                .child(header.flex_shrink_0())
                .child(crate::platform::layout_probe::mark_element(
                    path_well.relative().flex_shrink_0(),
                    &"file-preview-path".into(),
                    &path_text.into(),
                    false,
                ))
                .child(
                    div()
                        .id("file-preview-body")
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(body),
                )
                .child(actions.flex_shrink_0())
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{read_local_preview, resolve_local_existing};
    use ox_desk_core::file_links::{LinkTarget, classify};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn local_previews_recognize_png_bytes_in_a_literal_filename() {
        let dir = TempDir::new().unwrap();
        let literal = dir.path().join("cover.png:17");
        let image = include_bytes!("../../../assets/workstation.png");
        fs::write(&literal, image).unwrap();
        let file = read_local_preview(&literal, true).unwrap();
        let png = file.png.unwrap();
        assert_eq!(png.dimensions(), (441, 300));
        assert_eq!(png.into_bytes(), &image[..]);
        assert!(file.matched_literal);
        assert!(file.content.is_none());
        fs::write(&literal, b"Exif\0not a PNG").unwrap();
        let file = read_local_preview(&literal, true).unwrap();
        assert!(file.is_binary && file.png.is_none());
    }

    #[test]
    fn resolves_local_worktree_links_from_all_harness_formats() {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs/design");
        fs::create_dir_all(&docs).unwrap();
        let plan = docs.join("routines.md");
        fs::write(&plan, "# Routines\nline 2\n").unwrap();
        let spaced = docs.join("my plan.md");
        fs::write(&spaced, "spaced\n").unwrap();

        // Issue 483 reproduction: bare absolute path (Codex / Claude Code / OpenCode).
        let abs = plan.to_str().unwrap();
        let LinkTarget::File(abs_link) = classify(abs, dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(
            resolve_local_existing(&abs_link, None),
            Some((plan.clone(), false))
        );

        // Antigravity file:// URI with line range.
        let file_uri = format!("file://{abs}#L1-L2");
        let LinkTarget::File(uri_link) = classify(&file_uri, dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(
            resolve_local_existing(&uri_link, None),
            Some((plan.clone(), false))
        );

        // Codex/Claude/OpenCode :line:col suffix and relative path.
        let LinkTarget::File(rel_link) = classify("docs/design/routines.md:2:1", dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(
            resolve_local_existing(&rel_link, None),
            Some((plan.clone(), false))
        );

        // Literal filename ending in :digits is preferred when present.
        let literal = docs.join("report:2026");
        fs::write(&literal, "2026\n").unwrap();
        let LinkTarget::File(lit_link) = classify("docs/design/report:2026", dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(
            resolve_local_existing(&lit_link, None),
            Some((literal, true))
        );

        // Bare percent-encoded spaces fallback.
        let LinkTarget::File(spaced_link) = classify("docs/design/my%20plan.md", dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(
            resolve_local_existing(&spaced_link, None),
            Some((spaced, false))
        );

        // Missing file does not resolve as existing.
        let LinkTarget::File(missing_link) = classify("docs/design/missing.md", dir.path()) else {
            panic!("expected file link");
        };
        assert_eq!(resolve_local_existing(&missing_link, None), None);

        // Local preview reads UTF-8 content cleanly.
        let preview = read_local_preview(&plan, false).unwrap();
        assert_eq!(preview.content.as_deref(), Some("# Routines\nline 2\n"));
        assert!(!preview.is_binary && !preview.is_directory && !preview.truncated);
    }
}
