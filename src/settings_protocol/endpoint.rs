//! Pure endpoint normalization, `/v1` path toggling, and companion-endpoint suggestions
//! shared by the CLI helper and native desktop settings UI.

use std::net::IpAddr;

/// Supported upstream wire formats in display order.
pub const WIRE_CHOICES: [&str; 3] = ["responses", "chat_completions", "anthropic_messages"];

#[allow(dead_code)] // Used by desktop UI and tests.
pub fn wire_label(wire: &str) -> &'static str {
    match wire {
        "responses" => "OpenAI Responses",
        "chat_completions" => "OpenAI Chat Completions",
        "anthropic_messages" => "Anthropic Messages",
        _ => "API",
    }
}

#[allow(dead_code)] // Used by desktop UI and tests.
pub fn wire_short_label(wire: &str) -> &'static str {
    match wire {
        "responses" => "Responses",
        "chat_completions" => "Chat Completions",
        "anthropic_messages" => "Messages",
        _ => "API",
    }
}

#[allow(dead_code)] // Used by desktop UI and tests.
pub fn default_env_key(id: &str) -> String {
    let mut name = String::new();
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    if name.is_empty() {
        name.push_str("PROVIDER");
    }
    if name.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name.push_str("_API_KEY");
    name
}

/// Derive a companion provider ID for another wire format on the same service.
#[allow(dead_code)] // Used by desktop UI and tests.
pub fn route_id_for_wire(base_id: &str, wire: &str) -> String {
    let stem = base_id
        .strip_suffix("-messages")
        .or_else(|| base_id.strip_suffix("-chat"))
        .or_else(|| base_id.strip_suffix("-responses"))
        .filter(|s| !s.is_empty())
        .unwrap_or(base_id);
    let stem = if stem.is_empty() { "provider" } else { stem };
    let suffix = match wire {
        "anthropic_messages" => "-messages",
        "chat_completions" => "-chat",
        _ => "-responses",
    };
    let limit = 64usize.saturating_sub(suffix.len());
    format!("{}{suffix}", &stem[..stem.len().min(limit)])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub authority: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
}

impl ParsedUrl {
    pub fn origin_key(&self) -> (String, String, u16) {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        (
            self.scheme.clone(),
            self.host.clone(),
            self.port.unwrap_or(default_port),
        )
    }

    pub fn format_with_path(&self, path: &str) -> String {
        if path.is_empty() || path == "/" {
            format!("{}://{}", self.scheme, self.authority)
        } else if path.starts_with('/') {
            format!("{}://{}{path}", self.scheme, self.authority)
        } else {
            format!("{}://{}/{path}", self.scheme, self.authority)
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Parse a safe HTTP(S) provider URL without credentials, query, or fragment.
pub fn parse_provider_url(raw: &str) -> Option<ParsedUrl> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#'))
    {
        return None;
    }
    let (scheme_raw, rest) = raw.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http") {
        return None;
    }
    let (authority_raw, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority_raw.is_empty() || authority_raw.contains('@') {
        return None;
    }
    let (host, port) = if let Some(after_open) = authority_raw.strip_prefix('[') {
        let (addr, tail) = after_open.split_once(']')?;
        let host = format!("[{}]", addr.to_ascii_lowercase());
        let port = if tail.is_empty() {
            None
        } else {
            let port_str = tail.strip_prefix(':')?;
            Some(port_str.parse::<u16>().ok()?)
        };
        (host, port)
    } else if let Some((h, port_str)) = authority_raw.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return None;
        }
        (h.to_ascii_lowercase(), Some(port_str.parse::<u16>().ok()?))
    } else {
        (authority_raw.to_ascii_lowercase(), None)
    };
    if host.is_empty() {
        return None;
    }
    if scheme == "http" && !is_loopback_host(&host) {
        return None;
    }
    let authority = match port {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let path = path_raw.trim_end_matches('/').to_owned();
    Some(ParsedUrl {
        scheme,
        authority,
        host,
        port,
        path,
    })
}

/// Whether two provider URLs point to the exact same origin (scheme, host, and port).
#[allow(dead_code)] // Used by desktop UI and tests.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (parse_provider_url(a), parse_provider_url(b)) {
        (Some(left), Some(right)) => left.origin_key() == right.origin_key(),
        _ => false,
    }
}

/// Return the Alibaba OpenAI-compatible base path (without `/models`) for a documented host.
pub fn alibaba_chat_base_path(host: &str) -> Option<&'static str> {
    Some(match host {
        "coding-intl.dashscope.aliyuncs.com" => "/v1",
        "dashscope.aliyuncs.com"
        | "dashscope-intl.aliyuncs.com"
        | "dashscope-us.aliyuncs.com"
        | "cn-hongkong.dashscope.aliyuncs.com" => "/compatible-mode/v1",
        host if host.ends_with(".maas.aliyuncs.com") => "/compatible-mode/v1",
        _ => return None,
    })
}

fn is_openrouter_host(host: &str) -> bool {
    host == "openrouter.ai" || host.ends_with(".openrouter.ai")
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Fields read by desktop UI and tests.
pub struct NormalizedEndpoint {
    pub base_url: String,
    pub wire_api: String,
    pub models_url: Option<String>,
    pub anthropic_version: Option<String>,
    pub url_changed: bool,
    pub wire_changed: bool,
}

/// Normalize pasted full inference URLs (`/chat/completions`, `/messages`, `/responses`,
/// `/models`) and known hosted provider paths without touching intentional custom base paths.
#[allow(dead_code)] // Used by desktop UI and tests.
pub fn normalize_endpoint(raw: &str, current_wire: &str) -> Option<NormalizedEndpoint> {
    let parsed = parse_provider_url(raw)?;
    let default_wire = if WIRE_CHOICES.contains(&current_wire) {
        current_wire
    } else {
        "responses"
    };
    let mut path = parsed.path.as_str();
    let mut wire = default_wire;
    let mut explicit_wire = false;

    if let Some(base) = path.strip_suffix("/chat/completions") {
        path = base;
        wire = "chat_completions";
        explicit_wire = true;
    } else if let Some(base) = path.strip_suffix("/messages") {
        path = base;
        wire = "anthropic_messages";
        explicit_wire = true;
    } else if let Some(base) = path.strip_suffix("/responses") {
        path = base;
        wire = "responses";
        explicit_wire = true;
    } else if let Some(base) = path.strip_suffix("/models") {
        path = base;
    }

    let mut models_url = None;
    let mut anthropic_version = None;
    let mut normalized_path = path.to_owned();

    if parsed.scheme == "https" && parsed.port.is_none() {
        if parsed.host == "api.anthropic.com" {
            if normalized_path.is_empty() {
                normalized_path = "/v1".to_owned();
            }
            if !explicit_wire {
                wire = "anthropic_messages";
            }
            if wire == "anthropic_messages" {
                anthropic_version = Some("2026-10-21".to_owned());
            }
        } else if parsed.host == "api.openai.com" {
            if normalized_path.is_empty() {
                normalized_path = "/v1".to_owned();
            }
            if !explicit_wire && !matches!(wire, "responses" | "chat_completions") {
                wire = "responses";
            }
        } else if is_openrouter_host(&parsed.host) {
            if normalized_path.is_empty() || normalized_path == "/api" {
                normalized_path = "/api/v1".to_owned();
            }
        } else if parsed.host == "opencode.ai" {
            match normalized_path.as_str() {
                "/inference/go/openai" | "/inference/go/openai/v1" => {
                    normalized_path = "/inference/go/openai/v1".to_owned();
                    if !explicit_wire {
                        wire = "chat_completions";
                    }
                    models_url = Some("https://opencode.ai/inference/go/v1/models".to_owned());
                }
                "/inference/go/anthropic" | "/inference/go/anthropic/v1" => {
                    normalized_path = "/inference/go/anthropic/v1".to_owned();
                    if !explicit_wire {
                        wire = "anthropic_messages";
                    }
                    models_url = Some("https://opencode.ai/inference/go/v1/models".to_owned());
                }
                _ => {}
            }
        } else if parsed.host.ends_with(".aliyuncs.com") {
            match normalized_path.as_str() {
                "/apps/anthropic" | "/apps/anthropic/v1" => {
                    normalized_path = "/apps/anthropic/v1".to_owned();
                    if !explicit_wire {
                        wire = "anthropic_messages";
                    }
                }
                "/compatible-mode" | "/compatible-mode/v1" => {
                    normalized_path = "/compatible-mode/v1".to_owned();
                    if !explicit_wire {
                        wire = "chat_completions";
                    }
                }
                "" => {
                    if let Some(base) = alibaba_chat_base_path(&parsed.host) {
                        normalized_path = base.to_owned();
                        if !explicit_wire {
                            wire = "chat_completions";
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Also normalize generic `/apps/anthropic` (without `/v1`) on any host when
    // targeting Anthropic Messages, matching `src/setup.rs::infer_connection`.
    if normalized_path.ends_with("/apps/anthropic") {
        normalized_path.push_str("/v1");
        if !explicit_wire {
            wire = "anthropic_messages";
        }
    } else if normalized_path.ends_with("/compatible-mode/v1") && !explicit_wire {
        wire = "chat_completions";
    }

    let base_url = parsed.format_with_path(&normalized_path);
    let url_changed = base_url != raw.trim().trim_end_matches('/');
    let wire_changed = wire != current_wire;

    Some(NormalizedEndpoint {
        base_url,
        wire_api: wire.to_owned(),
        models_url,
        anthropic_version,
        url_changed,
        wire_changed,
    })
}

/// Toggle a trailing `/v1` segment on the exact same origin.
pub fn toggle_v1_url(raw: &str) -> Option<String> {
    let parsed = parse_provider_url(raw)?;
    let next_path = if let Some(stripped) = parsed.path.strip_suffix("/v1") {
        stripped.to_owned()
    } else {
        format!("{}/v1", parsed.path)
    };
    Some(parsed.format_with_path(&next_path))
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Fields read by desktop UI and tests.
pub struct CompanionSuggestion {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub wire_api: String,
    pub env_key: String,
    pub models_url: Option<String>,
    pub anthropic_version: Option<String>,
}

/// Suggest a companion provider route for another wire protocol on the same service
/// (for example adding Anthropic Messages alongside OpenAI on Alibaba, OpenRouter,
/// OpenCode Go, or a self-hosted gateway).
#[allow(dead_code)] // Used by desktop UI and tests.
pub fn companion_suggestion(
    primary_id: &str,
    primary_name: &str,
    primary_base_url: &str,
    primary_env_key: &str,
    target_wire: &str,
) -> CompanionSuggestion {
    let id = route_id_for_wire(primary_id.trim(), target_wire);
    let name = primary_name.trim().to_owned();
    let mut base_url = primary_base_url.trim().trim_end_matches('/').to_owned();
    let mut models_url = None;
    let mut anthropic_version = None;

    if let Some(parsed) = parse_provider_url(&base_url)
        && parsed.scheme == "https"
        && parsed.port.is_none()
    {
        if parsed.host.ends_with(".aliyuncs.com") {
            if target_wire == "anthropic_messages" {
                base_url = parsed.format_with_path("/apps/anthropic/v1");
            } else if let Some(chat_path) = alibaba_chat_base_path(&parsed.host) {
                base_url = parsed.format_with_path(chat_path);
            }
        } else if parsed.host == "opencode.ai" && parsed.path.starts_with("/inference/go/") {
            base_url = if target_wire == "anthropic_messages" {
                parsed.format_with_path("/inference/go/anthropic/v1")
            } else {
                parsed.format_with_path("/inference/go/openai/v1")
            };
            models_url = Some("https://opencode.ai/inference/go/v1/models".to_owned());
        } else if is_openrouter_host(&parsed.host) {
            base_url = parsed.format_with_path("/api/v1");
        } else if parsed.host == "api.anthropic.com" && target_wire == "anthropic_messages" {
            base_url = parsed.format_with_path("/v1");
            anthropic_version = Some("2026-10-21".to_owned());
        }
    }

    let primary_trimmed = primary_base_url.trim().trim_end_matches('/');
    let env_key = if !primary_env_key.trim().is_empty() && base_url == primary_trimmed {
        primary_env_key.trim().to_owned()
    } else {
        default_env_key(&id)
    };

    CompanionSuggestion {
        id,
        name,
        base_url,
        wire_api: target_wire.to_owned(),
        env_key,
        models_url,
        anthropic_version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_full_inference_and_catalog_suffixes() {
        let chat =
            normalize_endpoint("https://api.example.com/v1/chat/completions", "responses").unwrap();
        assert_eq!(chat.base_url, "https://api.example.com/v1");
        assert_eq!(chat.wire_api, "chat_completions");
        assert!(chat.url_changed);
        assert!(chat.wire_changed);

        let messages =
            normalize_endpoint("https://api.example.com/v1/messages", "chat_completions").unwrap();
        assert_eq!(messages.base_url, "https://api.example.com/v1");
        assert_eq!(messages.wire_api, "anthropic_messages");

        let responses =
            normalize_endpoint("https://api.example.com/v1/responses", "chat_completions").unwrap();
        assert_eq!(responses.base_url, "https://api.example.com/v1");
        assert_eq!(responses.wire_api, "responses");

        let models =
            normalize_endpoint("https://api.example.com/v1/models", "chat_completions").unwrap();
        assert_eq!(models.base_url, "https://api.example.com/v1");
        assert_eq!(models.wire_api, "chat_completions");
    }

    #[test]
    fn normalizes_known_provider_paths_and_leaves_custom_base_paths_intact() {
        let alibaba_anth = normalize_endpoint(
            "https://dashscope-intl.aliyuncs.com/apps/anthropic",
            "chat_completions",
        )
        .unwrap();
        assert_eq!(
            alibaba_anth.base_url,
            "https://dashscope-intl.aliyuncs.com/apps/anthropic/v1"
        );
        assert_eq!(alibaba_anth.wire_api, "anthropic_messages");

        let alibaba_chat = normalize_endpoint(
            "https://dashscope-intl.aliyuncs.com/compatible-mode",
            "responses",
        )
        .unwrap();
        assert_eq!(
            alibaba_chat.base_url,
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(alibaba_chat.wire_api, "chat_completions");

        let openrouter = normalize_endpoint("https://eu.openrouter.ai/api", "responses").unwrap();
        assert_eq!(openrouter.base_url, "https://eu.openrouter.ai/api/v1");
        assert_eq!(openrouter.wire_api, "responses");

        let opencode = normalize_endpoint(
            "https://opencode.ai/inference/go/anthropic",
            "chat_completions",
        )
        .unwrap();
        assert_eq!(
            opencode.base_url,
            "https://opencode.ai/inference/go/anthropic/v1"
        );
        assert_eq!(opencode.wire_api, "anthropic_messages");
        assert_eq!(
            opencode.models_url.as_deref(),
            Some("https://opencode.ai/inference/go/v1/models")
        );

        // Intentional custom non-/v1 path is preserved untouched.
        let custom = normalize_endpoint("https://gateway.example/api", "chat_completions").unwrap();
        assert_eq!(custom.base_url, "https://gateway.example/api");
        assert!(!custom.url_changed);
        assert!(!custom.wire_changed);

        // An explicitly selected Chat Completions protocol on OpenAI's base URL is preserved.
        let openai_chat =
            normalize_endpoint("https://api.openai.com/v1", "chat_completions").unwrap();
        assert_eq!(openai_chat.base_url, "https://api.openai.com/v1");
        assert_eq!(openai_chat.wire_api, "chat_completions");
        assert!(!openai_chat.url_changed);
        assert!(!openai_chat.wire_changed);
    }

    #[test]
    fn toggles_v1_on_same_origin_both_directions() {
        assert_eq!(
            toggle_v1_url("https://api.example.com").as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(
            toggle_v1_url("https://api.example.com/v1").as_deref(),
            Some("https://api.example.com")
        );
        assert_eq!(
            toggle_v1_url("https://api.example.com/api").as_deref(),
            Some("https://api.example.com/api/v1")
        );
        assert_eq!(
            toggle_v1_url("https://api.example.com/api/v1").as_deref(),
            Some("https://api.example.com/api")
        );
        assert_eq!(
            toggle_v1_url("http://127.0.0.1:8080/v1").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert!(toggle_v1_url("http://remote.example.com/v1").is_none());
    }

    #[test]
    fn suggests_companion_endpoints_for_alibaba_openrouter_opencode_and_custom() {
        let alibaba_messages = companion_suggestion(
            "alibaba",
            "Alibaba Cloud",
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            "ALIBABA_API_KEY",
            "anthropic_messages",
        );
        assert_eq!(alibaba_messages.id, "alibaba-messages");
        assert_eq!(
            alibaba_messages.base_url,
            "https://dashscope-intl.aliyuncs.com/apps/anthropic/v1"
        );
        assert_eq!(alibaba_messages.env_key, "ALIBABA_MESSAGES_API_KEY");

        let alibaba_chat = companion_suggestion(
            "alibaba-messages",
            "Alibaba Cloud",
            "https://coding-intl.dashscope.aliyuncs.com/apps/anthropic/v1",
            "ALIBABA_MESSAGES_API_KEY",
            "chat_completions",
        );
        assert_eq!(alibaba_chat.id, "alibaba-chat");
        assert_eq!(
            alibaba_chat.base_url,
            "https://coding-intl.dashscope.aliyuncs.com/v1"
        );
        assert_eq!(alibaba_chat.env_key, "ALIBABA_CHAT_API_KEY");

        let openrouter_messages = companion_suggestion(
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            "anthropic_messages",
        );
        assert_eq!(openrouter_messages.id, "openrouter-messages");
        assert_eq!(openrouter_messages.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(openrouter_messages.env_key, "OPENROUTER_API_KEY");

        let opencode_messages = companion_suggestion(
            "opencode-go",
            "OpenCode Go",
            "https://opencode.ai/inference/go/openai/v1",
            "OPENCODE_API_KEY",
            "anthropic_messages",
        );
        assert_eq!(opencode_messages.id, "opencode-go-messages");
        assert_eq!(
            opencode_messages.base_url,
            "https://opencode.ai/inference/go/anthropic/v1"
        );
        assert_eq!(
            opencode_messages.models_url.as_deref(),
            Some("https://opencode.ai/inference/go/v1/models")
        );
        assert_eq!(opencode_messages.env_key, "OPENCODE_GO_MESSAGES_API_KEY");
    }

    #[test]
    fn rejects_credentials_queries_fragments_and_remote_http() {
        for bad in [
            "http://example.com/v1",
            "https://user:pass@example.com/v1",
            "https://example.com/v1?key=1",
            "https://example.com/v1#frag",
            "file:///etc/passwd",
        ] {
            assert!(parse_provider_url(bad).is_none(), "{bad} must be rejected");
        }
        assert!(same_origin(
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
            "https://dashscope-intl.aliyuncs.com/apps/anthropic/v1"
        ));
        assert!(!same_origin(
            "https://openrouter.ai/api/v1",
            "https://eu.openrouter.ai/api/v1"
        ));
    }
}
