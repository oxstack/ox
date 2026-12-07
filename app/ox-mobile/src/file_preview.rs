//! State and bounded display pagination for the mobile workspace file viewer.
//!
//! Kept pure and platform-independent so host unit tests exercise link
//! loading, stale-response filtering, line-window positioning, and pagination.
use ox_desk_core::{
    file_links::{FileLink, is_markdown_path, preview_window},
    host_protocol::{Scope, WorkspaceFile},
    settings_protocol::workspace_preview,
};
use std::path::PathBuf;

/// Number of source lines revealed per page on mobile, matching `file_change`.
pub(crate) const PAGE_LINES: usize = 64;
/// Maximum display bytes for one rendered line row so minified lines stay bounded.
const MAX_LINE_DISPLAY_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewMode {
    Rendered,
    Source,
}

/// Captured at the tap. A saved grant belongs to this host; a retry belongs
/// to this conversation and this instance of its file sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewHost {
    pub origin: String,
    pub pairing: Option<String>,
    pub credential: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewBinding {
    pub host: PreviewHost,
    pub scope: Scope,
    pub thread: String,
}

impl PreviewBinding {
    pub(crate) fn matches(&self, current: Option<&Self>) -> bool {
        current.is_some_and(|current| {
            self.host == current.host
                && self.scope.project.as_os_str() == current.scope.project.as_os_str()
                && self.scope.route == current.scope.route
                && self.thread == current.thread
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreviewImage {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub image: std::sync::Arc<gpui::Image>,
    pub total_bytes: u64,
    pub dimensions: (u32, u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadState {
    Loading,
    Loaded(WorkspaceFile),
    Image(PreviewImage),
    OutsideWorkspace { error: Option<String> },
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenFilePreview {
    pub(crate) generation: u64,
    pub(crate) binding: Option<PreviewBinding>,
    pub(crate) link: FileLink,
    pub(crate) path: PathBuf,
    pub(crate) state: LoadState,
    pub(crate) view_mode: ViewMode,
    pub(crate) window_start: usize,
    pub(crate) window_len: usize,
}

impl OpenFilePreview {
    pub(crate) fn is_markdown_file(&self) -> bool {
        matches!(
            &self.state,
            LoadState::Loaded(file)
                if !file.is_directory && !file.is_binary && is_markdown_path(&file.path)
        )
    }
}

#[derive(Default)]
pub(crate) struct FilePreviewState {
    next_generation: u64,
    open: Option<OpenFilePreview>,
}

impl FilePreviewState {
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(crate) fn current(&self) -> Option<&OpenFilePreview> {
        self.open.as_ref()
    }

    pub(crate) fn begin(&mut self, link: FileLink, binding: Option<PreviewBinding>) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let generation = self.next_generation;
        let path = link.path.clone();
        self.open = Some(OpenFilePreview {
            generation,
            binding,
            link,
            path,
            state: LoadState::Loading,
            view_mode: ViewMode::Source,
            window_start: 0,
            window_len: PAGE_LINES,
        });
        generation
    }

    pub(crate) fn fail_immediately(&mut self, link: FileLink, message: impl Into<String>) {
        self.begin(link, None);
        self.open.as_mut().unwrap().state = LoadState::Error(message.into());
    }

    pub(crate) fn blocked_link(
        &self,
        generation: u64,
        current: Option<&PreviewBinding>,
    ) -> Option<&FileLink> {
        let open = self.open.as_ref()?;
        (open.generation == generation
            && matches!(open.state, LoadState::OutsideWorkspace { .. })
            && open.binding.as_ref()?.matches(current))
        .then_some(&open.link)
    }

    pub(crate) fn enable_failed(&mut self, generation: u64, message: String) {
        if let Some(open) = self.open.as_mut().filter(|f| f.generation == generation)
            && let LoadState::OutsideWorkspace { error } = &mut open.state
        {
            *error = Some(message);
        }
    }

    /// Apply a completed host fetch only if it matches the currently open generation.
    pub(crate) fn finish(
        &mut self,
        generation: u64,
        result: Result<WorkspaceFile, String>,
    ) -> bool {
        let Some(open) = self.open.as_mut().filter(|o| o.generation == generation) else {
            return false;
        };
        match result {
            Ok(mut file) => {
                if file.matched_literal {
                    open.link.line = None;
                    open.link.path = file.path.clone();
                }
                let total_lines = file
                    .content
                    .as_deref()
                    .map_or(0, |text| text.lines().count());
                let (start, end) = preview_window(total_lines, open.link.line.as_ref(), PAGE_LINES);
                open.path = file.path.clone();
                open.view_mode = if !file.is_directory
                    && !file.is_binary
                    && is_markdown_path(&file.path)
                    && open.link.line.is_none()
                {
                    ViewMode::Rendered
                } else {
                    ViewMode::Source
                };
                open.window_start = start;
                open.window_len = end.saturating_sub(start).max(PAGE_LINES);
                open.state = if let Some(png) = file.png.take() {
                    LoadState::Image(PreviewImage {
                        dimensions: png.dimensions(),
                        total_bytes: file.total_bytes,
                        #[cfg(any(target_os = "ios", target_os = "android"))]
                        image: std::sync::Arc::new(gpui::Image::from_bytes(
                            gpui::ImageFormat::Png,
                            png.into_bytes(),
                        )),
                    })
                } else {
                    LoadState::Loaded(file)
                };
            }
            Err(message) if workspace_preview::is_outside_workspace(&message) => {
                open.state = LoadState::OutsideWorkspace { error: None };
            }
            Err(message) => {
                open.state = LoadState::Error(message);
            }
        }
        true
    }

    pub(crate) fn show_earlier(&mut self) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        if open.window_start == 0 {
            return false;
        }
        let step = open.window_start.min(PAGE_LINES);
        open.window_start -= step;
        open.window_len += step;
        true
    }

    pub(crate) fn show_more(&mut self) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        open.window_len = open.window_len.saturating_add(PAGE_LINES);
        true
    }

    pub(crate) fn set_mode(&mut self, mode: ViewMode) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        if open.view_mode == mode {
            return false;
        }
        open.view_mode = mode;
        true
    }

    pub(crate) fn close(&mut self) -> bool {
        self.open.take().is_some()
    }
}

/// Clamp one display line at a UTF-8 boundary so a huge single-line file never
/// produces an unbounded text layout node on mobile.
pub(crate) fn bounded_line(line: &str) -> String {
    if line.len() <= MAX_LINE_DISPLAY_BYTES {
        return line.to_owned();
    }
    let end = line.floor_char_boundary(MAX_LINE_DISPLAY_BYTES);
    format!("{}…", &line[..end])
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::file_links::{LinkTarget, classify};
    use std::path::Path;

    fn sample_link(href: &str) -> FileLink {
        match classify(href, Path::new("/repo")) {
            LinkTarget::File(link) => link,
            other => panic!("expected file link, got {other:?}"),
        }
    }

    #[test]
    fn ignores_stale_responses_and_centers_on_linked_lines() {
        let mut state = FilePreviewState::default();
        let gen1 = state.begin(sample_link("/repo/a.md"), None);
        let gen2 = state.begin(sample_link("file:///repo/b.rs#L120-L125"), None);

        // Stale reply for gen1 must be ignored.
        assert!(!state.finish(
            gen1,
            Ok(WorkspaceFile {
                png: None,
                path: PathBuf::from("/repo/a.md"),
                content: Some("old".into()),
                truncated: false,
                total_bytes: 3,
                is_directory: false,
                is_binary: false,
                matched_literal: false,
            }),
        ));
        assert!(matches!(state.current().unwrap().state, LoadState::Loading));

        let content = (1..=200)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(state.finish(
            gen2,
            Ok(WorkspaceFile {
                png: None,
                path: PathBuf::from("/repo/b.rs"),
                content: Some(content),
                truncated: false,
                total_bytes: 1600,
                is_directory: false,
                is_binary: false,
                matched_literal: false,
            }),
        ));
        let open = state.current().unwrap();
        assert_eq!(open.view_mode, ViewMode::Source);
        assert!(!open.is_markdown_file());
        assert!(open.window_start <= 119);
        assert!(open.window_start + open.window_len >= 125);
        assert!(state.show_earlier());
        assert!(state.show_more());
        assert!(state.close());
        assert!(!state.is_open());

        // Markdown files without a line target default to Rendered and can toggle to Source.
        let gen3 = state.begin(sample_link("/repo/docs/routines.md"), None);
        assert!(state.finish(
            gen3,
            Ok(WorkspaceFile {
                png: None,
                path: PathBuf::from("/repo/docs/routines.md"),
                content: Some("# Routines\nBody".into()),
                truncated: false,
                total_bytes: 15,
                is_directory: false,
                is_binary: false,
                matched_literal: false,
            }),
        ));
        let md = state.current().unwrap();
        assert!(md.is_markdown_file());
        assert_eq!(md.view_mode, ViewMode::Rendered);
        assert!(state.set_mode(ViewMode::Source));
        assert_eq!(state.current().unwrap().view_mode, ViewMode::Source);

        // When the host matched a literal `:digits` filename, clear the parsed line reference.
        let gen4 = state.begin(sample_link("/repo/report:2026"), None);
        assert!(state.finish(
            gen4,
            Ok(WorkspaceFile {
                png: None,
                path: PathBuf::from("/repo/report:2026"),
                content: Some("2026 report".into()),
                truncated: false,
                total_bytes: 11,
                is_directory: false,
                is_binary: false,
                matched_literal: true,
            }),
        ));
        let lit = state.current().unwrap();
        assert_eq!(lit.link.file_name(), "report:2026");
        assert_eq!(lit.link.line, None);
    }

    #[test]
    fn enabling_requires_the_same_host_credential_conversation_and_open_sheet() {
        use ox_desk_core::runtime::Route;
        let binding = PreviewBinding {
            host: PreviewHost {
                origin: "iroh://work".into(),
                pairing: Some("work".into()),
                credential: "key1".into(),
            },
            scope: Scope {
                project: "/repo".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            thread: "chat".into(),
        };
        let link = sample_link("file:///outside/result.md#L5");
        let mut state = FilePreviewState::default();
        let first = state.begin(link.clone(), Some(binding.clone()));
        let denied = || Err(workspace_preview::OUTSIDE_WORKSPACE_MESSAGE.to_owned());
        assert!(state.finish(first, denied()));
        assert_eq!(state.blocked_link(first, Some(&binding)), Some(&link));
        for changed in [
            PreviewBinding {
                host: PreviewHost {
                    origin: "iroh://other".into(),
                    ..binding.host.clone()
                },
                ..binding.clone()
            },
            PreviewBinding {
                host: PreviewHost {
                    credential: "rotated".into(),
                    ..binding.host.clone()
                },
                ..binding.clone()
            },
            PreviewBinding {
                host: PreviewHost {
                    pairing: Some("other".into()),
                    ..binding.host.clone()
                },
                ..binding.clone()
            },
            PreviewBinding {
                scope: Scope {
                    project: "/other".into(),
                    ..binding.scope.clone()
                },
                ..binding.clone()
            },
            PreviewBinding {
                thread: "other-thread".into(),
                ..binding.clone()
            },
        ] {
            assert!(state.blocked_link(first, Some(&changed)).is_none());
        }
        assert!(state.blocked_link(first, None).is_none());
        state.enable_failed(first, "Host could not save".into());
        assert!(matches!(
            state.current().unwrap().state,
            LoadState::OutsideWorkspace { error: Some(_) }
        ));
        assert!(state.close());
        let next = state.begin(link, Some(binding.clone()));
        assert!(state.finish(next, denied()));
        assert!(state.blocked_link(first, Some(&binding)).is_none());
        assert!(state.finish(next, Err("Protected OX state".into())));
        assert!(state.blocked_link(next, Some(&binding)).is_none());
    }

    #[test]
    fn a_bounded_png_uses_the_image_view_and_other_binary_files_keep_their_fallback() {
        use ox_desk_core::host_protocol::WorkspacePng;
        let bytes = include_bytes!("../android/res/mipmap-mdpi/ic_launcher.png");
        let png = WorkspacePng::from_bytes(bytes.to_vec()).unwrap();
        let mut state = FilePreviewState::default();
        let generation = state.begin(sample_link("/repo/logo.png"), None);
        let mut file = WorkspaceFile {
            path: "/repo/logo.png".into(),
            content: None,
            png: Some(png),
            is_binary: true,
            is_directory: false,
            truncated: false,
            total_bytes: bytes.len() as u64,
            matched_literal: false,
        };
        assert!(state.finish(generation, Ok(file.clone())));
        let LoadState::Image(image) = &state.current().unwrap().state else {
            panic!("expected image")
        };
        assert_eq!(image.dimensions, (48, 48));
        assert_eq!(image.total_bytes, bytes.len() as u64);
        assert!(!state.current().unwrap().is_markdown_file());
        file.png = None;
        assert!(state.finish(generation, Ok(file)));
        assert!(
            matches!(state.current().unwrap().state, LoadState::Loaded(ref file) if file.is_binary)
        );
    }

    #[test]
    fn bounds_very_long_lines_at_utf8_boundary() {
        let long = format!("{}é{}", "x".repeat(MAX_LINE_DISPLAY_BYTES - 1), "tail");
        let clipped = bounded_line(&long);
        assert!(clipped.ends_with('…'));
        assert_eq!(clipped.len(), MAX_LINE_DISPLAY_BYTES - 1 + '…'.len_utf8());
    }

    #[test]
    fn immediate_failure_and_byte_formatting_stay_actionable() {
        let mut state = FilePreviewState::default();
        state.fail_immediately(sample_link("/repo/plan.md"), "Offline");
        assert!(state.is_open());
        assert_eq!(
            state.current().unwrap().state,
            LoadState::Error("Offline".into())
        );
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
    }
}
