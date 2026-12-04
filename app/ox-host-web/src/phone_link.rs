//! The same scoped target is used by phone notifications and desktop session links.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ox_desk_core::{host_protocol::Scope, runtime::Billing};
use sha2::{Digest, Sha256};
use std::io;

/// A parsed session target from an invitation fragment: `<thread>~<digest>`.
///
/// The digest is the canonical unpadded base64url SHA256 that
/// [`session_target`] computes for the same scope and thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTarget(String);

impl SessionTarget {
    pub fn parse(value: &str) -> Option<Self> {
        let (thread, digest) = value.rsplit_once('~')?;
        if thread.trim().is_empty()
            || thread.len() > 256
            || thread.chars().any(char::is_control)
            || !canonical_sha256(digest)
        {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn thread(&self) -> &str {
        // `parse` and `session_target` both put the digest after the last `~`.
        self.0
            .rsplit_once('~')
            .map_or(&self.0, |(thread, _)| thread)
    }
}

fn canonical_sha256(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32 && URL_SAFE_NO_PAD.encode(bytes) == value)
}

/// An invitation's strictly parsed `#pair=` fragment.
pub struct Invitation {
    pub origin: String,
    pub code: String,
    pub target: Option<SessionTarget>,
}

/// Parse the origin and the one accepted invitation fragment.
///
/// The fragment is the URL fragment after `#`: either `pair=<code>` alone or
/// exactly `pair=<code>&thread=<target>`. Unknown or duplicate parameters,
/// a raw thread id, and an ask suffix are rejected without reading or logging
/// any other part of the link.
pub fn parse_invitation(address: &str, manual: &str) -> io::Result<Invitation> {
    let text = address.trim();
    let (address, fragment) = match text.split_once('#') {
        Some((address, fragment)) => (address.trim(), Some(parse_fragment(fragment)?)),
        None => (text, None),
    };
    let manual = manual.trim();
    let code = match (&fragment, manual.is_empty()) {
        (Some(fragment), true) => fragment.0.clone(),
        (Some(_), false) => {
            return Err(io::Error::other(
                "Paste one invitation link or enter the host URL and code.",
            ));
        }
        (None, _) => crate::pairing::normalize_code(manual)?,
    };
    let target = fragment.and_then(|fragment| fragment.1);
    if address.starts_with(crate::pairing::IROH_SCHEME) {
        let origin = crate::pairing::iroh_origin(address)
            .ok_or_else(|| io::Error::other("Enter the host key printed by ox host pair."))?;
        return Ok(Invitation {
            origin,
            code,
            target,
        });
    }
    let raw = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let normalized = raw.trim_end_matches('/');
    let normalized = normalized.strip_suffix(":443").unwrap_or(normalized);
    let mut origin = crate::pairing::origin(normalized).ok_or_else(|| {
        io::Error::other("Enter the HTTPS .ts.net address printed by ox host pair.")
    })?;
    if text.split_once('#').is_none()
        && !address
            .trim_end_matches('/')
            .trim_start_matches("https://")
            .contains(':')
    {
        origin.push_str(":8443");
    }
    Ok(Invitation {
        origin,
        code,
        target,
    })
}

fn parse_fragment(fragment: &str) -> io::Result<(String, Option<SessionTarget>)> {
    let mut pair = None;
    let mut thread = None;
    for (name, value) in url::form_urlencoded::parse(fragment.as_bytes()) {
        let slot = match name.as_ref() {
            "pair" => &mut pair,
            "thread" => &mut thread,
            _ => {
                return Err(io::Error::other(
                    "Paste one invitation link or enter the host URL and code.",
                ));
            }
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(io::Error::other(
                "Paste one invitation link or enter the host URL and code.",
            ));
        }
    }
    let code = crate::pairing::normalize_code(
        pair.as_deref()
            .ok_or_else(|| io::Error::other("The invitation link has no pairing code."))?,
    )?;
    let target = match thread {
        Some(thread) => Some(SessionTarget::parse(&thread).ok_or_else(|| {
            io::Error::other("The invitation link names an invalid conversation.")
        })?),
        None => None,
    };
    Ok((code, target))
}

pub fn session_target(scope: &Scope, thread: &str) -> io::Result<String> {
    let alias = match &scope.route.billing {
        Billing::Subscription => None,
        Billing::Api(alias) => Some(alias.as_str()),
    };
    let identity = serde_json::to_vec(&(&scope.project, scope.route.runtime, alias, thread))?;
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(identity));
    Ok(format!("{thread}~{hash}"))
}

pub fn session_url(url: &str, target: &str) -> io::Result<String> {
    let mut link = url::Url::parse(url).map_err(io::Error::other)?;
    let mut fragment = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in url::form_urlencoded::parse(link.fragment().unwrap_or_default().as_bytes())
    {
        if name != "thread" {
            fragment.append_pair(&name, &value);
        }
    }
    fragment.append_pair("thread", target);
    link.set_fragment(Some(&fragment.finish()));
    Ok(link.to_string())
}

pub fn invitation_link(url: &str, target: &str) -> io::Result<(String, String)> {
    let link = session_url(url, target)?;
    let svg = qrcode::QrCode::new(link.as_str())
        .map_err(io::Error::other)?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .build();
    Ok((link, svg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;

    #[test]
    fn a_host_key_invitation_parses_like_a_serve_one() {
        let origin = format!("iroh://{}", "0a".repeat(32));
        let code = "A".repeat(43);
        let link = format!("{origin}/#pair={code}");
        let parsed = parse_invitation(&link, "").unwrap();
        assert_eq!(
            (parsed.origin.as_str(), parsed.code.as_str()),
            (origin.as_str(), code.as_str())
        );
        let manual = parse_invitation(&origin, "c7h6-6aaw-26ms").unwrap();
        assert_eq!(
            (manual.origin.as_str(), manual.code.as_str()),
            (origin.as_str(), "C7H66AAW26MS")
        );
        // A conversation target rides on the same link either way.
        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread").unwrap();
        let with_thread = session_url(&link, &target).unwrap();
        let parsed = parse_invitation(&with_thread, "").unwrap();
        assert_eq!(parsed.origin, origin);
        assert_eq!(
            parsed.target.as_ref().map(|t| t.as_str()),
            Some(target.as_str())
        );
        assert_eq!(
            crate::serve::session_url(&origin, "thread").as_deref(),
            Some(format!("{origin}#thread=thread").as_str())
        );
        for refused in [
            format!(
                "{}/#pair={code}",
                origin.to_uppercase().replace("IROH", "iroh")
            ),
            format!("{}#pair={code}", &origin[..origin.len() - 2]),
            format!("{origin}/path#pair={code}"),
        ] {
            assert!(parse_invitation(&refused, "").is_err(), "{refused}");
        }
    }

    #[test]
    fn paired_session_fragment_accepts_both_orders() {
        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread").unwrap();
        let code = "0123456789AB";
        let address = format!("https://studio.fixture.ts.net:8443/#thread={target}&pair={code}");
        let invitation = parse_invitation(&address, "").unwrap();
        assert_eq!(invitation.code, code);
        assert_eq!(invitation.target.unwrap().as_str(), target);
    }

    #[test]
    fn invitation_carries_the_same_scoped_target_as_push() {
        let mut scope = Scope {
            project: "/payments".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread").unwrap();
        scope.route = Route::codex_api("example/model".into());
        assert_ne!(session_target(&scope, "thread").unwrap(), target);
        let (url, svg) =
            invitation_link("https://studio.fixture.ts.net/#pair=fixture", &target).unwrap();
        let url = url::Url::parse(&url).unwrap();
        let args: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(url.fragment().unwrap().as_bytes()).collect();
        assert_eq!(args.get("pair").unwrap(), "fixture");
        assert_eq!(args.get("thread").unwrap(), &target);
        assert!(svg.contains("<svg"));
    }

    #[test]
    fn session_target_is_a_canonical_thread_and_sha256_pair() {
        let scope = Scope {
            project: "/payments".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread-1").unwrap();
        let parsed = SessionTarget::parse(&target).unwrap();
        assert_eq!(parsed.as_str(), target);
        assert_eq!(parsed.thread(), "thread-1");
        assert!(SessionTarget::parse("thread-1").is_none());
        assert!(SessionTarget::parse("~").is_none());
        assert!(SessionTarget::parse(&format!("thread~{}", "a".repeat(42))).is_none());
        assert!(SessionTarget::parse(&format!("thread~{}", "a".repeat(44))).is_none());
        assert!(SessionTarget::parse(&format!("thread~{}", "a".repeat(42) + "!")).is_none());
        assert!(SessionTarget::parse(&format!("thread~{}", "a".repeat(42) + "\n")).is_none());
        // The last character of a 32-byte SHA256 digest encodes two padding
        // bits. A string that decodes to 32 bytes but does not re-encode to
        // itself is not canonical.
        let mut noncanonical = target.clone();
        noncanonical.pop();
        // Index 1 has its low padding bits set, so it never re-encodes to
        // itself as the final character of a 32-byte digest.
        noncanonical.push('B');
        assert!(SessionTarget::parse(&noncanonical).is_none());
    }

    #[test]
    fn invitation_fragment_accepts_pair_only_and_one_pair_with_thread() {
        let scope = Scope {
            project: "/payments".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread-1").unwrap();
        let parsed = parse_invitation(
            &format!(
                "https://host.tail.ts.net/#pair={}&thread={target}",
                "a".repeat(43)
            ),
            "",
        )
        .unwrap();
        assert_eq!(parsed.origin, "https://host.tail.ts.net");
        assert_eq!(parsed.code, "a".repeat(43));
        assert_eq!(parsed.target.unwrap().as_str(), target);

        let parsed = parse_invitation("https://host.tail.ts.net/#pair=0123-4567-89AB", "").unwrap();
        assert_eq!(parsed.code, "0123456789AB");
        assert!(parsed.target.is_none());
    }

    #[test]
    fn invitation_fragment_rejects_unknown_duplicate_raw_and_ask_parameters() {
        let scope = Scope {
            project: "/payments".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let target = session_target(&scope, "thread-1").unwrap();
        let digest = target.rsplit_once('~').unwrap().1;
        let code = "a".repeat(43);
        for fragment in [
            format!("pair={code}&thread={target}&ask=1"),
            format!("pair={code}&pair={code}"),
            format!("pair={code}&thread={target}&thread={target}"),
            format!("pair={code}&thread=thread-1"),
            format!("pair={code}&thread=thread-1~{}", "a".repeat(43)),
            format!("pair={code}&thread=~{digest}"),
            format!("pair={code}&thread={target}~ask"),
            format!("thread={target}"),
            "pair=".into(),
            "pair=0123-4567-89AB&unknown=1".into(),
        ] {
            assert!(
                parse_invitation(&format!("https://host.tail.ts.net/#{fragment}"), "").is_err(),
                "accepted {fragment}"
            );
        }
    }
}
