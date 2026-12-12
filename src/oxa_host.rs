//! Private stdio launch and provider transport for the bundled Oxa runtime.

use crate::{
    CodeoxConfig, MAX_REQUEST_BYTES, RelayBody, RelayError, Routes, SecretKey, catalog,
    error_response, provider, read_bounded, responses_response, serve_requests, upstream_client,
};
use hyper::{
    Method, Request, Response, StatusCode,
    body::Incoming,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs, io,
    io::{BufRead, BufReader, Read, Write},
    net::Ipv4Addr,
    os::fd::{AsFd, AsRawFd},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use subtle::ConstantTimeEq;
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command};

pub const COMMAND: &str = "--ox-oxa-host-v1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Launch {
    protocol: u32,
    state_dir: PathBuf,
    session_id: String,
    #[serde(default)]
    resume: bool,
    model: String,
    reasoning_effort: Option<String>,
    access: Access,
    /// The directory a session's native history is bound to, when it is not
    /// `state_dir`: a second host engine's sessions move to the host's own.
    #[serde(default)]
    history_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    Read,
    Workspace,
    Yolo,
}

struct Route {
    token: String,
    alias: String,
    upstream_model: String,
    reasoning: provider::ReasoningPolicy,
    session_hint: HeaderValue,
    vendor: provider::Vendor,
    key: SecretKey,
    client: reqwest::Client,
    secrets: Arc<Vec<String>>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
struct SessionRoute {
    project: PathBuf,
    alias: String,
    provider: String,
    endpoint: String,
    wire: String,
    model: String,
}

fn bind_session(launch: &Launch, route: &SessionRoute) -> Result<HeaderValue, RelayError> {
    if launch.session_id.is_empty()
        || launch.session_id.len() > 128
        || !launch
            .session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid Oxa session ID".into());
    }
    let path = launch
        .state_dir
        .join(format!("route-{}.json", launch.session_id));
    let read = || {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        serde_json::from_reader(file.take(64 * 1024)).map_err(io::Error::other)
    };
    let stored: Option<SessionRoute> = match read() {
        Ok(record) => Some(record),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !launch.resume => {
            let mut file = tempfile::NamedTempFile::new_in(&launch.state_dir)?;
            serde_json::to_writer(file.as_file_mut(), route)?;
            file.flush()?;
            file.as_file().sync_all()?;
            match file.persist_noclobber(&path) {
                Ok(_) => {
                    fs::File::open(&launch.state_dir)?.sync_all()?;
                    None
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Some(read()?),
                Err(error) => return Err(error.error.into()),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(
                "Oxa cannot verify the saved session's provider route; start a new session".into(),
            );
        }
        Err(error) => return Err(error.into()),
    };
    if stored.as_ref().is_some_and(|stored| stored != route) {
        return Err(
            "Oxa cannot reopen the saved session because its provider route or project changed"
                .into(),
        );
    }
    let history = launch.history_dir.as_ref().unwrap_or(&launch.state_dir);
    let scope = serde_json::to_vec(&(history, &launch.session_id))?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &scope);
    Ok(HeaderValue::from_str(&hex::encode(digest.as_ref()))?)
}

pub async fn run(home: &Path) -> Result<u8, RelayError> {
    // Keep the reader for forwarding after the launch record, including any bytes
    // it already buffered from a command pipelined by the supervisor.
    let mut input = BufReader::new(fs::File::from(io::stdin().as_fd().try_clone_to_owned()?));
    let mut record = String::new();
    (&mut input).take(64 * 1024).read_line(&mut record)?;
    if !record.ends_with('\n') {
        return Err("expected a bounded Oxa host launch record".into());
    }
    let launch: Launch =
        serde_json::from_str(&record).map_err(|_| "invalid Oxa host launch record")?;
    if launch.protocol != 1 {
        return Err("unsupported Oxa host protocol".into());
    }
    let state = fs::symlink_metadata(&launch.state_dir)?;
    if !state.is_dir()
        || state.uid() != unsafe { libc::geteuid() }
        || state.mode() & 0o077 != 0
        || launch.state_dir.canonicalize()? != launch.state_dir
    {
        return Err("the Oxa host state must be a canonical private directory".into());
    }
    let runner = std::env::current_exe()?
        .canonicalize()?
        .with_file_name("oxa-host");
    let config = CodeoxConfig::load(&CodeoxConfig::path(home))?;
    let saved = provider::SavedKeys::for_config(home, &config)?;
    let specs: Vec<_> = config
        .vendors
        .iter()
        .map(|vendor| catalog::merge_models(None, &vendor.models))
        .collect();
    let routes = Routes::build(&config.vendors, &specs)?;
    let provider::Resolution::Route(selected) = routes.resolve(&launch.model) else {
        return Err("the assigned Oxa model has no configured OX API route".into());
    };
    let vendor = &config.vendors[selected.vendor];
    let key = vendor
        .api_key(&|name| saved.get(name))
        .ok_or_else(|| vendor.unavailable_reason())?;
    let session_route = SessionRoute {
        project: std::env::current_dir()?.canonicalize()?,
        alias: launch.model.clone(),
        provider: vendor.key.clone(),
        endpoint: upstream_endpoint(vendor).to_string(),
        wire: selected.wire.as_str().into(),
        model: selected.upstream_model.clone(),
    };
    let session_hint = bind_session(&launch, &session_route)?;
    let spec = specs[selected.vendor]
        .iter()
        .find(|model| model.id == selected.upstream_model);
    let context_window = spec
        .and_then(|model| model.context_window)
        .or_else(|| catalog::published_context_window(&vendor.base_url, &selected.upstream_model))
        .unwrap_or(8192)
        .clamp(1024, u32::MAX as u64);
    let max_output = selected
        .max_output_tokens
        .or(vendor.max_output_tokens)
        .unwrap_or(2048)
        .min(context_window / 2);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let token = crate::random_token()?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let reasoning_effort = launch
        .reasoning_effort
        .as_ref()
        .or(selected.reasoning.default.as_ref());
    let allows_reasoning = match selected.wire {
        provider::Wire::ChatCompletions => {
            vendor.chat.reasoning_effort == provider::ReasoningEffortPolicy::Forward
        }
        provider::Wire::AnthropicMessages => {
            vendor.anthropic.wants_effort()
                || vendor.anthropic.thinking != provider::ThinkingMode::Off
        }
        provider::Wire::Responses => true,
    };
    let reasoning = allows_reasoning
        && (reasoning_effort.is_some()
            || !selected.reasoning.supported.is_empty()
            || selected.reasoning.mandatory);
    let native = if selected.wire == provider::Wire::ChatCompletions {
        Value::Null
    } else {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.expose().as_bytes());
        let mut mac = ring::hmac::Context::with_key(&key);
        mac.update(b"ox-oxa-native-history-v1\0");
        mac.update(session_hint.as_bytes());
        mac.update(&serde_json::to_vec(&session_route)?);
        json!({
            "wire": selected.wire.as_str(),
            "upstreamModel": selected.upstream_model,
            "historyKey": mac.sign().as_ref(),
        })
    };
    let boot = json!({
        "protocol": launch.protocol,
        "stateDir": launch.state_dir,
        "sessionId": launch.session_id,
        "resume": launch.resume,
        "model": launch.model,
        "access": launch.access,
        "endpoint": endpoint,
        "token": token,
        "contextWindow": context_window,
        "maxOutput": max_output,
        "remote": vendor.base_url.scheme() == "https",
        "images": spec.is_some_and(|model| model.input_modalities.iter().any(|value| value == "image")),
        "reasoning": reasoning,
        "reasoningEffort": reasoning_effort,
        "native": native,
    });
    let route = Arc::new(Route {
        secrets: Arc::new(vec![key.expose().to_owned(), token.clone()]),
        token: format!("Bearer {token}"),
        alias: launch.model.clone(),
        upstream_model: selected.upstream_model,
        reasoning: selected.reasoning,
        session_hint,
        vendor: vendor.clone(),
        key,
        client: upstream_client()?,
    });
    let mut command = Command::new(runner);
    command.stdin(Stdio::piped()).kill_on_drop(true);
    for name in config.env_refs() {
        command.env_remove(name);
    }
    let mut child = command.spawn()?;
    let mut child_input = child.stdin.take().ok_or("Oxa input is unavailable")?;
    child_input
        .write_all(format!("{boot}\n").as_bytes())
        .await?;
    let mut child_input = fs::File::from(child_input.into_owned_fd()?);
    // SAFETY: this is an owned write end of the child pipe. Tokio no longer uses it.
    unsafe {
        let fd = child_input.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    std::thread::Builder::new()
        .name("ox-oxa-input".into())
        .spawn(move || {
            let _ = io::copy(&mut input, &mut child_input);
        })?;
    let status = tokio::select! {
        status = child.wait() => status?,
        result = serve_requests(listener, move |request| Arc::clone(&route).handle(request)) => {
            result?;
            return Err("the private Oxa relay stopped".into());
        }
    };
    Ok(status
        .code()
        .and_then(|code| code.try_into().ok())
        .unwrap_or(1))
}

impl Route {
    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<RelayBody> {
        if !request
            .headers()
            .get(AUTHORIZATION)
            .is_some_and(|value| value.as_bytes().ct_eq(self.token.as_bytes()).into())
        {
            return error_response(StatusCode::UNAUTHORIZED, "Oxa relay authentication failed");
        }
        let path = match self.vendor.wire {
            provider::Wire::ChatCompletions => "/v1/chat/completions",
            provider::Wire::AnthropicMessages => "/v1/messages",
            provider::Wire::Responses => "/v1/responses",
        };
        if request.method() != Method::POST || request.uri().path() != path {
            return error_response(StatusCode::NOT_FOUND, "unknown Oxa relay endpoint");
        }
        let (parts, body) = request.into_parts();
        let bytes = match read_bounded(body, MAX_REQUEST_BYTES).await {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
        let Ok(mut payload) = serde_json::from_slice::<Value>(&bytes) else {
            return error_response(StatusCode::BAD_REQUEST, "expected an inference request");
        };
        drop(bytes);
        if payload["model"].as_str() != Some(&self.alias)
            || payload["stream"].as_bool() != Some(true)
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "expected streaming for the assigned Oxa model",
            );
        }
        let mut headers = match self.prepare_request(&mut payload, &parts.headers) {
            Ok(headers) => headers,
            Err(message) => return error_response(StatusCode::BAD_REQUEST, &message.to_string()),
        };
        let encoded = match serde_json::to_vec(&payload) {
            Ok(encoded) => encoded,
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "request body could not be encoded",
                );
            }
        };
        drop(payload);
        headers.insert(
            hyper::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        match self
            .client
            .post(upstream_endpoint(&self.vendor))
            .headers(headers)
            .body(encoded)
            .send()
            .await
        {
            Ok(response) => responses_response(response, &self.secrets).await,
            Err(err) => {
                let (status, message) = crate::upstream::transport_failure_parts(&err);
                error_response(status, message)
            }
        }
    }

    fn prepare_request(
        &self,
        payload: &mut Value,
        incoming: &HeaderMap,
    ) -> Result<HeaderMap, RelayError> {
        let body = payload
            .as_object_mut()
            .ok_or("expected an inference request object")?;
        body.insert("model".into(), json!(self.upstream_model));
        match self.vendor.wire {
            provider::Wire::ChatCompletions => self.prepare_chat(payload),
            provider::Wire::AnthropicMessages => {
                crate::upstream::finish_anthropic_body(payload, &self.vendor)?;
                self.reasoning.normalize_anthropic(payload);
            }
            provider::Wire::Responses => {
                let body = payload.as_object_mut().expect("validated request object");
                body.remove("previous_response_id");
                body.insert("store".into(), json!(false));
                self.reasoning.normalize_responses(payload);
            }
        }
        let mut identity = HeaderMap::new();
        identity.insert("x-session-id", self.session_hint.clone());
        let router_session = self
            .vendor
            .openrouter_session_id(&self.key, Some(&identity), payload);
        self.vendor
            .prepare_openrouter_request(payload, router_session.as_deref());
        self.vendor.add_cache_hints(payload);
        let mut headers = self
            .vendor
            .inference_headers(&self.key, Some(&identity))
            .map_err(|_| "could not authenticate the assigned provider")?;
        if let Some(key) = incoming.get("idempotency-key") {
            headers.insert("idempotency-key", key.clone());
        }
        Ok(headers)
    }

    fn prepare_chat(&self, payload: &mut Value) {
        let body = payload.as_object_mut().expect("validated request object");
        if self.vendor.chat.max_tokens_field == provider::MaxTokensField::MaxCompletionTokens
            && let Some(limit) = body.remove("max_tokens")
        {
            body.insert("max_completion_tokens".into(), limit);
        }
        if !self.vendor.chat.include_stream_usage {
            body.remove("stream_options");
        }
        let effort = body.remove("reasoning_effort");
        if self.vendor.chat.reasoning_effort == provider::ReasoningEffortPolicy::Forward
            && let Some(effort) = effort
        {
            let mut reasoning = json!({"reasoning": {"effort": effort}});
            self.reasoning.normalize_responses(&mut reasoning);
            if let Some(effort) = reasoning["reasoning"]["effort"].as_str() {
                body.insert("reasoning_effort".into(), json!(effort));
            }
        }
        if self.vendor.chat.developer_role == provider::DeveloperRole::Developer
            && let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut)
        {
            for message in messages {
                if message["role"].as_str() == Some("system") {
                    message["role"] = json!("developer");
                }
            }
        }
    }
}

fn upstream_endpoint(vendor: &provider::Vendor) -> reqwest::Url {
    match vendor.wire {
        provider::Wire::Responses => vendor.responses_url("/responses", None),
        _ => vendor.endpoint(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second host engine's session keeps its native history after the
    /// takeover moves its files into the host's own directory.
    #[test]
    fn a_session_moved_from_a_second_engine_keeps_its_history_binding() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("oxa/route");
        let second = root.path().join("secondary/oxa/route");
        fs::create_dir_all(&host).unwrap();
        fs::create_dir_all(&second).unwrap();
        let route = SessionRoute {
            project: "/p".into(),
            alias: "a".into(),
            provider: "p".into(),
            endpoint: "https://example.invalid/v1".into(),
            wire: "responses".into(),
            model: "m".into(),
        };
        let launch = |state: &Path, history: Option<&Path>, resume: bool| -> Launch {
            serde_json::from_value(json!({
                "protocol": 1, "stateDir": state, "sessionId": "s-1", "resume": resume,
                "model": "a", "reasoningEffort": null, "access": "read",
                "historyDir": history,
            }))
            .unwrap()
        };
        let before = bind_session(&launch(&second, Some(&host), false), &route).unwrap();
        fs::copy(second.join("route-s-1.json"), host.join("route-s-1.json")).unwrap();
        let after = bind_session(&launch(&host, None, true), &route).unwrap();
        assert_eq!(before, after);
        let unbound = bind_session(&launch(&second, None, true), &route).unwrap();
        assert_ne!(before, unbound);
    }

    #[test]
    fn managed_chat_preserves_provider_preferences_and_scoped_affinity() {
        let mut config = CodeoxConfig::load_from_str(
            r#"
[providers.openrouter]
base_url = "https://openrouter.ai/api/v1"
wire_api = "chat_completions"
env_key = "OPENROUTER_API_KEY"
chat_reasoning_effort = "forward"

[providers.openrouter.provider]
data_collection = "deny"
zdr = true
only = ["anthropic"]
"#,
        )
        .unwrap();
        let mut route = Route {
            token: String::new(),
            alias: "openrouter/test".into(),
            upstream_model: "test".into(),
            reasoning: provider::ReasoningPolicy::default(),
            session_hint: HeaderValue::from_static("host-session-one"),
            vendor: config.vendors.remove(0),
            key: SecretKey::new("fixture-key".into()),
            client: upstream_client().unwrap(),
            secrets: Arc::default(),
        };
        let payload = json!({"model": "openrouter/test", "reasoning_effort": "high"});
        let mut incoming = HeaderMap::new();
        incoming.insert("idempotency-key", HeaderValue::from_static("retry-id"));
        incoming.insert(
            "x-session-id",
            HeaderValue::from_static("untrusted-override"),
        );
        let mut first = payload.clone();
        let headers = route.prepare_request(&mut first, &incoming).unwrap();
        assert_eq!(headers["idempotency-key"], "retry-id");
        assert!(!headers.contains_key("x-session-id"));
        assert_eq!(first["model"], "test");
        assert_eq!(first["reasoning_effort"], "high");
        assert_eq!(first["provider"]["data_collection"], "deny");
        assert_eq!(first["provider"]["zdr"], true);
        assert_eq!(first["provider"]["only"], json!(["anthropic"]));
        assert_eq!(first["cache_control"]["type"], "ephemeral");
        assert!(first["session_id"].as_str().unwrap().starts_with("ox_"));

        let mut same = payload.clone();
        route.prepare_request(&mut same, &HeaderMap::new()).unwrap();
        assert_eq!(first["session_id"], same["session_id"]);
        route.session_hint = HeaderValue::from_static("host-session-two");
        let mut different = payload;
        route.prepare_request(&mut different, &incoming).unwrap();
        assert_ne!(first["session_id"], different["session_id"]);
    }
}
