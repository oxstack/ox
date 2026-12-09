//! A session link pasted into an already paired host.
//!
//! The desktop's "Copy session link" prints one canonical `iroh://<host key>`
//! origin and exactly one `#thread=<target>` fragment. This parser accepts
//! nothing else: no pairing code, no other or duplicate fragment key, no
//! query or path, and no credentials. Keeping the check here lets the phone
//! reject a link before it signs anything.
use ox_desk_core::host_protocol::Scope;
use ox_host_web::{
    client::canonical_origin,
    phone_link::{SessionTarget, session_target, session_url},
};

/// Build the canonical `iroh://<host-key>/#thread=<target>` link for a paired
/// session, matching Desktop's "Copy session link". Returns `None` when the
/// origin is not a canonical `iroh://` host address or the thread id is empty.
pub(crate) fn format(origin: &str, scope: &Scope, thread: &str) -> Option<String> {
    if thread.trim().is_empty() || thread.len() > 256 || thread.chars().any(char::is_control) {
        return None;
    }
    let canonical = canonical_origin(origin)?;
    let target = session_target(scope, thread).ok()?;
    session_url(&format!("{canonical}/"), &target).ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) origin: String,
    pub(crate) target: SessionTarget,
}

/// What a pasted clipboard value means for the host the phone shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Paste {
    /// A canonical link for the exact origin already selected.
    Current(Link),
    /// A canonical link for some other origin. The phone keeps its host.
    OtherHost(String),
    /// Anything that is not a session link this phone accepts.
    Invalid,
}

pub(crate) fn classify(text: &str, current_origin: &str) -> Paste {
    let Some(link) = parse(text) else {
        return Paste::Invalid;
    };
    if link.origin == current_origin {
        Paste::Current(link)
    } else {
        Paste::OtherHost(link.origin)
    }
}

fn parse(text: &str) -> Option<Link> {
    let (address, fragment) = text.trim().split_once('#')?;
    if fragment.is_empty() || fragment.contains('#') {
        return None;
    }
    let mut pairs = url::form_urlencoded::parse(fragment.as_bytes());
    let (name, value) = pairs.next()?;
    if name != "thread" || pairs.next().is_some() {
        return None;
    }
    // Re-encoding must reproduce the fragment byte for byte. That rejects a
    // trailing `&`, a raw `=`, a non-canonical percent escape and an encoded
    // key, all of which the desktop's serializer would have written another
    // way.
    let mut canonical = url::form_urlencoded::Serializer::new(String::new());
    canonical.append_pair("thread", &value);
    if canonical.finish() != fragment {
        return None;
    }
    Some(Link {
        origin: canonical_origin(address)?,
        target: SessionTarget::parse(&value)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{host_protocol::Scope, runtime::Route};
    use ox_host_web::phone_link::{session_target, session_url};

    const ORIGIN: &str = "iroh://5555555555555555555555555555555555555555555555555555555555555555";

    fn target() -> String {
        session_target(
            &Scope {
                project: "/fixture".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            "thread-1",
        )
        .unwrap()
    }

    /// The exact link the desktop's "Copy session link" prints.
    fn link(origin: &str, target: &str) -> String {
        session_url(&format!("{origin}/"), target).unwrap()
    }

    /// The one accepted fragment, encoded the way the desktop writes it.
    fn fragment(target: &str) -> String {
        let mut encoded = url::form_urlencoded::Serializer::new(String::new());
        encoded.append_pair("thread", target);
        encoded.finish()
    }

    #[test]
    fn accepts_a_canonical_link_for_the_current_host() {
        let target = target();
        let Paste::Current(parsed) = classify(&link(ORIGIN, &target), ORIGIN) else {
            panic!("canonical link was rejected");
        };
        assert_eq!(parsed.origin, ORIGIN);
        assert_eq!(parsed.target.as_str(), target);
        assert_eq!(parsed.target.thread(), "thread-1");
        // The digest itself is URL-safe and decodes to a canonical target.
        assert!(parsed.target.as_str().contains('~'));
        // A trailing newline is what a phone clipboard usually carries.
        assert!(matches!(
            classify(&format!("{}\n", link(ORIGIN, &target)), ORIGIN),
            Paste::Current(_)
        ));
    }

    #[test]
    fn a_link_for_another_host_is_named_and_the_current_host_is_kept() {
        let other = "iroh://6666666666666666666666666666666666666666666666666666666666666666";
        assert_eq!(
            classify(&link(other, &target()), ORIGIN),
            Paste::OtherHost(other.into())
        );
    }

    #[test]
    fn rejects_anything_but_a_canonical_host_key_thread_fragment() {
        let target = target();
        let encoded = fragment(&target);
        let texts = [
            String::new(),
            // A Tailscale link from before OX reached hosts by their key.
            format!("https://studio.fixture.ts.net/#{encoded}"),
            link(ORIGIN, &target).replace("iroh://", "https://"),
            link(ORIGIN, &target).to_uppercase(),
            format!("iroh://user@{}/#{encoded}", &ORIGIN[7..]),
            format!("{ORIGIN}:443/#{encoded}"),
            format!("{}/#{encoded}", &ORIGIN[..ORIGIN.len() - 1]),
            format!("{ORIGIN}/project#{encoded}"),
            format!("{ORIGIN}/?view=1#{encoded}"),
            format!("{ORIGIN}/#pair=0123456789AB&{encoded}"),
            format!("{ORIGIN}/#thread=thread-1"),
            format!("{ORIGIN}/#{encoded}&{encoded}"),
            format!("{ORIGIN}/#{encoded}&unknown=1"),
            format!("{ORIGIN}/#{encoded}&"),
            format!("{ORIGIN}/#unknown={target}"),
            format!("{ORIGIN}/#pair=0123456789AB"),
            format!("{ORIGIN}/#"),
            format!("{ORIGIN}/#thread="),
            format!(
                "{ORIGIN}/#{}",
                fragment(&format!("thread-1~{}", "a".repeat(42)))
            ),
            format!("{ORIGIN}/#{}", fragment(&format!("~{}", "a".repeat(43)))),
            format!("{ORIGIN}/#thread=~{}", "a".repeat(43)),
            // The serializer writes `=` as `%3D`; a raw one is not canonical.
            format!("{ORIGIN}/#thread=a=b~{}", "a".repeat(43)),
            // `%41` decodes to `A` but the serializer writes `A` literally.
            format!(
                "{ORIGIN}/#{}",
                encoded.replacen("thread=thread", "thread=%74hread", 1)
            ),
        ];
        for (index, text) in texts.into_iter().enumerate() {
            assert_eq!(
                classify(&text, ORIGIN),
                Paste::Invalid,
                "accepted {text} at {index}"
            );
        }
    }

    #[test]
    fn formats_canonical_session_link_that_round_trips_through_classify() {
        let scope = Scope {
            project: "/fixture/repo".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let url = format(ORIGIN, &scope, "thread-42").expect("canonical session link");
        assert!(url.starts_with(&format!("{ORIGIN}/#thread=thread-42")));
        let Paste::Current(parsed) = classify(&url, ORIGIN) else {
            panic!("formatted link did not classify as Current: {url}");
        };
        assert_eq!(parsed.origin, ORIGIN);
        assert_eq!(parsed.target.thread(), "thread-42");

        // Rejects non-iroh origins and empty or control-character thread ids.
        assert!(format("https://studio.example.test", &scope, "thread-42").is_none());
        assert!(format(ORIGIN, &scope, "").is_none());
        assert!(format(ORIGIN, &scope, "   ").is_none());
        assert!(format(ORIGIN, &scope, "bad\nthread").is_none());
    }
}
