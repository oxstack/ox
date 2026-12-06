//! State and bounded display pagination for the mobile workspace file viewer.
//!
//! Kept pure and platform-independent so host unit tests exercise link
//! loading, stale-response filtering, line-window positioning, and pagination.
use ox_desk_core::{
    file_links::{FileLink, is_markdown_path, preview_window},
    host_protocol::WorkspaceFile,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadState {
    Loading,
    Loaded(WorkspaceFile),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenFilePreview {
    pub(crate) generation: u64,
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

    pub(crate) fn begin(&mut self, link: FileLink) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let generation = self.next_generation;
        let path = link.path.clone();
        self.open = Some(OpenFilePreview {
            generation,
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
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let path = link.path.clone();
        self.open = Some(OpenFilePreview {
            generation: self.next_generation,
            link,
            path,
            state: LoadState::Error(message.into()),
            view_mode: ViewMode::Source,
            window_start: 0,
            window_len: PAGE_LINES,
        });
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
            Ok(file) => {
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
                open.state = LoadState::Loaded(file);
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
        let gen1 = state.begin(sample_link("/repo/a.md"));
        let gen2 = state.begin(sample_link("file:///repo/b.rs#L120-L125"));

        // Stale reply for gen1 must be ignored.
        assert!(!state.finish(
            gen1,
            Ok(WorkspaceFile {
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
        let gen3 = state.begin(sample_link("/repo/docs/routines.md"));
        assert!(state.finish(
            gen3,
            Ok(WorkspaceFile {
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
        let gen4 = state.begin(sample_link("/repo/report:2026"));
        assert!(state.finish(
            gen4,
            Ok(WorkspaceFile {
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
