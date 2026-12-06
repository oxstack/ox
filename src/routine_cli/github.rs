//! Translate signed GitHub webhook deliveries into local routine events.

use crate::provider::RelayError;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::net::TcpListener;

const EVENTS: &[&str] = &[
    "pull_request",
    "pull_request_review",
    "pull_request_review_thread",
    "issue_comment",
    "check_run",
    "workflow_run",
    "merge_group",
];

struct Receiver {
    project: String,
    repository: String,
    key: ring::hmac::Key,
}

pub(super) async fn serve(command: &[&str]) -> Result<u8, RelayError> {
    let [_, project, repository, port] = command else {
        return Err("Usage: ox routine github-webhook PROJECT OWNER/REPO PORT".into());
    };
    let secret_file = std::env::var_os("OX_GITHUB_WEBHOOK_SECRET_FILE")
        .ok_or("Set OX_GITHUB_WEBHOOK_SECRET_FILE to a file holding the GitHub webhook secret.")?;
    let secret = std::fs::read_to_string(secret_file)?;
    let secret = secret.trim_end_matches(['\r', '\n']);
    if secret.is_empty() {
        return Err("The webhook secret is empty.".into());
    }
    let port: u16 = port.parse()?;
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let receiver = Arc::new(Receiver {
        project: (*project).to_owned(),
        repository: (*repository).to_owned(),
        key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes()),
    });
    eprintln!(
        "GitHub webhook listening at http://{}/github",
        listener.local_addr()?
    );
    loop {
        let (stream, _) = listener.accept().await?;
        let receiver = Arc::clone(&receiver);
        tokio::spawn(async move {
            let service = service_fn(move |request| {
                let receiver = Arc::clone(&receiver);
                async move {
                    let status = receive(request, &receiver).await;
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(status)
                            .body(Full::new(Bytes::new()))
                            .expect("valid HTTP status"),
                    )
                }
            });
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

async fn receive(request: Request<Incoming>, receiver: &Receiver) -> StatusCode {
    if request.uri().path() != "/github" {
        return StatusCode::NOT_FOUND;
    }
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let (parts, body) = request.into_parts();
    let header = |name| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let Some(signature) = header("x-hub-signature-256") else {
        return StatusCode::UNAUTHORIZED;
    };
    let Ok(Ok(body)) = tokio::time::timeout(
        Duration::from_secs(10),
        Limited::new(body, 1024 * 1024).collect(),
    )
    .await
    else {
        return StatusCode::BAD_REQUEST;
    };
    let event = match receiver.event(
        signature,
        header("x-github-event").unwrap_or_default(),
        header("x-github-delivery").unwrap_or_default(),
        &body.to_bytes(),
    ) {
        Ok(Some(event)) => event,
        Ok(None) => return StatusCode::NO_CONTENT,
        Err(status) => return status,
    };
    let result = tokio::task::spawn_blocking(move || -> Result<_, RelayError> {
        let mut connection = crate::ps::Host::connect()?.ok_or("OX host is not running.")?;
        connection.routine(None, json!({"op": "emit", "event": event}))
    })
    .await;
    match result {
        Ok(Ok(response)) if response["error"].is_null() => StatusCode::ACCEPTED,
        Ok(Ok(response)) => {
            eprintln!("OX rejected GitHub delivery: {}", response["error"]);
            StatusCode::SERVICE_UNAVAILABLE
        }
        Ok(Err(error)) => {
            eprintln!("Could not publish GitHub delivery: {error}");
            StatusCode::SERVICE_UNAVAILABLE
        }
        Err(error) => {
            eprintln!("GitHub delivery task failed: {error}");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

impl Receiver {
    fn event(
        &self,
        signature: &str,
        name: &str,
        delivery: &str,
        body: &[u8],
    ) -> Result<Option<Value>, StatusCode> {
        let mut tag = [0; 32];
        signature
            .strip_prefix("sha256=")
            .and_then(|value| hex::decode_to_slice(value, &mut tag).ok())
            .ok_or(StatusCode::UNAUTHORIZED)?;
        ring::hmac::verify(&self.key, body, &tag).map_err(|_| StatusCode::UNAUTHORIZED)?;

        let payload: Value = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !payload["repository"]["full_name"]
            .as_str()
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&self.repository))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if !EVENTS.contains(&name)
            || (name == "issue_comment" && payload["issue"]["pull_request"].is_null())
        {
            return Ok(None);
        }
        if delivery.is_empty() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Some(json!({
            "source": "github",
            "name": name,
            "id": format!("{}:{delivery}", self.repository.to_ascii_lowercase()),
            "project": self.project,
            "payload": payload
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_and_routes_only_deliveries_for_the_configured_repository() {
        let receiver = Receiver {
            project: "project-id".into(),
            repository: "oxstack/ox".into(),
            key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"fixture"),
        };
        let body = br#"{"repository":{"full_name":"oxstack/ox"},"issue":{"pull_request":{}}}"#;
        let signature = |body| {
            format!(
                "sha256={}",
                hex::encode(ring::hmac::sign(&receiver.key, body))
            )
        };
        let signed = signature(body);
        let event = receiver
            .event(&signed, "issue_comment", "delivery-id", body)
            .unwrap()
            .unwrap();
        assert_eq!(event["project"], "project-id");
        assert_eq!(event["id"], "oxstack/ox:delivery-id");
        assert_eq!(event["name"], "issue_comment");
        assert_eq!(
            receiver.event(&signed, "ping", "delivery-id", body),
            Ok(None)
        );
        assert_eq!(
            receiver.event(&signed, "issue_comment", "delivery-id", b"{}"),
            Err(StatusCode::UNAUTHORIZED)
        );
        let other = br#"{"repository":{"full_name":"other/repo"}}"#;
        assert_eq!(
            receiver.event(&signature(other), "pull_request", "other", other),
            Err(StatusCode::FORBIDDEN)
        );
    }
}
