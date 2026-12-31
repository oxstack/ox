//! Pure builders and validators for manual routine event emission and GitHub webhook setup.
use ox_desk_core::{
    host_protocol::Project,
    routines::{self, RoutineRequest},
};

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
    let fallback_id = format!("manual-{}", uuid::Uuid::new_v4());
    routines::manual_event(source, name, event_id, &fallback_id, project, payload_raw)
}

pub(crate) fn build_github_webhook_configure(
    project: Option<&str>,
    repository: &str,
    secret: &str,
) -> Result<RoutineRequest, String> {
    routines::github_webhook_configure(project, repository, secret)
}

pub(crate) fn build_github_webhook_disable(
    project: Option<&str>,
) -> Result<RoutineRequest, String> {
    routines::github_webhook_disable(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::routines::{GithubWebhookRequest, GithubWebhookSecret};
    use serde_json::json;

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
            repo_actions: Vec::new(),
            worktree_hooks: None,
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
