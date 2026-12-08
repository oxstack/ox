//! Pure builders and validators for manual routine event emission and GitHub webhook setup.
use ox_desk_core::{
    host_protocol::Project,
    routines::{GithubWebhookRequest, GithubWebhookSecret, RoutineEvent, RoutineRequest},
};
use serde_json::{Value, json};

pub(crate) fn github_repo_seed(project: &Project) -> String {
    project
        .repository
        .as_deref()
        .and_then(|repo| repo.strip_prefix("github.com/"))
        .unwrap_or("")
        .to_owned()
}

pub(crate) fn build_emit_request(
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

pub(crate) fn build_github_webhook_configure(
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

pub(crate) fn build_github_webhook_disable(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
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

    #[test]
    fn github_webhook_requests_and_repo_seed_validate_inputs() {
        let project = Project {
            id: "proj-1".into(),
            name: "OX".into(),
            repository: Some("github.com/oxstack/ox".into()),
            repository_id: None,
            folders: Vec::new(),
            pinned_at: None,
            workers: None,
            yolo_grant_folders: Vec::new(),
            new_session: None,
        };
        assert_eq!(github_repo_seed(&project), "oxstack/ox");

        let req =
            build_github_webhook_configure(Some(&project.id), "oxstack/ox", "top-secret").unwrap();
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
