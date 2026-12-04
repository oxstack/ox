use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

fn credential() -> String {
    URL_SAFE_NO_PAD.encode([7u8; 32])
}

fn installation() -> Installation {
    Installation::new(
        InstallationId::new("installation-fixture").unwrap(),
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
    )
}

fn event() -> EventRef {
    EventRef::new("event-reference-0123456789").unwrap()
}

fn session_installation() -> InstallationId {
    InstallationId::new(&URL_SAFE_NO_PAD.encode([9u8; 32])).unwrap()
}

fn session_reference() -> SessionRef {
    SessionRef::new(&format!("s1_{}", URL_SAFE_NO_PAD.encode([8u8; 32]))).unwrap()
}

fn session_notification(kind: SessionKind) -> SessionNotification {
    SessionNotification::new(
        session_installation(),
        session_reference(),
        unix_ms() + 60_000,
        kind,
        7,
    )
    .unwrap()
}

fn client_with(origin: &str, http: reqwest::Client) -> Client {
    let config = Config::new(origin, &credential()).unwrap();
    let authorization = HeaderValue::from_str(&format!("Bearer {}", credential())).unwrap();
    Client::with_http(config, Some(authorization), http)
}

#[test]
fn origin_is_a_canonical_https_origin_only() {
    for origin in [
        "https://relay.example",
        "https://relay.example:8443",
        "https://127.0.0.1:9000",
    ] {
        assert_eq!(
            canonical_origin(origin).as_deref(),
            Some(origin),
            "{origin}"
        );
    }
    for origin in [
        "",
        "relay.example",
        "http://relay.example",
        "https://relay.example/",
        "https://relay.example/v1",
        "https://relay.example?query=1",
        "https://relay.example#fragment",
        "https://user@relay.example",
        "https://user:password@relay.example",
        "https://relay.example:443",
        "HTTPS://relay.example",
        "https://Relay.Example",
        "https://relay.example//",
    ] {
        assert_eq!(canonical_origin(origin), None, "{origin}");
    }
}

#[test]
fn credential_is_exactly_32_canonical_base64url_bytes() {
    let good = credential();
    assert_eq!(good.len(), 43);
    assert!(Credential::parse(&good).is_some());
    assert!(Credential::parse(&"A".repeat(43)).is_some());

    assert!(Credential::parse(&good[..42]).is_none());
    assert!(Credential::parse(&format!("{good}A")).is_none());
    assert!(Credential::parse("").is_none());
    for byte in ['+', '/', '='] {
        let mut tweaked = good.clone();
        tweaked.replace_range(42..43, &byte.to_string());
        assert!(Credential::parse(&tweaked).is_none(), "{byte}");
    }
    // The last character carries two unused bits; `c` is canonical for these
    // bytes and `d` decodes to the same 32 bytes without being canonical.
    let mut noncanonical = good.clone();
    noncanonical.replace_range(42..43, "d");
    assert!(Credential::parse(&noncanonical).is_none());
}

#[test]
fn config_requires_both_explicit_inputs() {
    assert!(Config::new("https://relay.example", &credential()).is_ok());
    assert_eq!(
        Config::new("http://relay.example", &credential()).unwrap_err(),
        ConfigError::Origin
    );
    assert_eq!(
        Config::new("https://relay.example", "short").unwrap_err(),
        ConfigError::Credential
    );
    let config = Config::new("https://relay.example", &credential()).unwrap();
    assert_eq!(
        config
            .clone()
            .with_max_notification_lifetime(Duration::ZERO)
            .unwrap_err(),
        ConfigError::NotificationLifetime
    );
    assert_eq!(
        config
            .clone()
            .with_max_notification_lifetime(Duration::from_millis(999))
            .unwrap_err(),
        ConfigError::NotificationLifetime
    );
    assert!(
        config
            .clone()
            .with_max_notification_lifetime(Duration::from_secs(1))
            .is_ok()
    );
    assert_eq!(
        config
            .clone()
            .with_max_notification_lifetime(Duration::from_secs(24 * 60 * 60 + 1))
            .unwrap_err(),
        ConfigError::NotificationLifetime
    );
    assert!(
        config
            .with_max_notification_lifetime(Duration::from_secs(90))
            .is_ok()
    );
}

#[test]
fn request_values_are_bounded_and_printable() {
    assert!(InstallationId::new("a").is_ok());
    assert!(InstallationId::new(&"a".repeat(128)).is_ok());
    assert!(InstallationId::new(&"a".repeat(129)).is_err());
    for value in ["", "a b", "a\u{7}", "é"] {
        assert_eq!(
            InstallationId::new(value).unwrap_err(),
            Invalid::InstallationId
        );
    }

    assert!(RoutingToken::new("abcdefgh").is_ok());
    assert!(RoutingToken::new(&"a".repeat(4096)).is_ok());
    assert!(RoutingToken::new("abcdefg").is_err());
    assert!(RoutingToken::new(&"a".repeat(4097)).is_err());
    assert!(RoutingToken::new("abcdefg\t").is_err());

    assert!(EventRef::new("abcdefghijklmnop").is_ok());
    assert!(EventRef::new(&"a".repeat(128)).is_ok());
    assert!(EventRef::new("abcdefghijklmno").is_err());
    assert!(EventRef::new(&"a".repeat(129)).is_err());
    for value in ["abcdefghijklmnop.", "abcdefghijklmno ", "abcdefghijklmnop+"] {
        assert_eq!(EventRef::new(value).unwrap_err(), Invalid::EventRef);
    }

    assert!(Notification::new(InstallationId::new("a").unwrap(), event(), 1).is_ok());
    assert_eq!(
        Notification::new(InstallationId::new("a").unwrap(), event(), 0).unwrap_err(),
        Invalid::ExpiresAt
    );
    assert_eq!(
        Notification::new(InstallationId::new("a").unwrap(), event(), -1).unwrap_err(),
        Invalid::ExpiresAt
    );
    assert_eq!(
        Notification::new(
            InstallationId::new("a").unwrap(),
            event(),
            MAX_SAFE_INTEGER + 1
        )
        .unwrap_err(),
        Invalid::ExpiresAt
    );
    let notification = Notification::new(InstallationId::new("a").unwrap(), event(), 1).unwrap();
    assert_eq!(
        notification
            .clone()
            .with_registration_version(0)
            .unwrap_err(),
        Invalid::RegistrationVersion
    );
    assert_eq!(
        notification
            .clone()
            .with_registration_version(MAX_SAFE_INTEGER as u64 + 1)
            .unwrap_err(),
        Invalid::RegistrationVersion
    );
    assert_eq!(
        notification
            .with_registration_version(7)
            .unwrap()
            .registration_version(),
        Some(7)
    );
}

#[test]
fn session_values_are_canonical_marked_and_versioned() {
    let canonical = URL_SAFE_NO_PAD.encode([7u8; 32]);
    assert!(SessionRef::new(&format!("s1_{canonical}")).is_ok());
    for value in [
        canonical.clone(),
        format!("s1_{}", &canonical[..42]),
        format!("s1_{canonical}0"),
        format!("s1_{canonical}+"),
        format!("s2_{canonical}"),
    ] {
        assert_eq!(SessionRef::new(&value).unwrap_err(), Invalid::SessionRef);
    }
    // The final base64url character carries unused bits. A different
    // character that decodes to the same bytes is not canonical.
    let mut noncanonical = canonical;
    noncanonical.replace_range(42..43, "d");
    assert_eq!(
        SessionRef::new(&format!("s1_{noncanonical}")).unwrap_err(),
        Invalid::SessionRef
    );

    let reference = session_reference();
    assert!(
        SessionNotification::new(
            session_installation(),
            reference.clone(),
            1,
            SessionKind::GoalReached,
            1,
        )
        .is_ok()
    );
    assert_eq!(
        SessionNotification::new(
            InstallationId::new("installation-fixture").unwrap(),
            reference.clone(),
            1,
            SessionKind::Finished,
            1,
        )
        .unwrap_err(),
        Invalid::SessionInstallationId
    );
    assert_eq!(
        SessionNotification::new(
            session_installation(),
            reference.clone(),
            0,
            SessionKind::Finished,
            1,
        )
        .unwrap_err(),
        Invalid::ExpiresAt
    );
    for version in [0, MAX_SAFE_INTEGER as u64 + 1] {
        assert_eq!(
            SessionNotification::new(
                session_installation(),
                reference.clone(),
                1,
                SessionKind::Failed,
                version,
            )
            .unwrap_err(),
            Invalid::RegistrationVersion
        );
    }
    assert_eq!(
        serde_json::to_value(SessionKind::Finished).unwrap(),
        "finished"
    );
    assert_eq!(serde_json::to_value(SessionKind::Failed).unwrap(), "failed");
    assert_eq!(
        serde_json::to_value(SessionKind::GoalReached).unwrap(),
        "goal_reached"
    );
}

#[tokio::test]
async fn queue_refuses_expired_and_far_notifications_before_the_network() {
    let client = client_with("https://127.0.0.1:1", reqwest::Client::new());
    let id = InstallationId::new("installation-fixture").unwrap();
    let now = unix_ms();

    let expired = Notification::new(id.clone(), event(), now - 1_000).unwrap();
    assert_eq!(client.queue(&expired).await, Err(Error::Expired));

    let far = Notification::new(
        id,
        event(),
        now + DEFAULT_MAX_NOTIFICATION_LIFETIME.as_millis() as i64 + 60_000,
    )
    .unwrap();
    assert_eq!(client.queue(&far).await, Err(Error::ExpiryTooFar));
}

#[tokio::test]
async fn an_oversized_serialized_request_never_reaches_the_network() {
    let client = client_with("https://127.0.0.1:1", reqwest::Client::new());
    let installation = Installation::new(
        InstallationId::new("installation-fixture").unwrap(),
        Provider::Apns,
        RoutingToken::new(&"\"".repeat(4096)).unwrap(),
    );
    assert_eq!(
        client.register(&installation).await,
        Err(Error::RequestTooLarge)
    );
}

#[test]
fn failure_statuses_are_typed() {
    assert_eq!(
        failure(422, None, br#"{"error":"provider_unavailable"}"#),
        Error::ProviderUnavailable
    );
    assert_eq!(
        failure(422, None, br#"{"error":"unknown"}"#),
        Error::UnexpectedStatus(422)
    );
    assert_eq!(
        failure(400, None, br#"{"error":"bad_request"}"#),
        Error::BadRequest
    );
    assert_eq!(
        failure(400, None, br#"{"error":"expired"}"#),
        Error::Expired
    );
    assert_eq!(
        failure(400, None, br#"{"error":"expiry_too_far"}"#),
        Error::ExpiryTooFar
    );
    assert_eq!(
        failure(400, None, br#"{"error":"something_else"}"#),
        Error::UnexpectedResponse
    );
    assert_eq!(
        failure(401, None, br#"{"error":"unauthorized"}"#),
        Error::Unauthorized
    );
    assert_eq!(
        failure(404, None, br#"{"error":"not_registered"}"#),
        Error::NotRegistered
    );
    assert_eq!(
        failure(404, None, br#"{"error":"not_found"}"#),
        Error::NotFound
    );
    assert_eq!(failure(405, None, b""), Error::MethodNotAllowed);
    assert_eq!(
        failure(409, None, br#"{"error":"stale"}"#),
        Error::StaleOperation
    );
    assert_eq!(failure(410, None, b""), Error::Revoked);
    assert_eq!(failure(413, None, b""), Error::PayloadTooLarge);
    assert_eq!(failure(415, None, b""), Error::UnsupportedMediaType);
    assert_eq!(
        failure(
            429,
            Some(Duration::from_secs(3)),
            br#"{"error":"rate_limited"}"#
        ),
        Error::RateLimited {
            retry_after: Some(Duration::from_secs(3))
        }
    );
    assert_eq!(
        failure(429, None, br#"{"error":"rate_limited"}"#),
        Error::RateLimited { retry_after: None }
    );
    assert_eq!(failure(500, None, b""), Error::Internal);
    assert_eq!(failure(503, None, b""), Error::StoreUnavailable);
    assert_eq!(failure(302, None, b""), Error::UnexpectedStatus(302));
    assert_eq!(failure(418, None, b""), Error::UnexpectedStatus(418));
}

#[test]
fn retry_after_accepts_bounded_whole_seconds_only() {
    assert_eq!(retry_after("1"), Some(Duration::from_secs(1)));
    assert_eq!(retry_after("7"), Some(Duration::from_secs(7)));
    assert_eq!(retry_after("86400"), Some(Duration::from_secs(86_400)));
    for value in [
        "",
        "0",
        "-1",
        "1.5",
        " 7",
        "7 ",
        "86401",
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "99999999999999999999",
    ] {
        assert_eq!(retry_after(value), None, "{value}");
    }
}

#[test]
fn debug_redacts_identifiers_credentials_and_provider_tokens() {
    let id_value = "installation-secret-1";
    let token_value = "provider-token-secret";
    let event_value = "event-reference-0123456789";
    let id = InstallationId::new(id_value).unwrap();
    let installation = Installation::new(
        id.clone(),
        Provider::Fcm,
        RoutingToken::new(token_value).unwrap(),
    );
    let notification = Notification::new(id, EventRef::new(event_value).unwrap(), 1).unwrap();
    let session = SessionNotification::new(
        session_installation(),
        session_reference(),
        1,
        SessionKind::Finished,
        1,
    )
    .unwrap();
    let config = Config::new("https://relay.example", &credential()).unwrap();
    let client = client_with("https://relay.example", reqwest::Client::new());
    for text in [
        format!("{installation:?}"),
        format!("{notification:?}"),
        format!("{session:?}"),
        format!("{config:?}"),
        format!("{client:?}"),
    ] {
        assert!(!text.contains(id_value), "{text}");
        assert!(!text.contains(token_value), "{text}");
        assert!(!text.contains(event_value), "{text}");
        assert!(!text.contains(session_reference().as_str()), "{text}");
        assert!(!text.contains(&URL_SAFE_NO_PAD.encode([9u8; 32])), "{text}");
        assert!(!text.contains(&credential()), "{text}");
    }
}

fn spawn_server(dir: &Path, scenario: &Value) -> (Child, u16) {
    let mut server = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/push_relay_tls.py"
        ))
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = server.stdin.take().unwrap();
        stdin
            .write_all(serde_json::to_string(scenario).unwrap().as_bytes())
            .unwrap();
    }
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (server, line.trim().parse().unwrap())
}

fn record_body(record: &Value) -> Value {
    serde_json::from_str(record["body"].as_str().unwrap()).unwrap()
}

fn records(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn capability_enabled() -> Value {
    json!({"status": 200, "body": {"sessionAlerts": 1}})
}

#[tokio::test]
async fn fcm_action_enqueue_preserves_tray_delivery_on_older_relays() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 404, "body": {}},
        {"status": 202, "body": {"status": "queued"}},
        {"status": 200, "body": {"approvalActions": 0}},
        {"status": 202, "body": {"status": "queued"}},
        {"status": 401, "body": {}},
        {"status": 200, "body": {"approvalActions": true}},
        {"status": 200, "body": {"approvalActions": 1}},
        {"status": 409, "body": {"error": "stale"}},
        {"status": 200, "body": {"approvalActions": 1}},
        {"status": 202, "body": {"status": "queued"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let http = fixture_http(dir.path(), port);
    let stateless = stateless_client(http.clone());
    let client = client_with("https://relay.fixture.test", http);
    let installation_id = InstallationId::new(&"A".repeat(43)).unwrap();
    let event_ref = EventRef::new(&"E".repeat(43)).unwrap();
    let expiry = unix_ms() + 60_000;
    let unversioned =
        Notification::new(installation_id.clone(), event_ref.clone(), expiry).unwrap();
    let notification = unversioned
        .clone()
        .with_registration_version(3)
        .unwrap()
        .with_route(
            Provider::Fcm,
            RoutingToken::new("routing-token-fixture").unwrap(),
            None,
            Kind::Approval,
        )
        .with_approval_actions();
    let expired = Notification::new(installation_id, event_ref, unix_ms() - 1)
        .unwrap()
        .with_registration_version(3)
        .unwrap();
    assert_eq!(
        client.queue_fcm_approval_actions(&unversioned).await,
        Err(Error::BadRequest)
    );
    assert_eq!(
        client.queue_fcm_approval_actions(&expired).await,
        Err(Error::Expired)
    );
    assert_eq!(
        stateless.queue_fcm_approval_actions(&notification).await,
        Err(Error::ApprovalActionsUnavailable)
    );
    for expected in [
        Ok(QueueStatus::Queued),
        Ok(QueueStatus::Queued),
        Err(Error::Unauthorized),
        Err(Error::UnexpectedResponse),
        Err(Error::StaleOperation),
        Ok(QueueStatus::Queued),
    ] {
        assert_eq!(client.queue(&notification).await, expected);
    }
    assert!(server.wait().unwrap().success());
    let records: Vec<Value> = std::fs::read_to_string(dir.path().join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 10);
    for index in [0, 2, 4, 5, 6, 8] {
        assert_eq!(records[index]["method"], "GET");
        assert_eq!(records[index]["path"], "/v1/capabilities/approval-actions");
    }
    for index in [1, 3, 7, 9] {
        let record = &records[index];
        assert_eq!(record["method"], "POST");
        assert_eq!(record["path"], "/v1/notifications");
        let body = record_body(record);
        assert_eq!(body["registrationVersion"], 3);
        assert_eq!(body["expiresAt"], expiry);
        if index < 4 {
            assert!(body.get("approvalActions").is_none());
        } else {
            assert_eq!(body["approvalActions"], true);
        }
    }
}

#[tokio::test]
async fn typed_session_alert_checks_the_capability_and_keeps_legacy_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        capability_enabled(),
        {"status": 202, "body": {"status": "queued"}},
        {"status": 202, "body": {"status": "queued"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
    let expires = unix_ms() + 60_000;
    let session = SessionNotification::new(
        session_installation(),
        session_reference(),
        expires,
        SessionKind::Finished,
        7,
    )
    .unwrap();

    assert_eq!(
        client.queue_session(&session).await,
        Ok(QueueStatus::Queued)
    );

    let legacy = Notification::new(
        InstallationId::new("installation-fixture").unwrap(),
        event(),
        expires,
    )
    .unwrap()
    .with_registration_version(7)
    .unwrap();
    assert_eq!(client.queue(&legacy).await, Ok(QueueStatus::Queued));
    assert!(server.wait().unwrap().success());

    let records = records(dir.path());
    assert_eq!(records.len(), 3);
    let bearer = format!("Bearer {}", credential());
    for record in &records {
        assert_eq!(record["authorization"], bearer);
    }
    assert_eq!(records[0]["method"], "GET");
    assert_eq!(records[0]["path"], "/v1/capabilities");
    assert_eq!(records[0]["body"], "");

    assert_eq!(records[1]["method"], "POST");
    assert_eq!(records[1]["path"], "/v1/notifications");
    assert_eq!(
        record_body(&records[1]),
        json!({
            "installationId": URL_SAFE_NO_PAD.encode([9u8; 32]),
            "eventRef": format!("s1_{}", URL_SAFE_NO_PAD.encode([8u8; 32])),
            "expiresAt": expires,
            "kind": "finished",
            "registrationVersion": 7,
        })
    );

    // The legacy approval body is byte-identical to the pre-session path:
    // same field order, no kind, and the optional registration version only
    // when the caller supplied one.
    assert_eq!(records[2]["method"], "POST");
    assert_eq!(
        records[2]["body"],
        format!(
            r#"{{"installationId":"installation-fixture","eventRef":"event-reference-0123456789","expiresAt":{expires},"registrationVersion":7}}"#
        )
    );
}

#[tokio::test]
async fn typed_send_fails_closed_without_the_exact_capability_body() {
    let cases = [
        (
            json!({"status": 200, "body": {"sessionAlerts": 0}}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 404, "body": {"error": "not_found"}}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 200, "body": {"sessionAlerts": 1, "extra": true}}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 200, "body": {"sessionAlerts": "1"}}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 200, "raw": "{\"sessionAlerts\":1,\"sessionAlerts\":1}"}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 200, "body": [1]}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 200, "raw": "not json"}),
            Error::SessionAlertsUnavailable,
        ),
        (
            json!({"status": 302, "body": {}, "location": "https://127.0.0.1:1/"}),
            Error::UnexpectedStatus(302),
        ),
    ];
    for (index, (step, expected)) in cases.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let (mut server, port) = spawn_server(dir.path(), &json!([step]));
        let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
        let result = client
            .queue_session(&session_notification(SessionKind::Failed))
            .await;
        assert!(server.wait().unwrap().success());
        assert_eq!(result, Err(expected), "capability case {index}");
        let records = records(dir.path());
        assert_eq!(records.len(), 1, "capability case {index}");
        assert_eq!(records[0]["method"], "GET", "capability case {index}");
        assert_eq!(
            records[0]["path"], "/v1/capabilities",
            "capability case {index}"
        );
        assert_eq!(
            records[0]["authorization"],
            format!("Bearer {}", credential()),
            "capability case {index}"
        );
    }
}

#[tokio::test]
async fn session_alert_support_reuses_the_exact_capability_request() {
    let cases = [
        (capability_enabled(), true),
        (json!({"status": 200, "body": {"sessionAlerts": 0}}), false),
        (
            json!({"status": 404, "body": {"error": "not_found"}}),
            false,
        ),
        (
            json!({"status": 200, "body": {"sessionAlerts": 1, "extra": true}}),
            false,
        ),
        (json!({"status": 200, "body": [1]}), false),
        (json!({"status": 200, "raw": "not json"}), false),
    ];
    for (index, (step, expected)) in cases.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let (mut server, port) = spawn_server(dir.path(), &json!([step]));
        let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
        assert_eq!(
            client.supports_session_alerts().await,
            expected,
            "capability case {index}"
        );
        assert!(server.wait().unwrap().success());
        let records = records(dir.path());
        assert_eq!(records.len(), 1, "capability case {index}");
        assert_eq!(records[0]["method"], "GET", "capability case {index}");
        assert_eq!(
            records[0]["path"], "/v1/capabilities",
            "capability case {index}"
        );
        assert_eq!(
            records[0]["authorization"],
            format!("Bearer {}", credential()),
            "capability case {index}"
        );
    }
}

#[tokio::test]
async fn a_stateless_worker_has_no_session_alert_capability_probe() {
    let config = Config::stateless("https://relay.fixture.test").unwrap();
    let client = Client::with_http(config, None, reqwest::Client::new());
    assert!(!client.supports_session_alerts().await);
}

#[tokio::test]
async fn typed_capability_and_enqueue_stop_on_authentication_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (mut server, port) = spawn_server(
        dir.path(),
        &json!([{"status": 401, "body": {"error": "unauthorized"}}]),
    );
    let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
    assert_eq!(
        client
            .queue_session(&session_notification(SessionKind::GoalReached))
            .await,
        Err(Error::Unauthorized)
    );
    assert!(server.wait().unwrap().success());
    let capability_records = records(dir.path());
    assert_eq!(capability_records.len(), 1);
    assert_eq!(capability_records[0]["method"], "GET");

    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        capability_enabled(),
        {"status": 401, "body": {"error": "unauthorized"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
    assert_eq!(
        client
            .queue_session(&session_notification(SessionKind::GoalReached))
            .await,
        Err(Error::Unauthorized)
    );
    assert!(server.wait().unwrap().success());
    let records = records(dir.path());
    assert_eq!(records.len(), 2);
    let bearer = format!("Bearer {}", credential());
    for record in &records {
        assert_eq!(record["authorization"], bearer);
    }
    assert_eq!(records[1]["method"], "POST");
    assert_eq!(records[1]["path"], "/v1/notifications");
}

#[tokio::test]
async fn typed_enqueue_refusal_never_falls_back_to_an_approval() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        capability_enabled(),
        {"status": 422, "body": {"error": "kind_unavailable"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
    assert_eq!(
        client
            .queue_session(&session_notification(SessionKind::Finished))
            .await,
        Err(Error::KindUnavailable)
    );
    assert!(server.wait().unwrap().success());

    let records = records(dir.path());
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["method"], "GET");
    assert_eq!(records[1]["method"], "POST");
    assert_eq!(record_body(&records[1])["kind"], "finished");
}

#[tokio::test]
async fn fcm_action_registration_requires_an_explicit_relay_capability() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 404, "body": {}},
        {"status": 200, "body": {"approvalActions": 0}},
        {"status": 401, "body": {}},
        {"status": 200, "body": {"approvalActions": true}},
        {"status": 200, "body": [1]},
        {"status": 200, "body": {"approvalActions": 1, "sessionAlerts": 1}},
        {"status": 200, "body": {"approvalActions": 1}},
        {"status": 200, "body": {"status": "registered", "version": 3}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let ca =
        reqwest::Certificate::from_pem(&std::fs::read(dir.path().join("ca.pem")).unwrap()).unwrap();
    let address: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let http = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .resolve("relay.fixture.test", address)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .build()
        .unwrap();
    let client = client_with("https://relay.fixture.test", http);
    let id = "A".repeat(43);
    let installation = Installation::new(
        InstallationId::new(&id).unwrap(),
        Provider::Fcm,
        RoutingToken::new("routing-token-fixture").unwrap(),
    );
    for error in [
        Error::ApprovalActionsUnavailable,
        Error::ApprovalActionsUnavailable,
        Error::Unauthorized,
        Error::UnexpectedResponse,
        Error::UnexpectedResponse,
        Error::UnexpectedResponse,
    ] {
        assert_eq!(
            client
                .register_fcm_approval_actions_versioned(&installation, 3)
                .await,
            Err(error)
        );
    }
    assert_eq!(
        client
            .register_fcm_approval_actions_versioned(&installation, 3)
            .await,
        Ok(RegistrationStatus::Registered)
    );
    assert!(server.wait().unwrap().success());
    let records: Vec<Value> = std::fs::read_to_string(dir.path().join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 8);
    let bearer = format!("Bearer {}", credential());
    for probe in &records[..7] {
        assert_eq!(probe["path"], "/v1/capabilities/approval-actions");
        assert_eq!(probe["method"], "GET");
        assert_eq!(probe["authorization"], bearer);
        assert_eq!(probe["body"], "");
    }
    let registration = &records[7];
    assert_eq!(registration["method"], "PUT");
    assert_eq!(registration["path"], "/v1/registrations");
    let body = record_body(registration);
    assert_eq!(body["installationId"], id);
    assert_eq!(body["provider"], "fcm");
    assert_eq!(body["version"], 3);
    assert_eq!(body["approvalActions"], true);
}

#[tokio::test]
async fn wire_requests_follow_the_relay_contract() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 200, "body": {"status": "registered"}},
        {"status": 200, "body": {"status": "revoked"}},
        {"status": 200, "body": {"status": "not_registered"}},
        {"status": 202, "body": {"status": "queued"}},
        {"status": 202, "body": {"status": "duplicate"}},
        {"status": 429, "body": {"error": "rate_limited"}, "retryAfter": "7"},
        {"status": 302, "body": {}, "location": "https://127.0.0.1:1/"},
        {"status": 200, "oversized": true},
        {"status": 400, "body": {"error": "expired"}},
        {"status": 401, "body": {"error": "unauthorized"}},
        {"status": 200, "body": {"status": "registered", "version": 1}},
        {"status": 200, "body": {"status": "revoked", "version": 2}},
        {"status": 409, "body": {"error": "stale"}},
        {"status": 200, "body": {"status": "registered", "version": 2}},
        {"status": 200, "body": {"status": "registered"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let ca =
        reqwest::Certificate::from_pem(&std::fs::read(dir.path().join("ca.pem")).unwrap()).unwrap();
    let address: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let http = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .resolve("relay.fixture.test", address)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .build()
        .unwrap();
    let client = client_with("https://relay.fixture.test", http);
    let id_value = "installation-fixture";
    let id = InstallationId::new(id_value).unwrap();
    let expires = unix_ms() + 60_000;

    assert_eq!(
        client.register(&installation()).await,
        Ok(RegistrationStatus::Registered)
    );
    assert_eq!(client.revoke(&id).await, Ok(RevocationStatus::Revoked));
    assert_eq!(
        client.revoke(&id).await,
        Ok(RevocationStatus::NotRegistered)
    );
    let notification = Notification::new(id.clone(), event(), expires).unwrap();
    assert_eq!(client.queue(&notification).await, Ok(QueueStatus::Queued));
    assert_eq!(
        client.queue(&notification).await,
        Ok(QueueStatus::Duplicate)
    );
    assert_eq!(
        client.queue(&notification).await,
        Err(Error::RateLimited {
            retry_after: Some(Duration::from_secs(7))
        })
    );
    assert_eq!(
        client.register(&installation()).await,
        Err(Error::UnexpectedStatus(302))
    );
    assert_eq!(
        client.register(&installation()).await,
        Err(Error::ResponseTooLarge)
    );
    assert_eq!(client.queue(&notification).await, Err(Error::Expired));
    assert_eq!(client.revoke(&id).await, Err(Error::Unauthorized));
    let mutation_started = unix_ms();
    assert_eq!(
        client.register_versioned(&installation(), 0).await,
        Err(Error::BadRequest)
    );
    assert_eq!(
        client.register_versioned(&installation(), 1).await,
        Ok(RegistrationStatus::Registered)
    );
    assert_eq!(
        client.revoke_versioned(&id, 2).await,
        Ok(RevocationStatus::Revoked)
    );
    assert_eq!(
        client.register_versioned(&installation(), 1).await,
        Err(Error::StaleOperation)
    );
    assert_eq!(
        client.register_versioned(&installation(), 3).await,
        Err(Error::UnexpectedResponse)
    );
    assert_eq!(
        client.register_versioned(&installation(), 3).await,
        Err(Error::UnexpectedResponse)
    );

    assert!(server.wait().unwrap().success());

    let records: Vec<Value> = std::fs::read_to_string(dir.path().join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 15);
    let bearer = format!("Bearer {}", credential());
    for record in &records {
        assert_eq!(record["authorization"], bearer);
        assert_eq!(record["content_type"], "application/json");
        assert!(!record["path"].as_str().unwrap().contains('?'));
    }
    assert_eq!(records[0]["method"], "PUT");
    assert_eq!(records[0]["path"], "/v1/registrations");
    assert_eq!(
        record_body(&records[0]),
        json!({
            "installationId": id_value,
            "provider": "apns",
            "routingToken": "routing-token-fixture",
        })
    );
    assert_eq!(records[1]["method"], "DELETE");
    assert_eq!(records[1]["path"], "/v1/registrations");
    assert_eq!(
        record_body(&records[1]),
        json!({"installationId": id_value})
    );
    assert_eq!(records[2]["method"], "DELETE");
    assert_eq!(
        record_body(&records[2]),
        json!({"installationId": id_value})
    );
    assert_eq!(records[3]["method"], "POST");
    assert_eq!(records[3]["path"], "/v1/notifications");
    assert_eq!(
        records[3]["body"],
        format!(
            r#"{{"installationId":"{id_value}","eventRef":"event-reference-0123456789","expiresAt":{expires}}}"#
        )
    );
    assert_eq!(
        record_body(&records[3]),
        json!({
            "installationId": id_value,
            "eventRef": "event-reference-0123456789",
            "expiresAt": expires,
        })
    );
    assert_eq!(records[6]["method"], "PUT");
    assert_eq!(records[8]["method"], "POST");
    assert_eq!(records[9]["method"], "DELETE");
    for (index, (method, version)) in [
        ("PUT", 1),
        ("DELETE", 2),
        ("PUT", 1),
        ("PUT", 3),
        ("PUT", 3),
    ]
    .into_iter()
    .enumerate()
    {
        let record = &records[10 + index];
        assert_eq!(record["method"], method);
        assert_eq!(record["path"], "/v1/registrations");
        let body = record_body(record);
        assert_eq!(body["installationId"], id_value);
        assert_eq!(body["version"], version);
        let expiry = body["operationExpiresAt"].as_i64().unwrap();
        assert!(expiry >= mutation_started + MUTATION_LIFETIME_MS);
        assert!(expiry <= unix_ms() + MUTATION_LIFETIME_MS);
    }
}

#[tokio::test]
async fn queue_carries_the_confirmed_registration_version_when_set() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([{"status": 202, "body": {"status": "queued"}}]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let ca =
        reqwest::Certificate::from_pem(&std::fs::read(dir.path().join("ca.pem")).unwrap()).unwrap();
    let address: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let http = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .resolve("relay.fixture.test", address)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .build()
        .unwrap();
    let client = client_with("https://relay.fixture.test", http);
    let id = InstallationId::new("installation-fixture").unwrap();
    let notification = Notification::new(id, event(), unix_ms() + 60_000)
        .unwrap()
        .with_registration_version(7)
        .unwrap();
    assert_eq!(client.queue(&notification).await, Ok(QueueStatus::Queued));
    assert!(server.wait().unwrap().success());

    let record: Value = serde_json::from_str(
        std::fs::read_to_string(dir.path().join("requests.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let body = record_body(&record);
    assert_eq!(body["installationId"], "installation-fixture");
    assert_eq!(body["registrationVersion"], 7);
    // The generic fields are the only others sent.
    let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "eventRef",
            "expiresAt",
            "installationId",
            "registrationVersion"
        ]
    );
}

fn fixture_http(dir: &Path, port: u16) -> reqwest::Client {
    let ca = reqwest::Certificate::from_pem(&std::fs::read(dir.join("ca.pem")).unwrap()).unwrap();
    let address: std::net::SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .resolve("relay.fixture.test", address)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(9))
        .build()
        .unwrap()
}

fn stateless_client(http: reqwest::Client) -> Client {
    let config = Config::stateless("https://relay.fixture.test").unwrap();
    Client::with_http(config, None, http)
}

fn routed(expires: i64) -> Notification {
    Notification::new(
        InstallationId::new("installation-fixture").unwrap(),
        event(),
        expires,
    )
    .unwrap()
    .with_registration_version(7)
    .unwrap()
    .with_route(
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
        Some("pairing-hint-fixture".to_owned()),
        Kind::Approval,
    )
}

/// The canonical 43-character base64url forms the worker accepts for the
/// fixed approval actions: one opaque approval reference and one pairing hint.
fn canonical_event() -> EventRef {
    EventRef::new(&URL_SAFE_NO_PAD.encode([9u8; 32])).unwrap()
}

fn canonical_hint() -> String {
    URL_SAFE_NO_PAD.encode([5u8; 32])
}

fn actionable(expires: i64) -> Notification {
    Notification::new(
        InstallationId::new("installation-fixture").unwrap(),
        canonical_event(),
        expires,
    )
    .unwrap()
    .with_registration_version(7)
    .unwrap()
    .with_route(
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
        Some(canonical_hint()),
        Kind::Approval,
    )
    .with_approval_actions()
}

#[test]
fn a_configuration_without_a_credential_is_stateless() {
    let stateless = Config::stateless("https://relay.example").unwrap();
    let with_credential = Config::new("https://relay.example", &credential()).unwrap();
    assert_eq!(
        Config::stateless("http://relay.example").unwrap_err(),
        ConfigError::Origin
    );
    let client = Client::new(stateless.clone()).unwrap();
    assert!(client.is_stateless());
    assert!(client.matches_config(&stateless));
    assert!(!client.matches_config(&with_credential));
    let client = Client::new(with_credential.clone()).unwrap();
    assert!(!client.is_stateless());
    assert!(client.matches_config(&with_credential));
    assert!(!client.matches_config(&stateless));
}

#[tokio::test]
async fn stateless_registration_and_host_provider_selection_agree_on_both_built_in_names() {
    for (origin, supports_fcm) in [
        (crate::push_service::DEFAULT_ORIGIN, false),
        ("https://push.0scar.no", false),
        ("https://push.example", true),
    ] {
        let config = Config::stateless(origin).unwrap();
        let client = Client::new(config.clone()).unwrap();
        for (provider, supported) in [(Provider::Apns, true), (Provider::Fcm, supports_fcm)] {
            #[cfg(feature = "server")]
            assert_eq!(
                config.supports(provider),
                supported,
                "{origin} {provider:?}"
            );
            let mut installation = installation();
            installation.provider = provider;
            let result = client.register_versioned(&installation, 1).await;
            assert_eq!(
                result,
                if supported {
                    Ok(RegistrationStatus::Registered)
                } else {
                    Err(Error::ProviderUnavailable)
                },
                "{origin} {provider:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_stateless_worker_gets_the_route_with_each_alert_and_no_registration() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 200, "body": {"status": "delivered"}},
        {"status": 410, "body": {"status": "invalid_token", "reason": "Unregistered"}},
        {"status": 422, "body": {"status": "expired"}},
        {"status": 429, "body": {"status": "rate_limited"}},
        {"status": 503, "body": {"status": "transient", "reason": "provider_unavailable"}},
        {"status": 502, "body": {"status": "provider_rejected", "reason": "bad_request"}},
        {"status": 400, "body": {"status": "invalid_request"}},
        {"status": 200, "body": {"status": "queued"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = stateless_client(fixture_http(dir.path(), port));
    let id = InstallationId::new("installation-fixture").unwrap();

    // Registering and revoking are local: neither reaches the server, whose
    // scenario holds only the alerts below.
    assert_eq!(
        client.register_versioned(&installation(), 1).await,
        Ok(RegistrationStatus::Registered)
    );
    assert_eq!(
        client.revoke_versioned(&id, 2).await,
        Ok(RevocationStatus::Revoked)
    );

    // An alert without a route has nowhere to go and is not sent.
    let bare = Notification::new(id, event(), unix_ms() + 60_000).unwrap();
    assert_eq!(client.queue(&bare).await, Err(Error::BadRequest));

    let alert = routed(unix_ms() + 60_000);
    assert_eq!(client.queue(&alert).await, Ok(QueueStatus::Queued));
    let finished = alert.clone().with_route(
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
        None,
        Kind::GoalReached,
    );
    assert_eq!(client.queue(&finished).await, Err(Error::InvalidToken));
    assert_eq!(client.queue(&alert).await, Err(Error::Expired));
    assert_eq!(
        client.queue(&alert).await,
        Err(Error::RateLimited { retry_after: None })
    );
    assert_eq!(client.queue(&alert).await, Err(Error::NotDelivered));
    assert_eq!(client.queue(&alert).await, Err(Error::NotDelivered));
    assert_eq!(client.queue(&alert).await, Err(Error::BadRequest));
    assert_eq!(client.queue(&alert).await, Err(Error::UnexpectedResponse));
    assert!(server.wait().unwrap().success());

    let records: Vec<Value> = std::fs::read_to_string(dir.path().join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 8);
    for record in &records {
        assert_eq!(record["method"], "POST");
        assert_eq!(record["path"], "/v2/push");
        assert_eq!(record["authorization"], Value::Null);
    }
    let body = record_body(&records[0]);
    assert_eq!(
        records[0]["body"],
        format!(
            r#"{{"provider":"apns","routingToken":"routing-token-fixture","eventRef":"event-reference-0123456789","expiresAt":{},"pairingHint":"pairing-hint-fixture"}}"#,
            alert.expires_at()
        )
    );
    assert_eq!(
        body,
        json!({
            "provider": "apns",
            "routingToken": "routing-token-fixture",
            "eventRef": "event-reference-0123456789",
            "expiresAt": alert.expires_at(),
            "pairingHint": "pairing-hint-fixture",
        })
    );
    // Any other kind is named, in the worker's spelling.
    let body = record_body(&records[1]);
    assert_eq!(body["kind"], "goal_reached");
    assert_eq!(body.get("pairingHint"), None);
}

#[tokio::test]
async fn a_relay_with_a_credential_is_never_sent_the_route() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([{"status": 202, "body": {"status": "queued"}}]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = client_with("https://relay.fixture.test", fixture_http(dir.path(), port));
    // A queued notification built for the stateless worker must survive a
    // concurrent relay change without ever becoming an approval.
    let pending_session = routed(unix_ms() + 60_000).with_route(
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
        None,
        Kind::GoalReached,
    );
    assert_eq!(
        client.queue(&pending_session).await,
        Err(Error::SessionAlertsUnavailable)
    );
    assert_eq!(
        client.queue(&routed(unix_ms() + 60_000)).await,
        Ok(QueueStatus::Queued)
    );
    assert!(server.wait().unwrap().success());
    let record: Value = serde_json::from_str(
        std::fs::read_to_string(dir.path().join("requests.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(record["path"], "/v1/notifications");
    assert!(!record["body"].as_str().unwrap().contains("routing-token"));
    assert!(!record["body"].as_str().unwrap().contains("pairing-hint"));
}

#[test]
fn a_routed_notification_does_not_print_its_token() {
    let text = format!("{:?}", routed(1));
    assert!(!text.contains("routing-token-fixture"), "{text}");
    assert!(!text.contains("pairing-hint-fixture"), "{text}");
}

#[test]
fn approval_actions_are_omitted_by_default_and_only_set_when_asked() {
    assert!(!routed(1).requests_approval_actions());
    assert!(actionable(1).requests_approval_actions());
    assert!(
        !actionable(1)
            .without_approval_actions()
            .requests_approval_actions()
    );
}

#[tokio::test]
async fn the_approval_actions_field_is_sent_only_for_a_canonical_apns_approval() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 200, "body": {"status": "delivered"}},
        {"status": 200, "body": {"status": "delivered"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = stateless_client(fixture_http(dir.path(), port));

    let alert = actionable(unix_ms() + 60_000);
    assert_eq!(client.queue(&alert).await, Ok(QueueStatus::Queued));
    let plain = alert.clone().without_approval_actions();
    assert_eq!(client.queue(&plain).await, Ok(QueueStatus::Queued));
    // A question keeps its ordinary body even if the caller asked.
    let question = alert.clone().with_route(
        Provider::Apns,
        RoutingToken::new("routing-token-fixture").unwrap(),
        Some(canonical_hint()),
        Kind::Question,
    );
    assert_eq!(client.queue(&question).await, Err(Error::BadRequest));
    assert!(server.wait().unwrap().success());

    let records: Vec<Value> = std::fs::read_to_string(dir.path().join("requests.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 2);
    let body = record_body(&records[0]);
    assert_eq!(
        body,
        json!({
            "provider": "apns",
            "routingToken": "routing-token-fixture",
            "eventRef": URL_SAFE_NO_PAD.encode([9u8; 32]),
            "expiresAt": alert.expires_at(),
            "pairingHint": canonical_hint(),
            "approvalActions": true,
        })
    );
    let body = record_body(&records[1]);
    assert_eq!(body.get("approvalActions"), None);
    let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "eventRef",
            "expiresAt",
            "pairingHint",
            "provider",
            "routingToken"
        ]
    );
}

#[tokio::test]
async fn an_actionable_alert_is_refused_before_the_network_without_the_canonical_route() {
    // Port 1 is never listening: a request that reached the network would
    // answer Transport instead of BadRequest.
    let client = stateless_client(reqwest::Client::new());
    let expires = unix_ms() + 60_000;
    let installation = InstallationId::new("installation-fixture").unwrap();
    let token = || RoutingToken::new("routing-token-fixture").unwrap();
    let reference = || canonical_event();
    let build = |provider: Provider, hint: Option<String>, kind: Kind, event_ref: EventRef| {
        Notification::new(installation.clone(), event_ref, expires)
            .unwrap()
            .with_route(provider, token(), hint, kind)
            .with_approval_actions()
    };

    // A short reference is not the canonical approval reference.
    assert_eq!(
        client
            .queue(&build(
                Provider::Apns,
                Some(canonical_hint()),
                Kind::Approval,
                event()
            ))
            .await,
        Err(Error::BadRequest)
    );
    // The pairing hint is required and must be canonical.
    for hint in [None, Some("pairing-hint-fixture".to_owned())] {
        assert_eq!(
            client
                .queue(&build(Provider::Apns, hint, Kind::Approval, reference()))
                .await,
            Err(Error::BadRequest)
        );
    }
    // Only an approval may ask, and only through APNs.
    assert_eq!(
        client
            .queue(&build(
                Provider::Apns,
                Some(canonical_hint()),
                Kind::Question,
                reference()
            ))
            .await,
        Err(Error::BadRequest)
    );
    assert_eq!(
        client
            .queue(&build(
                Provider::Fcm,
                Some(canonical_hint()),
                Kind::Approval,
                reference()
            ))
            .await,
        Err(Error::BadRequest)
    );
}

#[tokio::test]
async fn only_the_explicit_invalid_request_refusal_is_typed_for_the_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let scenario = json!([
        {"status": 400, "body": {"status": "invalid_request"}},
        {"status": 400, "body": {"status": "expired"}},
        {"status": 400, "oversized": true},
        {"status": 502, "body": {"status": "provider_rejected", "reason": "bad_request"}},
    ]);
    let (mut server, port) = spawn_server(dir.path(), &scenario);
    let client = stateless_client(fixture_http(dir.path(), port));
    let alert = actionable(unix_ms() + 60_000);
    assert_eq!(
        client.queue(&alert).await,
        Err(Error::ApprovalActionsUnsupported)
    );
    assert_eq!(client.queue(&alert).await, Err(Error::BadRequest));
    // An ordinary 400 is not read, as before, so an oversized body is still
    // a plain BadRequest rather than a body error.
    assert_eq!(
        client
            .queue(&alert.clone().without_approval_actions())
            .await,
        Err(Error::BadRequest)
    );
    // A hard failure is final: it may have reached the phone, so it is never
    // turned into the fallback.
    assert_eq!(client.queue(&alert).await, Err(Error::NotDelivered));
    assert!(server.wait().unwrap().success());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("requests.jsonl"))
            .unwrap()
            .lines()
            .count(),
        4
    );
}
