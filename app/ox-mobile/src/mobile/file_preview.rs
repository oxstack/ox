//! Mobile conversation link activation and workspace file preview sheet.
//!
//! External web links open in the system browser.
//! Workspace file links open a read-only OX Arcade sheet backed by the paired
//! host's `ReadWorkspaceFile` frame, with Copy path always available.
use super::{Mobile, Screen, button, column};
use crate::{
    arcade::{self, Palette, Tone, mix},
    code_copy::{self, CopyState},
    file_preview::{LoadState, PAGE_LINES, PreviewReply, ViewMode, bounded_line, format_bytes},
    remote,
};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, button::ButtonVariants as _,
    text::TextView,
};
use ox_desk_core::file_links::{FileLink, LinkTarget, classify};
use std::path::Path;

impl Mobile {
    pub(super) fn close_file_preview(&mut self, cx: &mut Context<Self>) {
        self.file_preview_task = None;
        if self.file_preview.close() {
            cx.notify();
        }
    }

    fn can_attach_preview_screenshot(&self) -> bool {
        let Some(store) = self.store() else {
            return false;
        };
        let owner = self.owner();
        let can_stage = match owner {
            Some(id) => store.can_compose(Some(id)) || store.can_queue(id),
            None => store.can_compose(None),
        };
        can_stage
            && (store.replica_can_attach_image(owner) || store.replica_can_attach_file(owner))
            && crate::image_attachments::remaining(store.draft_images(owner)) > 0
    }

    fn attach_preview_screenshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((bytes, file_name)) = self.file_preview.current().and_then(|preview| {
            let LoadState::Image(png) = &preview.state else {
                return None;
            };
            Some((png.bytes.clone(), preview.link.file_name()))
        }) else {
            return;
        };
        let owner = self.owner().map(str::to_owned);
        let result = match self.store_mut() {
            Some(store) => crate::file_preview::attach_preview_png_to_store(
                store,
                owner.as_deref(),
                &bytes,
                &file_name,
            ),
            None => Err("Open a conversation before attaching a screenshot."),
        };
        match result {
            Ok(image) => {
                if let Some(storage) = &self.draft_storage {
                    storage.stage(&image);
                }
                self.flush_drafts();
                self.schedule_draft_save(window, cx);
                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                self.close_file_preview(cx);
                self.refresh_conversation(window, cx);
                cx.notify();
            }
            Err(message) => {
                self.failure(std::io::Error::other(message), cx);
            }
        }
    }

    pub(super) fn activate_markdown_link(
        &mut self,
        href: &str,
        cwd: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match classify(href, cwd) {
            LinkTarget::External(url) => cx.open_url(&url),
            LinkTarget::Fragment(_) | LinkTarget::Unsupported => {}
            LinkTarget::File(file) => self.open_file_preview(file, window, cx),
        }
    }

    pub(super) fn open_file_preview(
        &mut self,
        file: FileLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.blur(cx);
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        // Only one inline sheet is open at a time so the composer stays tucked away cleanly.
        self.conversation_tools_open = false;
        self.session_actions.close();
        self.access_picker.close();

        let Some(client) = self.client.clone() else {
            self.file_preview_task = None;
            self.file_preview.fail_immediately(
                file,
                "Reconnect to this host to preview this file. You can still copy the path.",
            );
            cx.notify();
            return;
        };
        let Some(binding) = self.preview_binding() else {
            self.file_preview_task = None;
            self.file_preview.fail_immediately(
                file,
                "Open a workspace conversation to preview files from this host. You can still copy the path.",
            );
            cx.notify();
            return;
        };

        let request_path = file.path.clone();
        let literal_path = file.literal_path.clone();
        let project = binding.scope.project.clone();
        let generation = self.file_preview.begin(file, Some(binding.clone()));
        let renderer = cx.svg_renderer();
        self.file_preview_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let file =
                        remote::read_workspace_file(client, project, request_path, literal_path)
                            .map_err(|error| error.to_string())?;
                    Ok(PreviewReply::decode(file, |png| {
                        gpui::Image::from_bytes(gpui::ImageFormat::Png, png.into_bytes())
                            .to_image_data(renderer)
                            .map_err(|_| {
                                "The PNG could not be decoded. You can still copy its path."
                                    .to_owned()
                            })
                    }))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if binding.matches(app.preview_binding().as_ref())
                    && app.file_preview.finish(generation, result, |pixels| {
                        cx.new(|cx| {
                            // The final sheet handle releases the native texture on close,
                            // replacement, host switch or window teardown.
                            cx.on_release(|image: &mut std::sync::Arc<gpui::RenderImage>, cx| {
                                cx.drop_image(image.clone(), None)
                            })
                            .detach();
                            pixels
                        })
                    })
                {
                    app.file_preview_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(super) fn file_preview_sheet(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let preview = self.file_preview.current()?;
        let p = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        let title = preview.link.file_name();
        let location = preview.link.location_label();
        let path_text = preview.path.display().to_string();
        let eyebrow = match &preview.state {
            LoadState::Loaded(file) if file.is_directory => "WORKSPACE FOLDER",
            LoadState::Image(_) => "PNG IMAGE",
            _ => "WORKSPACE FILE",
        };

        let path_key = format!("mobile-file-path:{}:{}", self.origin, preview.generation);
        let path_copy_state = code_copy::state(&path_key);
        let path_label = match path_copy_state {
            CopyState::Idle => "Copy path",
            CopyState::Copied => "Copied ✓",
            CopyState::Failed => "Copy failed",
        };
        let copy_path_value = path_text.clone();
        let path_key_click = path_key.clone();

        let has_copy_content = matches!(
            &preview.state,
            LoadState::Loaded(file) if file.content.as_deref().is_some_and(|content| !content.is_empty())
        );
        let content_key = format!("mobile-file-content:{}:{}", self.origin, preview.generation);
        let content_copy_state = code_copy::state(&content_key);
        let partial = matches!(&preview.state, LoadState::Loaded(file) if file.truncated);
        let content_label = match content_copy_state {
            CopyState::Idle if partial => "Copy loaded part",
            CopyState::Idle => "Copy contents",
            CopyState::Copied => "Copied ✓",
            CopyState::Failed => "Copy failed",
        };

        let is_markdown = preview.is_markdown_file();
        let view_mode = preview.view_mode;

        let mut card =
            arcade::card(p)
                .id("file-preview-sheet")
                .border_color(rgb(p.line_strong))
                .max_h_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(p, Tone::Accent, eyebrow, cx))
                        .child(button("file-preview-close", "Close").ghost().on_click(
                            cx.listener(|app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.close_file_preview(cx);
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.fg))
                                .child(title),
                        )
                        .when_some(location, |row, loc| {
                            row.child(arcade::status_pill(p, Tone::Accent, loc, cx))
                        }),
                )
                .child(
                    arcade::mono_well(p, cx)
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(path_text),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .when(is_markdown, |row| {
                            row.child(
                                button("file-preview-mode-rendered", "Rendered")
                                    .selected(view_mode == ViewMode::Rendered)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        if app.file_preview.set_mode(ViewMode::Rendered) {
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                button("file-preview-mode-source", "Source")
                                    .selected(view_mode == ViewMode::Source)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        if app.file_preview.set_mode(ViewMode::Source) {
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(button("file-preview-copy-path", path_label).on_click(
                            move |_, _, cx| {
                                code_copy::copy_text(path_key_click.clone(), &copy_path_value, cx);
                            },
                        ))
                        .when(has_copy_content, |row| {
                            let key = content_key.clone();
                            row.child(button("file-preview-copy-content", content_label).on_click(
                                cx.listener(move |app, _, _, cx| {
                                    if let Some(preview) = app.file_preview.current()
                                        && let LoadState::Loaded(file) = &preview.state
                                        && let Some(text) = file.content.as_deref()
                                        && !text.is_empty()
                                    {
                                        code_copy::copy_text(key.clone(), text, cx);
                                    }
                                }),
                            ))
                        }),
                );

        card = match &preview.state {
            LoadState::Loading => card.child(
                div()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("Reading file from host…"),
            ),
            LoadState::OutsideWorkspace { error } => {
                let generation = preview.generation;
                let busy = self.preview_access.busy();
                let mut restricted = column().child(arcade::banner(p, Tone::Muted, "OUTSIDE WORKSPACE",
                    "This file is outside the selected workspace. Allow previews outside workspaces on this host to open it.", cx));
                if let Some(error) = error {
                    restricted = restricted.child(arcade::banner(
                        p,
                        Tone::Warning,
                        "PREVIEW ACCESS",
                        error.clone(),
                        cx,
                    ));
                }
                let enable = button(
                    "file-preview-enable",
                    if busy {
                        "Updating host setting…"
                    } else {
                        "Allow on this host and open"
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.enable_for_preview(generation, window, cx)
                }));
                #[cfg(all(
                    feature = "paired-terminal-smoke",
                    any(
                        all(target_os = "ios", target_abi = "sim"),
                        all(target_os = "android", debug_assertions)
                    )
                ))]
                let enable = super::preview_smoke::tap_when_ready(
                    enable,
                    super::preview_smoke::Stage::Enable,
                    !busy,
                );
                card.child(restricted.child(enable))
            }
            LoadState::Error(message) => card.child(arcade::banner(
                p,
                Tone::Warning,
                "UNAVAILABLE",
                message.clone(),
                cx,
            )),
            LoadState::Image(png) => {
                let (width, height) = png.dimensions;
                let can_attach = self.can_attach_preview_screenshot();
                let attach_base =
                    button("file-preview-attach-screenshot", "Attach screenshot").w_full();
                let attach_btn = if can_attach {
                    arcade::primary_keycap(attach_base, p)
                } else {
                    arcade::disabled_keycap(attach_base, p).disabled(true)
                }
                .on_click(cx.listener(|app, _, window, cx| {
                    app.attach_preview_screenshot(window, cx);
                }));
                card.child(
                    column()
                        .items_start()
                        .child(
                            gpui::img(png.image.read(cx).clone())
                                .w_full()
                                .max_w(px(width as f32))
                                .aspect_ratio(width as f32 / height as f32)
                                .max_h(px(360.)),
                        )
                        .child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                            "{width} × {height} pixels · {}",
                            format_bytes(png.total_bytes)
                        )))
                        .child(attach_btn),
                )
            }
            LoadState::Loaded(file) if file.is_binary => card.child(arcade::banner(
                p,
                Tone::Muted,
                "BINARY FILE",
                format!(
                    "Binary file ({}). Copy the path to open it on the host.",
                    format_bytes(file.total_bytes)
                ),
                cx,
            )),
            LoadState::Loaded(file) if file.is_directory => {
                let entries: Vec<&str> = file
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .lines()
                    .filter(|name| !name.is_empty())
                    .collect();
                let dir_path = file.path.clone();
                let mut list = arcade::mono_well(p, cx).gap(px(4.));
                if entries.is_empty() {
                    list = list.child(div().text_color(rgb(p.muted)).child("Empty folder."));
                } else {
                    for (index, entry) in entries.iter().enumerate() {
                        let clean_name = entry.trim_end_matches('/');
                        let child_path = dir_path.join(clean_name);
                        let label = (*entry).to_owned();
                        list = list.child(
                            button(("mobile-file-dir-entry", index), label)
                                .ghost()
                                .w_full()
                                .justify_start()
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.open_file_preview(
                                        FileLink::from_exact_path(child_path.clone()),
                                        window,
                                        cx,
                                    );
                                })),
                        );
                    }
                }
                card.child(
                    column()
                        .w_full()
                        .min_w_0()
                        .child(list)
                        .when(file.truncated, |col| {
                            col.child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                                "Showing the first 200 of {} entries.",
                                file.total_bytes
                            )))
                        }),
                )
            }
            LoadState::Loaded(file) if view_mode == ViewMode::Rendered => {
                let text = preview
                    .shared_content
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_default();
                let scrollable = text.len() >= crate::markdown_cache::SCROLLABLE_THRESHOLD_BYTES;
                let base_dir = file
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .or_else(|| self.scope.as_ref().map(|scope| scope.project.clone()))
                    .unwrap_or_default();
                let app_weak = cx.weak_entity();
                let rendered = TextView::markdown(
                    SharedString::from(format!("mobile-file-preview-{}", preview.generation)),
                    text,
                )
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .when(scrollable, |view| view.scrollable(true).h(px(480.)))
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
                    let _ = app_weak.update(cx, |app, cx| {
                        app.activate_markdown_link(url.as_ref(), &base_dir, window, cx);
                    });
                });
                card.child(
                    column()
                        .w_full()
                        .min_w_0()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p_3()
                                .rounded(px(arcade::CONTROL_RADIUS))
                                .bg(rgb(p.nav))
                                .border_1()
                                .border_color(rgb(p.line))
                                .child(rendered),
                        )
                        .when(file.truncated, |col| {
                            col.child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                                "Showing the first 256.0 KB of {}.",
                                format_bytes(file.total_bytes)
                            )))
                        }),
                )
            }
            LoadState::Loaded(file) => {
                let text = file.content.as_deref().unwrap_or("");
                let total_lines = preview.line_ranges.len();
                let start = preview.window_start.min(total_lines);
                let end = (start + preview.window_len).min(total_lines);
                let target_line = preview.link.line.as_ref();
                let show_numbers = !file.is_directory;

                let mut well = arcade::mono_well(p, cx).gap(px(2.)).text_xs();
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
                        super::syntax::highlight_code_lines(&path_hint, &raw_lines, p, cx)
                    } else {
                        vec![Vec::new(); raw_lines.len()]
                    };
                    for ((offset, &line), line_highlights) in
                        raw_lines.iter().enumerate().zip(syntax_spans)
                    {
                        let line_no = start + offset + 1;
                        let highlighted = show_numbers
                            && target_line.is_some_and(|range| range.contains(line_no));
                        let mut line_row = div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .px(px(4.))
                            .when(highlighted, |r| r.bg(rgb(mix(p.nav, p.accent, 18))));
                        if show_numbers {
                            line_row = line_row.child(
                                div()
                                    .w(px(34.))
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_color(rgb(if highlighted { p.accent } else { p.muted }))
                                    .child(format!("{line_no:>4}")),
                            );
                        }
                        let mut selectable = super::selectable_line::selectable_line(
                            format!("file-line-{}-{line_no}", preview.generation),
                            bounded_line(line),
                            line_no as u64,
                        );
                        if !line_highlights.is_empty() {
                            selectable = selectable.with_highlights(line_highlights);
                        }
                        line_row = line_row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(rgb(p.fg))
                                .child(selectable),
                        );
                        well = well.child(line_row);
                    }
                }

                let has_earlier = start > 0;
                let has_more = end < total_lines;
                let remaining = total_lines.saturating_sub(end);
                card.child(
                    column()
                        .w_full()
                        .min_w_0()
                        .when(has_earlier, |col| {
                            col.child(
                                button("file-preview-earlier", "Show earlier lines")
                                    .ghost()
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        if app.file_preview.show_earlier() {
                                            cx.notify();
                                        }
                                    })),
                            )
                        })
                        .child(well)
                        .when(has_more, |col| {
                            col.child(
                                button(
                                    "file-preview-more",
                                    format!("Show {} more lines", remaining.min(PAGE_LINES)),
                                )
                                .ghost()
                                .on_click(cx.listener(
                                    |app, _, _, cx| {
                                        if app.file_preview.show_more() {
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        })
                        .when(file.truncated, |col| {
                            col.child(div().text_xs().text_color(rgb(p.muted)).child(
                                if file.is_directory {
                                    format!(
                                        "Showing the first 200 of {} entries.",
                                        file.total_bytes
                                    )
                                } else {
                                    format!(
                                        "Showing the first 256.0 KB of {}.",
                                        format_bytes(file.total_bytes)
                                    )
                                },
                            ))
                        }),
                )
            }
        };

        Some(card.into_any_element())
    }
}
