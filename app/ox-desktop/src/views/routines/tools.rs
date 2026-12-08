//! Manual routine event emission and GitHub webhook configuration forms.
use super::{Library, ResultKind, label};
use crate::{
    appearance::{Palette, Step},
    kit::{button, choice_button, col, danger_button, field, input, row, small},
};
use gpui::{prelude::*, *};
use gpui_component::input::{InputState, Textarea, TextareaState};
use ox_desk_core::{
    host_protocol::Project,
    routines::{GithubWebhookRequest, GithubWebhookSecret, RoutineEvent, RoutineRequest},
};
use serde_json::{Value, json};

pub(super) struct EmitForm {
    pub(super) source: Entity<InputState>,
    pub(super) name: Entity<InputState>,
    pub(super) event_id: Entity<InputState>,
    pub(super) project: Option<String>,
    pub(super) payload: Entity<TextareaState>,
}

pub(super) struct WebhookForm {
    pub(super) project: Option<String>,
    pub(super) repository: Entity<InputState>,
    pub(super) secret: Entity<InputState>,
}

pub(super) fn github_repo_seed(project: &Project) -> String {
    project
        .repository
        .as_deref()
        .and_then(|repo| repo.strip_prefix("github.com/"))
        .unwrap_or("")
        .to_owned()
}

pub(super) fn build_emit_request(
    source: &str,
    name: &str,
    event_id: &str,
    project: Option<String>,
    payload_raw: &str,
) -> Result<RoutineRequest, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("Enter an event source.".into());
    }
    if source == "github" {
        return Err("GitHub events require a verified workspace webhook delivery.".into());
    }
    if source == "ox.worker" {
        return Err("OX publishes worker events from its own worker ledger.".into());
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter an event name.".into());
    }
    let id = event_id.trim();
    let id = if id.is_empty() {
        format!("manual-{}", uuid::Uuid::new_v4())
    } else {
        id.to_owned()
    };
    let payload_trimmed = payload_raw.trim();
    let payload: Value = if payload_trimmed.is_empty() {
        json!({})
    } else {
        serde_json::from_str(payload_trimmed)
            .map_err(|_| "Payload must be valid JSON.".to_owned())?
    };
    Ok(RoutineRequest::Emit {
        event: RoutineEvent {
            source: source.to_owned(),
            name: name.to_owned(),
            id,
            project,
            payload,
        },
    })
}

pub(super) fn build_github_webhook_configure(
    project: Option<&str>,
    repository: &str,
    secret: &str,
) -> Result<RoutineRequest, String> {
    let project = project
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Choose a registered project for the GitHub webhook.".to_owned())?;
    let repository = repository.trim();
    let Some((owner, repo)) = repository.split_once('/') else {
        return Err("Enter the GitHub repository as OWNER/REPO.".into());
    };
    if ![owner, repo].into_iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    }) {
        return Err("Enter the GitHub repository as OWNER/REPO.".into());
    }
    if secret.is_empty() {
        return Err("Enter the webhook signing secret.".into());
    }
    Ok(RoutineRequest::GithubWebhook {
        request: GithubWebhookRequest::Configure {
            project: project.to_owned(),
            repository: repository.to_owned(),
            secret: GithubWebhookSecret(secret.to_owned()),
        },
    })
}

pub(super) fn build_github_webhook_disable(
    project: Option<&str>,
) -> Result<RoutineRequest, String> {
    let project = project
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Choose a registered project to disable its GitHub webhook.".to_owned())?;
    Ok(RoutineRequest::GithubWebhook {
        request: GithubWebhookRequest::Disable {
            project: project.to_owned(),
        },
    })
}

impl EmitForm {
    pub(super) fn new(project: Option<String>, w: &mut Window, cx: &mut App) -> Self {
        let payload = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(3, 8)
                .placeholder(r#"{"severity":"high"}"#)
        });
        let source = field("", "workspace-monitor", false, w, cx);
        source.read(cx).focus_handle(cx).focus(w, cx);
        Self {
            source,
            name: field("", "memory.high", false, w, cx),
            event_id: field("", "Auto-generated if blank", false, w, cx),
            project,
            payload,
        }
    }
}

impl WebhookForm {
    pub(super) fn new(project: Option<&Project>, w: &mut Window, cx: &mut App) -> Self {
        let repo_seed = project.map(github_repo_seed).unwrap_or_default();
        let repository = field(&repo_seed, "OWNER/REPO", false, w, cx);
        let secret = field("", "GitHub webhook signing secret", true, w, cx);
        repository.read(cx).focus_handle(cx).focus(w, cx);
        Self {
            project: project.map(|p| p.id.clone()),
            repository,
            secret,
        }
    }
}

impl Library {
    pub(super) fn open_emit_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.notice = None;
        self.draft = None;
        self.webhook_form = None;
        let project = self.target.project.as_ref().map(|p| p.id.clone());
        self.emit_form = Some(EmitForm::new(project, w, cx));
        cx.notify();
    }

    pub(super) fn open_webhook_form(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.notice = None;
        self.draft = None;
        self.emit_form = None;
        let project = self
            .target
            .project
            .as_ref()
            .or_else(|| self.target.projects.first());
        self.webhook_form = Some(WebhookForm::new(project, w, cx));
        cx.notify();
    }

    pub(super) fn submit_emit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.emit_form else { return };
        let source = form.source.read(cx).value().to_string();
        let name = form.name.read(cx).value().to_string();
        let event_id = form.event_id.read(cx).value().to_string();
        let project = form.project.clone();
        let payload = form.payload.read(cx).value().to_string();
        match build_emit_request(&source, &name, &event_id, project, &payload) {
            Ok(request) => self.request(request, ResultKind::Emit, w, cx),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn submit_webhook_configure(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.webhook_form else {
            return;
        };
        let project = form.project.clone();
        let repository = form.repository.read(cx).value().to_string();
        let secret = form.secret.read(cx).value().to_string();
        match build_github_webhook_configure(project.as_deref(), &repository, &secret) {
            Ok(request) => self.request(
                request,
                ResultKind::Webhook("GitHub webhook configured on the owning host."),
                w,
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn submit_webhook_disable(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.webhook_form else {
            return;
        };
        let project = form.project.clone();
        match build_github_webhook_disable(project.as_deref()) {
            Ok(request) => self.request(
                request,
                ResultKind::Webhook("GitHub webhook disabled for this project."),
                w,
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn render_emit_panel(
        &self,
        form: &EmitForm,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut scope_chips = row().flex_wrap().gap_1().child(choice_button(
            p,
            "emit-project-none",
            "Host-wide",
            form.project.is_none(),
            !self.busy,
            cx.listener(|s, _, _, cx| {
                if let Some(form) = &mut s.emit_form {
                    form.project = None;
                    cx.notify();
                }
            }),
        ));
        for (index, project) in self.target.projects.iter().enumerate() {
            let id = project.id.clone();
            let chosen = form.project.as_deref() == Some(id.as_str());
            scope_chips = scope_chips.child(choice_button(
                p,
                ("emit-project", index),
                project.name.clone(),
                chosen,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    if let Some(form) = &mut s.emit_form {
                        form.project = Some(id.clone());
                        cx.notify();
                    }
                }),
            ));
        }
        col()
            .id("routine-emit-panel")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(div().text_size(p.text(Step::Title)).child("Emit routine event"))
                    .child(button(
                        p,
                        "emit-close",
                        "Close",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.emit_form = None;
                            s.error = None;
                            cx.notify();
                        }),
                    )),
            )
            .child(small(
                p,
                "Publish a custom event to trigger any matching event-subscribed routines on this host.",
            ))
            .child(label(p, "Project scope", scope_chips))
            .child(label(p, "Event source", input(&form.source)))
            .child(label(p, "Event name", input(&form.name)))
            .child(label(p, "Event ID (optional)", input(&form.event_id)))
            .child(label(p, "JSON payload (optional)", Textarea::new(&form.payload)))
            .child(
                row()
                    .gap_2()
                    .pt_2()
                    .child(button(
                        p,
                        "emit-submit",
                        if self.busy { "Emitting…" } else { "Emit event" },
                        true,
                        !self.busy && self.owner_online,
                        cx.listener(|s, _, w, cx| s.submit_emit(w, cx)),
                    ))
                    .child(button(
                        p,
                        "emit-cancel",
                        "Cancel",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.emit_form = None;
                            s.error = None;
                            cx.notify();
                        }),
                    )),
            )
    }

    pub(super) fn render_webhook_panel(
        &self,
        form: &WebhookForm,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut project_chips = row().flex_wrap().gap_1();
        for (index, project) in self.target.projects.iter().enumerate() {
            let id = project.id.clone();
            let repo_seed = github_repo_seed(project);
            let chosen = form.project.as_deref() == Some(id.as_str());
            project_chips = project_chips.child(choice_button(
                p,
                ("webhook-project", index),
                project.name.clone(),
                chosen,
                !self.busy,
                cx.listener(move |s, _, w, cx| {
                    if let Some(form) = &mut s.webhook_form {
                        form.project = Some(id.clone());
                        if !repo_seed.is_empty() {
                            form.repository
                                .update(cx, |input, cx| input.set_value(repo_seed.clone(), w, cx));
                        }
                        cx.notify();
                    }
                }),
            ));
        }
        let has_projects = !self.target.projects.is_empty();
        col()
            .id("routine-webhook-panel")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(div().text_size(p.text(Step::Title)).child("GitHub webhook"))
                    .child(button(
                        p,
                        "webhook-close",
                        "Close",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.webhook_form = None;
                            s.error = None;
                            cx.notify();
                        }),
                    )),
            )
            .child(small(
                p,
                "Bind a registered workspace to a GitHub repository and signing secret on the owning host.",
            ))
            .when(!has_projects, |view| {
                view.child(small(
                    p,
                    "Register a project on this host before configuring a GitHub webhook.",
                ))
            })
            .when(has_projects, |view| {
                view.child(label(p, "Registered project", project_chips))
                    .child(label(p, "GitHub repository (OWNER/REPO)", input(&form.repository)))
                    .child(label(p, "Signing secret", input(&form.secret)))
                    .child(
                        row()
                            .flex_wrap()
                            .gap_2()
                            .pt_2()
                            .child(button(
                                p,
                                "webhook-save",
                                if self.busy { "Saving…" } else { "Save webhook" },
                                true,
                                !self.busy && self.owner_online,
                                cx.listener(|s, _, w, cx| s.submit_webhook_configure(w, cx)),
                            ))
                            .child(danger_button(
                                p,
                                "webhook-disable",
                                "Disable webhook",
                                !self.busy && self.owner_online && form.project.is_some(),
                                cx.listener(|s, _, w, cx| s.submit_webhook_disable(w, cx)),
                            ))
                            .child(button(
                                p,
                                "webhook-cancel",
                                "Cancel",
                                false,
                                !self.busy,
                                cx.listener(|s, _, _, cx| {
                                    s.webhook_form = None;
                                    s.error = None;
                                    cx.notify();
                                }),
                            )),
                    )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn emit_request_validates_source_name_and_json_payload() {
        let req = build_emit_request(
            " workspace-monitor ",
            " memory.high ",
            "",
            Some("proj-1".into()),
            r#"{"used_mib": 4096}"#,
        )
        .unwrap();
        match req {
            RoutineRequest::Emit { event } => {
                assert_eq!(event.source, "workspace-monitor");
                assert_eq!(event.name, "memory.high");
                assert!(event.id.starts_with("manual-"));
                assert_eq!(event.project.as_deref(), Some("proj-1"));
                assert_eq!(event.payload, json!({"used_mib": 4096}));
            }
            other => panic!("unexpected request: {other:?}"),
        }

        let blank_payload = build_emit_request("ci", "done", "evt-1", None, "  ").unwrap();
        match blank_payload {
            RoutineRequest::Emit { event } => {
                assert_eq!(event.id, "evt-1");
                assert_eq!(event.payload, json!({}));
            }
            other => panic!("unexpected request: {other:?}"),
        }

        assert!(build_emit_request("", "done", "", None, "").is_err());
        assert!(build_emit_request("github", "check_run", "", None, "").is_err());
        assert!(build_emit_request("ox.worker", "done", "", None, "").is_err());
        assert!(build_emit_request("ci", "", "", None, "").is_err());
        assert!(build_emit_request("ci", "done", "", None, "{bad").is_err());
    }

    #[::core::prelude::v1::test]
    fn github_webhook_requests_validate_project_repo_and_secret() {
        let req =
            build_github_webhook_configure(Some("proj-1"), "oxstack/ox", "top-secret").unwrap();
        assert_eq!(
            req,
            RoutineRequest::GithubWebhook {
                request: GithubWebhookRequest::Configure {
                    project: "proj-1".into(),
                    repository: "oxstack/ox".into(),
                    secret: GithubWebhookSecret("top-secret".into()),
                }
            }
        );
        assert!(build_github_webhook_configure(None, "oxstack/ox", "s").is_err());
        assert!(build_github_webhook_configure(Some("proj-1"), "invalid", "s").is_err());
        assert!(build_github_webhook_configure(Some("proj-1"), "owner/bad repo", "s").is_err());
        assert!(build_github_webhook_configure(Some("proj-1"), "oxstack/ox", "").is_err());

        let disable = build_github_webhook_disable(Some("proj-1")).unwrap();
        assert_eq!(
            disable,
            RoutineRequest::GithubWebhook {
                request: GithubWebhookRequest::Disable {
                    project: "proj-1".into(),
                }
            }
        );
        assert!(build_github_webhook_disable(None).is_err());
    }
}
