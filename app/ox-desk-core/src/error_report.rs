//! Diagnostic text shared by the Desktop and Mobile error actions.
use crate::host_protocol::HostInfo;
use regex::Regex;
use std::{borrow::Cow, path::PathBuf, sync::LazyLock};

#[derive(Clone)]
pub struct ErrorReport {
    message: String,
    location: String,
    project: Option<PathBuf>,
}

impl ErrorReport {
    pub fn new(message: &str, location: &str, project: Option<PathBuf>) -> Self {
        Self {
            message: redact(message).into_owned(),
            location: redact(location).into_owned(),
            project,
        }
    }

    pub fn project(&self) -> Option<&std::path::Path> {
        self.project.as_deref()
    }

    pub fn prompt(&self, client: Option<(&str, &str)>, host: Option<&HostInfo>) -> String {
        let mut prompt = format!("Where it appeared: {}\n", self.location);
        if let Some((version, platform)) = client {
            prompt.push_str(&format!(
                "OX client version: {version}\nClient platform: {platform}\n"
            ));
        }
        if let Some(host) = host {
            prompt.push_str(&format!("OX host version: {}\n", redact(&host.version)));
            if let Some(resources) = &host.resources {
                prompt.push_str(&format!(
                    "Host platform: {} ({})\n",
                    redact(&resources.os),
                    redact(&resources.arch)
                ));
            }
        }
        prompt.push_str(&format!(
            "\nError message:\n{}\n\nHelp me fix this on this machine. Explain what you'll change before running commands that need sudo or change system settings.",
            self.message
        ));
        prompt
    }
}

// Relay errors already scrub configured credentials. Other errors can come from
// arbitrary clients and tools, so also scrub credential syntax at the UI boundary.
pub fn redact(text: &str) -> Cow<'_, str> {
    static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
        )
        .unwrap()
    });
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ix)
            \b(?:cookie|set-cookie)\s*:[^\r\n]+
            | \b[a-z][a-z0-9+.-]*://[^\s/]+:[^\s/@]+@
            | (?: \b(?:[\w.-]*[_-])?(?:api[\x20_-]?key|(?:access|refresh|auth|session|id)[\x20_-]?token|token|password|passwd|client[\x20_-]?secret|secret[\x20_-]?key|authorization|x-auth-token|credential|secret|signature|pairing[\x20_-]?code)['"]?\s*[:=]\s*
                | --(?:api-key|token|password|client-secret)\s+
                | \b(?:bearer|basic)\s+ )
              (?: "(?:\\.|[^"\\])*" | '(?:\\.|[^'\\])*' | (?:bearer|basic)\s+[^\s,;}&]+ | [^\s,;}&]+ )
            | \b(?:sk[-_]|rk[-_]|gh[pousr]_|github_pat_|xox[baprs]-|AIza|AKIA|ASIA|ya29\.|hf_|npm_|glpat-|oxp_)[a-z0-9_-]{8,}
            | \beyJ[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+\b
            "#,
        )
        .unwrap()
    });
    let text = PRIVATE_KEY.replace_all(text, "[redacted]");
    match CREDENTIAL.replace_all(&text, "[redacted]") {
        Cow::Borrowed(_) => text,
        Cow::Owned(redacted) => Cow::Owned(redacted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_keeps_diagnostic_text_and_names_the_action() {
        let error =
            "Location Services are off.\nRun gsettings set org.gnome.system.location enabled true.";
        let location = "Settings → Appearance & input → Weather → Use my location";
        let report = ErrorReport::new(error, location, None);
        let prompt = report.prompt(Some(("1.2.3", "linux")), None);
        assert!(prompt.contains(location));
        assert!(prompt.contains(error));
        assert!(prompt.contains("OX client version: 1.2.3\nClient platform: linux"));
        assert!(prompt.ends_with("commands that need sudo or change system settings."));
        assert!(report.project().is_none());
    }

    #[test]
    fn report_excludes_credentials_from_provider_output() {
        let error = concat!(
            "HTTP 401: sk-proj-fake0123456789\n",
            "Authorization: Bearer another-opaque-value\n",
            r#"{"api_key":"a quoted opaque value","refresh_token":"opaque-value"}"#,
            "\n",
            "OPENAI_API_KEY=an-unprefixed-key\n",
            "Cookie: first=browser-cookie; second=another-cookie\n",
            "command --api-key raw-argument\n",
            r#"{"client_secret":"escaped"value"}"#,
            "\n",
            "https://person:url-password@example.test?token=query-value\n",
            "-----BEGIN PRIVATE KEY-----\nprivate-material\n-----END PRIVATE KEY-----",
        );
        let prompt = ErrorReport::new(error, "Settings", None).prompt(None, None);
        assert!(prompt.contains("HTTP 401: [redacted]"));
        for secret in [
            "sk-proj",
            "another-opaque-value",
            "a quoted opaque value",
            "opaque-value",
            "an-unprefixed-key",
            "url-password",
            "browser-cookie",
            "another-cookie",
            "raw-argument",
            "escaped",
            "query-value",
            "private-material",
        ] {
            assert!(!prompt.contains(secret), "leaked {secret}");
        }
    }
}
