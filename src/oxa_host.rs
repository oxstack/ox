//! Private stdio launch and exact Chat Completions route used by the bundled Oxa runtime.

use crate::{
    CodeoxConfig, MAX_REQUEST_BYTES, RelayBody, RelayError, Routes, SecretKey, catalog,
    error_response, provider, read_bounded, responses_response, serve_requests, upstream_client,
};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header::AUTHORIZATION};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs, io,
    io::{BufRead, BufReader, Read},
    net::Ipv4Addr,
    os::fd::{AsFd, AsRawFd},
    os::unix::fs::MetadataExt,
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
    access: Access,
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
    vendor: provider::Vendor,
    key: SecretKey,
    client: reqwest::Client,
    secrets: Arc<Vec<String>>,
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
    let runner = std::env::current_exe()?.with_file_name("oxa-host");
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
    if selected.wire != provider::Wire::ChatCompletions {
        return Err("the Oxa route needs a Chat Completions provider".into());
    }
    let vendor = &config.vendors[selected.vendor];
    let key = vendor
        .api_key(&|name| saved.get(name))
        .ok_or_else(|| vendor.unavailable_reason())?;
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
    let route = Arc::new(Route {
        secrets: Arc::new(vec![key.expose().to_owned(), token.clone()]),
        token: format!("Bearer {token}"),
        alias: launch.model.clone(),
        upstream_model: selected.upstream_model,
        vendor: vendor.clone(),
        key,
        client: upstream_client()?,
    });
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
        "reasoning": vendor.chat.reasoning_effort == provider::ReasoningEffortPolicy::Forward
            && !selected.reasoning.supported.is_empty(),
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
        if request.method() != Method::POST || request.uri().path() != "/v1/chat/completions" {
            return error_response(StatusCode::NOT_FOUND, "unknown Oxa relay endpoint");
        }
        let (parts, body) = request.into_parts();
        let bytes = match read_bounded(body, MAX_REQUEST_BYTES).await {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
        let Ok(mut payload) = serde_json::from_slice::<Value>(&bytes) else {
            return error_response(
                StatusCode::BAD_REQUEST,
                "expected a Chat Completions request",
            );
        };
        if payload["model"].as_str() != Some(&self.alias)
            || payload["stream"].as_bool() != Some(true)
        {
            return error_response(
                StatusCode::BAD_REQUEST,
                "expected streaming for the assigned Oxa model",
            );
        }
        let body = payload
            .as_object_mut()
            .expect("validated model field requires an object");
        body.insert("model".into(), json!(self.upstream_model));
        if self.vendor.chat.max_tokens_field == provider::MaxTokensField::MaxCompletionTokens
            && let Some(limit) = body.remove("max_tokens")
        {
            body.insert("max_completion_tokens".into(), limit);
        }
        if !self.vendor.chat.include_stream_usage {
            body.remove("stream_options");
        }
        if self.vendor.chat.reasoning_effort == provider::ReasoningEffortPolicy::Drop {
            body.remove("reasoning_effort");
        }
        self.vendor.add_cache_hints(&mut payload);
        let Ok(headers) = self
            .vendor
            .inference_headers(&self.key, Some(&parts.headers))
        else {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "could not authenticate the assigned provider",
            );
        };
        match self
            .client
            .post(self.vendor.endpoint())
            .headers(headers)
            .json(&payload)
            .send()
            .await
        {
            Ok(response) => responses_response(response, &self.secrets).await,
            Err(_) => error_response(StatusCode::BAD_GATEWAY, "inference request failed"),
        }
    }
}
