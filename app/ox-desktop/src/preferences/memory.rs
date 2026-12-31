//! Editable library over the same store used by the worker gateway and the session host.
use super::forms;
use crate::{
    appearance::Palette,
    kit::{button, choice_button, col, danger_button, row, small},
    platform::{
        HostLink,
        hosts::SavedHost,
        remote::{self, MemoryAction, MemoryScopeChoice},
    },
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::input::{Input, InputState};
use ox_memory::{Kind, MemoryEntry, MemoryStore, NewMemory, Scope, Sensitivity};
use std::path::PathBuf;

pub(super) struct Library {
    link: HostLink,
    project: PathBuf,
    all_scopes: bool,
    entries: Vec<MemoryEntry>,
    host: String,
    text: Entity<InputState>,
    tags: Entity<InputState>,
    capability: Entity<InputState>,
    scope: MemoryScopeChoice,
    kind: Kind,
    sensitivity: Sensitivity,
    pin: bool,
    filter: Entity<InputState>,
    editing: Option<MemoryEntry>,
    loading: bool,
    error: Option<String>,
}

enum Change {
    Reload,
    Add {
        text: String,
        scope: MemoryScopeChoice,
        kind: Kind,
        sensitivity: Sensitivity,
        pin: bool,
        tags: Vec<String>,
        applies_to_capability: Option<String>,
    },
    Edit {
        previous: MemoryEntry,
        text: String,
    },
    Pin(MemoryEntry),
    Reverify(String),
    Keep(String),
    Forget(String),
}

pub(crate) fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in raw.split(',') {
        let tag = part.trim();
        if !tag.is_empty() && !tags.iter().any(|existing: &String| existing == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Preference => "Preference",
        Kind::Fact => "Fact",
        Kind::RoutingPolicy => "Routing policy",
    }
}

fn sensitivity_label(sensitivity: Sensitivity) -> &'static str {
    match sensitivity {
        Sensitivity::Private => "Private",
        Sensitivity::Public => "Public",
        Sensitivity::LocalOnly => "Local only",
    }
}

fn scope_choice_label(scope: MemoryScopeChoice) -> &'static str {
    match scope {
        MemoryScopeChoice::Project => "Project",
        MemoryScopeChoice::Global => "Global",
        MemoryScopeChoice::Host => "Host",
    }
}

fn entry_matches_query(entry: &MemoryEntry, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let scope_text = match &entry.scope {
        Scope::Global => "all projects global",
        Scope::Project(_) => "this project",
        Scope::Host(_) => "this host",
    };
    entry.text.to_lowercase().contains(needle)
        || entry
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(needle))
        || kind_label(entry.kind).to_lowercase().contains(needle)
        || entry.kind.as_str().contains(needle)
        || sensitivity_label(entry.sensitivity)
            .to_lowercase()
            .contains(needle)
        || scope_text.contains(needle)
        || entry
            .applies_to_capability
            .as_deref()
            .is_some_and(|cap| cap.to_lowercase().contains(needle))
        || entry
            .verified_host
            .as_deref()
            .is_some_and(|h| h.to_lowercase().contains(needle))
        || entry
            .stale_reason
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains(needle))
        || (entry.is_stale(None) && "stale".contains(needle))
}

impl Change {
    fn apply(
        self,
        remote: Option<SavedHost>,
        project: PathBuf,
        all_scopes: bool,
    ) -> Result<(String, Vec<MemoryEntry>), String> {
        if let Some(host) = remote {
            let reload_all_after_add = all_scopes
                && matches!(
                    &self,
                    Self::Add {
                        scope: MemoryScopeChoice::Project,
                        ..
                    }
                );
            let request_project = if all_scopes && !reload_all_after_add {
                None
            } else {
                Some(project.as_path())
            };
            let action = match self {
                Self::Reload => MemoryAction::Reload,
                Self::Add {
                    text,
                    scope,
                    kind,
                    sensitivity,
                    pin,
                    tags,
                    applies_to_capability,
                } => MemoryAction::Add {
                    text,
                    scope,
                    kind,
                    sensitivity,
                    pin,
                    tags,
                    applies_to_capability,
                },
                Self::Edit { previous, text } => MemoryAction::Edit { previous, text },
                Self::Pin(entry) => MemoryAction::Pin(entry),
                Self::Reverify(id) => MemoryAction::Reverify(id),
                Self::Keep(id) => MemoryAction::Keep(id),
                Self::Forget(id) => MemoryAction::Forget(id),
            };
            let result = remote::memory(&host, request_project, action)?;
            if reload_all_after_add {
                return remote::memory(&host, None, MemoryAction::Reload);
            }
            return Ok(result);
        }
        let store = MemoryStore::open_default().map_err(|e| e.to_string())?;
        let host = ox_memory::default_host_id();
        let caps = ox_memory::detect_local_capabilities(std::iter::empty());
        let freshness = ox_memory::FreshnessContext::for_local_host(&host, caps.iter().cloned());
        match self {
            Self::Reload => {}
            Self::Add {
                text,
                scope,
                kind,
                sensitivity,
                pin,
                tags,
                applies_to_capability,
            } => {
                let target_scope = match scope {
                    MemoryScopeChoice::Project => {
                        Scope::Project(ox_memory::canonical_project_id(&project))
                    }
                    MemoryScopeChoice::Global => Scope::Global,
                    MemoryScopeChoice::Host => Scope::Host(host.clone()),
                };
                store
                    .upsert_with_provenance(
                        NewMemory {
                            id: None,
                            scope: target_scope,
                            kind,
                            sensitivity,
                            text,
                            tags,
                            pin,
                            source_host: host.clone(),
                        },
                        ox_memory::MemoryProvenance {
                            source_run: None,
                            verified_at: Some(ox_memory::now_secs()),
                            verified_host: Some(host.clone()),
                            applies_to_capability: applies_to_capability
                                .as_deref()
                                .and_then(ox_memory::normalize_capability),
                        },
                    )
                    .map_err(|e| e.to_string())?;
            }
            Self::Edit { previous, text } => {
                store
                    .edit_text(&previous.id, previous.seq, &text, &host)
                    .map_err(|e| e.to_string())?;
            }
            Self::Pin(entry) => {
                store
                    .set_pin(&entry.id, !entry.pin, &host)
                    .map_err(|e| e.to_string())?;
            }
            Self::Reverify(id) => {
                store
                    .reverify(&id, &host, Some(&caps), ox_memory::now_secs())
                    .map_err(|e| e.to_string())?;
            }
            Self::Keep(id) => {
                store.keep_fresh(&id, &host).map_err(|e| e.to_string())?;
            }
            Self::Forget(id) => {
                store.forget(&id, &host).map_err(|e| e.to_string())?;
            }
        }
        let mut entries = if all_scopes {
            store
                .list(None, None, Sensitivity::LocalOnly)
                .map_err(|e| e.to_string())?
        } else {
            store
                .list_for_project(&project, &host, Sensitivity::LocalOnly)
                .map_err(|e| e.to_string())?
        };
        for entry in &mut entries {
            if let Some(reason) = ox_memory::evaluate_freshness(entry, &freshness)
                && entry.stale_reason.is_none()
            {
                entry.stale_reason = Some(reason);
            }
        }
        Ok((host, entries))
    }
}

impl Library {
    pub(super) fn new(
        project: PathBuf,
        link: HostLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = forms::input("", "Find a saved memory by text, tag, or kind", window, cx);
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            link,
            project,
            all_scopes: false,
            entries: Vec::new(),
            host: String::new(),
            text: forms::input(
                "",
                "For example, run the tests against the sandbox account",
                window,
                cx,
            ),
            tags: forms::input("", "Tags, comma-separated (optional)", window, cx),
            capability: forms::input(
                "",
                "Host capability, e.g. docker, ios-simulator, gpu (optional)",
                window,
                cx,
            ),
            scope: MemoryScopeChoice::Project,
            kind: Kind::Preference,
            sensitivity: Sensitivity::Private,
            pin: false,
            filter,
            editing: None,
            loading: false,
            error: None,
        };
        this.change(Change::Reload, window, cx);
        this
    }

    /// A memory being written or edited that has not been saved.
    pub(super) fn unsaved(&self, cx: &App) -> bool {
        let text = self.text.read(cx).value();
        match &self.editing {
            Some(entry) => text.as_ref() != entry.text.as_str(),
            None => {
                !text.trim().is_empty()
                    || !self.tags.read(cx).value().trim().is_empty()
                    || !self.capability.read(cx).value().trim().is_empty()
            }
        }
    }

    fn set_all_scopes(&mut self, all_scopes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.all_scopes == all_scopes || self.loading {
            return;
        }
        self.all_scopes = all_scopes;
        self.change(Change::Reload, window, cx);
    }

    fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let reset = matches!(&change, Change::Add { .. } | Change::Edit { .. });
        let added = matches!(&change, Change::Add { .. });
        let project = self.project.clone();
        let all_scopes = self.all_scopes;
        let remote = self.link.remote().cloned();
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { change.apply(remote, project, all_scopes) })
                .await;
            let _ = view.update_in(cx, |s, window, cx| {
                s.loading = false;
                match result {
                    Ok((host, entries)) => {
                        s.host = host;
                        if reset {
                            s.editing = None;
                            s.text
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            if added {
                                s.tags
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                s.capability
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                s.pin = false;
                            }
                        } else if let Some(editing) = &s.editing {
                            match entries.iter().find(|entry| entry.id == editing.id) {
                                Some(latest) if latest.seq != editing.seq => {
                                    if latest.text != editing.text {
                                        s.error = Some(format!(
                                            "This memory changed. Your draft is still here. Saved version: {}",
                                            latest.text
                                        ));
                                    }
                                    s.editing = Some(latest.clone());
                                }
                                None => s.error = Some("This memory was removed. Your draft is still here and can be copied before you cancel.".into()),
                                _ => {}
                            }
                        }
                        s.entries = entries;
                    }
                    Err(error) => s.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Library {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let project = self.project.file_name().map_or_else(
            || self.project.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let host_label = self
            .link
            .remote()
            .map_or_else(|| "this computer".to_owned(), |h| h.name.clone());
        let editing = self.editing.is_some();
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let scope_controls = row()
            .flex_wrap()
            .gap_2()
            .child(choice_button(
                p,
                "memory-view-project",
                "Current project",
                !self.all_scopes,
                !self.loading,
                cx.listener(|s, _, window, cx| s.set_all_scopes(false, window, cx)),
            ))
            .child(choice_button(
                p,
                "memory-view-all",
                "All scopes",
                self.all_scopes,
                !self.loading,
                cx.listener(|s, _, window, cx| s.set_all_scopes(true, window, cx)),
            ));
        let mut view = col()
            .gap_3()
            .child(
                row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(scope_controls)
                            .child(button(
                                p,
                                "memory-reload",
                                "Refresh",
                                false,
                                !self.loading,
                                cx.listener(|s, _, window, cx| {
                                    s.change(Change::Reload, window, cx)
                                }),
                            )),
                    ),
            )
            .child(small(
                p,
                if self.all_scopes {
                    format!("All global, host, and project memories on {host_label}")
                } else {
                    format!("{project} and shared memories on {host_label}")
                },
            ))
            .child(small(
                p,
                "Pin a note to make it eligible for new sessions. Agents can recall other saved memories as needed.",
            ))
            .child(div().mt_1().child(if editing {
                "Edit memory"
            } else {
                "Add memory"
            }))
            .child(Input::new(&self.text).disabled(self.loading));

        if !editing {
            let mut scope_row = row().flex_wrap().gap_2();
            for (index, option) in [
                MemoryScopeChoice::Project,
                MemoryScopeChoice::Global,
                MemoryScopeChoice::Host,
            ]
            .into_iter()
            .enumerate()
            {
                scope_row = scope_row.child(choice_button(
                    p,
                    ("memory-scope", index),
                    scope_choice_label(option),
                    self.scope == option,
                    !self.loading,
                    cx.listener(move |s, _, _, cx| {
                        s.scope = option;
                        cx.notify();
                    }),
                ));
            }
            let mut kind_row = row().flex_wrap().gap_2();
            for (index, option) in [Kind::Preference, Kind::Fact, Kind::RoutingPolicy]
                .into_iter()
                .enumerate()
            {
                kind_row = kind_row.child(choice_button(
                    p,
                    ("memory-kind", index),
                    kind_label(option),
                    self.kind == option,
                    !self.loading,
                    cx.listener(move |s, _, _, cx| {
                        s.kind = option;
                        cx.notify();
                    }),
                ));
            }
            let mut sensitivity_row = row().flex_wrap().gap_2();
            for (index, option) in [
                Sensitivity::Private,
                Sensitivity::Public,
                Sensitivity::LocalOnly,
            ]
            .into_iter()
            .enumerate()
            {
                sensitivity_row = sensitivity_row.child(choice_button(
                    p,
                    ("memory-sensitivity", index),
                    sensitivity_label(option),
                    self.sensitivity == option,
                    !self.loading,
                    cx.listener(move |s, _, _, cx| {
                        s.sensitivity = option;
                        cx.notify();
                    }),
                ));
            }
            let pin_toggle = row().flex_wrap().gap_2().child(choice_button(
                p,
                "memory-add-pin",
                if self.pin {
                    "Pinned for new sessions"
                } else {
                    "Pin for new sessions"
                },
                self.pin,
                !self.loading,
                cx.listener(|s, _, _, cx| {
                    s.pin = !s.pin;
                    cx.notify();
                }),
            ));
            view = view
                .child(super::layout::field(p, "Scope", scope_row))
                .child(super::layout::field(p, "Kind", kind_row))
                .child(super::layout::field(p, "Sensitivity", sensitivity_row))
                .child(super::layout::field(p, "Session start", pin_toggle))
                .child(super::layout::field(
                    p,
                    "Tags",
                    Input::new(&self.tags).disabled(self.loading),
                ))
                .child(super::layout::field(
                    p,
                    "Requires capability",
                    Input::new(&self.capability).disabled(self.loading),
                ));
        }

        view = view
            .child(
                row()
                    .gap_2()
                    .child(button(
                        p,
                        "memory-save",
                        if editing {
                            "Save changes"
                        } else {
                            "Save memory"
                        },
                        true,
                        !self.loading,
                        cx.listener(|s, _, window, cx| {
                            let text = s.text.read(cx).value().trim().to_owned();
                            if text.is_empty() {
                                s.error = Some("Enter a memory note to save.".into());
                                cx.notify();
                                return;
                            }
                            let change = match s.editing.clone() {
                                Some(previous) => Change::Edit { previous, text },
                                None => Change::Add {
                                    text,
                                    scope: s.scope,
                                    kind: s.kind,
                                    sensitivity: s.sensitivity,
                                    pin: s.pin,
                                    tags: parse_tags(&s.tags.read(cx).value()),
                                    applies_to_capability: ox_memory::normalize_capability(
                                        &s.capability.read(cx).value(),
                                    ),
                                },
                            };
                            s.change(change, window, cx);
                        }),
                    ))
                    .when(editing, |r| {
                        r.child(button(
                            p,
                            "memory-cancel",
                            "Cancel",
                            false,
                            !self.loading,
                            cx.listener(|s, _, window, cx| {
                                s.editing = None;
                                s.text
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .when_some(self.error.clone(), |view, error| {
                view.child(crate::kit::banner_tone_dismiss(
                    p,
                    "memory-error",
                    "memory-error-dismiss",
                    p.error,
                    error,
                    cx.listener(|s, _, _, cx| {
                        s.error = None;
                        cx.notify();
                    }),
                ))
            })
            .when(!self.entries.is_empty(), |view| {
                view.child(Input::new(&self.filter))
            });

        let mut matches = 0_usize;
        for entry in &self.entries {
            if !entry_matches_query(entry, &needle) {
                continue;
            }
            matches += 1;
            let remove_id = entry.id.clone();
            let reverify_id = entry.id.clone();
            let keep_id = entry.id.clone();
            let edit = entry.clone();
            let pin = entry.clone();
            let scope = match &entry.scope {
                Scope::Global => "All projects".to_owned(),
                Scope::Project(id) if self.all_scopes && !id.is_empty() => {
                    format!("Project · {id}")
                }
                Scope::Project(_) => "This project".to_owned(),
                Scope::Host(name) if self.all_scopes && !name.is_empty() => {
                    format!("Host · {name}")
                }
                Scope::Host(_) => "This host".to_owned(),
            };
            let kind = kind_label(entry.kind);
            let sensitivity = sensitivity_label(entry.sensitivity);
            let pinned = if entry.pin { " · Pinned" } else { "" };
            let tags_line =
                (!entry.tags.is_empty()).then(|| format!("Tags: {}", entry.tags.join(", ")));
            let capability_line = entry
                .applies_to_capability
                .as_deref()
                .map(|cap| format!("Requires capability: {cap}"));
            let verified_line = entry.verified_host.as_deref().map(|vhost| {
                if self.host == vhost {
                    "Verified on this computer".to_owned()
                } else {
                    format!("Verified on host {vhost}")
                }
            });
            let stale_reason = entry.stale_reason.clone();
            let is_stale = stale_reason.is_some();
            let source = if self.host == entry.source_host {
                "Last saved on this computer".into()
            } else {
                format!("Last saved on host {}", entry.source_host)
            };
            view = view.child(
                col()
                    .p_3()
                    .gap_1()
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(if is_stale { p.warning } else { p.line }))
                    .child(
                        row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(entry.text.clone()))
                            .when(is_stale, |r| {
                                r.child(crate::kit::status_badge(p, p.warning, "STALE"))
                            }),
                    )
                    .when_some(stale_reason, |card, reason| {
                        card.child(small(p, format!("Stale: {reason}")).text_color(rgb(p.warning)))
                    })
                    .child(small(
                        p,
                        format!("{scope} · {kind} · {sensitivity}{pinned}"),
                    ))
                    .when_some(capability_line, |card, line| card.child(small(p, line)))
                    .when_some(verified_line, |card, line| card.child(small(p, line)))
                    .when_some(tags_line, |card, tags_line| card.child(small(p, tags_line)))
                    .child(small(p, source))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .when(is_stale, |actions| {
                                actions
                                    .child(button(
                                        p,
                                        ("memory-reverify", matches),
                                        "Reverify",
                                        false,
                                        !self.loading,
                                        cx.listener(move |s, _, window, cx| {
                                            s.change(
                                                Change::Reverify(reverify_id.clone()),
                                                window,
                                                cx,
                                            )
                                        }),
                                    ))
                                    .child(button(
                                        p,
                                        ("memory-keep", matches),
                                        "Keep",
                                        false,
                                        !self.loading,
                                        cx.listener(move |s, _, window, cx| {
                                            s.change(Change::Keep(keep_id.clone()), window, cx)
                                        }),
                                    ))
                            })
                            .child(button(
                                p,
                                ("memory-edit", matches),
                                if is_stale { "Update" } else { "Edit" },
                                false,
                                !self.loading,
                                cx.listener(move |s, _, window, cx| {
                                    s.editing = Some(edit.clone());
                                    s.text.update(cx, |input, cx| {
                                        input.set_value(edit.text.clone(), window, cx);
                                        input.focus_handle(cx).focus(window, cx);
                                    });
                                    cx.notify();
                                }),
                            ))
                            .child(button(
                                p,
                                ("memory-pin", matches),
                                if entry.pin { "Unpin" } else { "Pin" },
                                false,
                                !self.loading,
                                cx.listener(move |s, _, window, cx| {
                                    s.change(Change::Pin(pin.clone()), window, cx)
                                }),
                            ))
                            .child(danger_button(
                                p,
                                ("memory-forget", matches),
                                "Forget",
                                !self.loading,
                                cx.listener(move |s, _, window, cx| {
                                    s.change(Change::Forget(remove_id.clone()), window, cx);
                                }),
                            )),
                    ),
            );
        }
        if self.loading && self.entries.is_empty() {
            view = view.child(small(p, "Loading memory…"));
        } else if matches == 0 && self.error.is_none() {
            view = view.child(small(
                p,
                if needle.is_empty() {
                    if self.all_scopes {
                        "No saved memories on this host yet."
                    } else {
                        "No saved memories for this project yet."
                    }
                } else {
                    "No matching memories."
                },
            ));
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn parse_tags_trims_skips_empties_and_deduplicates() {
        assert_eq!(
            parse_tags(" banking, , sandbox , banking, ci "),
            vec!["banking", "sandbox", "ci"]
        );
        assert!(parse_tags(" , , ").is_empty());
    }

    #[::core::prelude::v1::test]
    fn filter_matches_text_tags_kind_and_scope() {
        let entry = MemoryEntry {
            id: "mem-1".into(),
            scope: Scope::Global,
            kind: Kind::RoutingPolicy,
            sensitivity: Sensitivity::LocalOnly,
            text: "Use Claude subscription for banking work.".into(),
            tags: vec!["finance".into(), "policy".into()],
            pin: true,
            created_at_ms: 1,
            updated_at_ms: 2,
            source_host: "host-a".into(),
            seq: 1,
            deleted: false,
            ..Default::default()
        };
        assert!(entry_matches_query(&entry, ""));
        assert!(entry_matches_query(&entry, "banking"));
        assert!(entry_matches_query(&entry, "finance"));
        assert!(entry_matches_query(&entry, "routing policy"));
        assert!(entry_matches_query(&entry, "local only"));
        assert!(entry_matches_query(&entry, "global"));
        assert!(!entry_matches_query(&entry, "unrelated"));
    }
}
