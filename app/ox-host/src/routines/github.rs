//! The routine owner authenticates GitHub events and maps them to a registered project.

use ox_desk_core::{
    routines::{GithubDelivery, GithubWebhookRequest, GithubWebhookSecret, RoutineEvent},
    state_file::update_preference_at,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs::File, io, path::Path};

#[derive(Serialize, Deserialize)]
struct Webhook {
    repository: String,
    secret: GithubWebhookSecret,
}

type Webhooks = BTreeMap<String, Webhook>;

const EVENT_NAMES: &[&str] = &[
    "pull_request",
    "pull_request_review",
    "pull_request_review_thread",
    "issue_comment",
    "check_run",
    "workflow_run",
    "merge_group",
];

pub(crate) fn apply(
    state: &Path,
    request: GithubWebhookRequest,
) -> Result<Option<RoutineEvent>, String> {
    let path = state.join("routine-github-webhooks.json");
    match request {
        GithubWebhookRequest::Configure {
            project,
            repository,
            secret,
        } => {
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
            if secret.0.is_empty() {
                return Err("A signing secret is required for the workspace webhook.".into());
            }
            registered_project(state, &project, &repository)?;
            update_preference_at(&path, Webhooks::new, |mut current| {
                current.insert(project, Webhook { repository, secret });
                current
            })
            .map_err(|error| format!("Could not save the workspace webhook: {error}"))?;
            Ok(None)
        }
        GithubWebhookRequest::Disable { project } => {
            update_preference_at(&path, Webhooks::new, |mut current| {
                current.remove(&project);
                current
            })
            .map_err(|error| format!("Could not disable the workspace webhook: {error}"))?;
            Ok(None)
        }
        GithubWebhookRequest::Delivery { project, delivery } => {
            let current = match File::open(path) {
                Ok(file) => serde_json::from_reader::<_, Webhooks>(io::BufReader::new(file))
                    .map_err(|_| "Could not read the workspace webhook settings.")?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => Webhooks::new(),
                Err(_) => return Err("Could not read the workspace webhook settings.".into()),
            };
            let config = current
                .get(&project)
                .ok_or("GitHub webhooks are disabled for this workspace.")?;
            registered_project(state, &project, &config.repository)?;
            config.event(project, delivery)
        }
    }
}

fn registered_project(state: &Path, project: &str, repository: &str) -> Result<(), String> {
    let project = crate::projects::read(state)
        .map_err(|_| "Could not read the registered workspaces.")?
        .into_iter()
        .find(|candidate| candidate.id == project)
        .ok_or("The webhook's workspace is no longer registered.")?;
    if let Some(registered) = project.repository
        && !registered.eq_ignore_ascii_case(&format!("github.com/{repository}"))
    {
        return Err(
            "The webhook repository does not match the registered workspace repository.".into(),
        );
    }
    Ok(())
}

impl Webhook {
    fn event(
        &self,
        project: String,
        delivery: GithubDelivery,
    ) -> Result<Option<RoutineEvent>, String> {
        if delivery.body.len() > 1024 * 1024 {
            return Err("The GitHub delivery exceeds 1 MiB.".into());
        }
        let mut tag = [0; 32];
        delivery
            .signature
            .strip_prefix("sha256=")
            .and_then(|value| hex::decode_to_slice(value, &mut tag).ok())
            .ok_or("Invalid GitHub signature.")?;
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, self.secret.0.as_bytes());
        ring::hmac::verify(&key, delivery.body.as_bytes(), &tag)
            .map_err(|_| "Invalid GitHub signature.")?;

        let payload: Value =
            serde_json::from_str(&delivery.body).map_err(|_| "Invalid GitHub delivery JSON.")?;
        if !payload["repository"]["full_name"]
            .as_str()
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&self.repository))
        {
            return Err("The GitHub delivery is for another repository.".into());
        }
        if !EVENT_NAMES.contains(&delivery.name.as_str())
            || (delivery.name == "issue_comment" && payload["issue"]["pull_request"].is_null())
        {
            return Ok(None);
        }
        if delivery.id.is_empty() {
            return Err("Invalid GitHub delivery ID.".into());
        }
        Ok(Some(RoutineEvent {
            source: "github".into(),
            name: delivery.name,
            id: format!("{}:{}", self.repository.to_ascii_lowercase(), delivery.id),
            project: Some(project),
            payload,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_configure_an_existing_nonempty_secret() {
        let state = tempfile::tempdir().unwrap();
        std::fs::write(
            state.path().join("projects.json"),
            serde_json::to_vec(&[state.path()]).unwrap(),
        )
        .unwrap();
        let project = crate::projects::read(state.path()).unwrap().remove(0);
        let request = |secret: &str| GithubWebhookRequest::Configure {
            project: project.id.clone(),
            repository: "oxstack/ox".into(),
            secret: GithubWebhookSecret(secret.into()),
        };
        assert!(apply(state.path(), request("")).is_err());
        assert_eq!(apply(state.path(), request("øx")), Ok(None));
    }

    #[test]
    fn delivery_requires_the_workspace_secret_and_repository() {
        let secret = "fixture-secret-for-workspace-verification";
        let config = Webhook {
            repository: "oxstack/ox".into(),
            secret: GithubWebhookSecret(secret.into()),
        };
        let body = r#"{"repository":{"full_name":"oxstack/ox"}}"#;
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let delivery = |body: &str| GithubDelivery {
            signature: format!(
                "sha256={}",
                hex::encode(ring::hmac::sign(&key, body.as_bytes()))
            ),
            name: "pull_request".into(),
            id: "delivery-1".into(),
            body: body.into(),
        };
        let event = config
            .event("project-a".into(), delivery(body))
            .unwrap()
            .unwrap();
        assert_eq!(event.project.as_deref(), Some("project-a"));
        assert_eq!(event.id, "oxstack/ox:delivery-1");

        let mut invalid = delivery(body);
        invalid.body.push(' ');
        assert_eq!(
            config.event("project-a".into(), invalid),
            Err("Invalid GitHub signature.".into())
        );

        let other = delivery(r#"{"repository":{"full_name":"other/repo"}}"#);
        assert_eq!(
            config.event("project-a".into(), other),
            Err("The GitHub delivery is for another repository.".into())
        );
    }
}
