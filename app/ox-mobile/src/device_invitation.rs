use ox_host_web::client::Invitation;
use serde::Deserialize;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The iOS camera adapter's predicate for a pairing payload.
pub(crate) fn is_pairing_invitation(text: &str) -> bool {
    Invitation::is_qr_payload(text)
}

#[derive(Clone)]
pub(crate) struct Owner {
    pub(crate) generation: u64,
    pub(crate) pairing: String,
    pub(crate) origin: String,
}

impl Owner {
    pub(crate) fn owns(
        &self,
        generation: u64,
        visible: bool,
        pairing: Option<&str>,
        origin: &str,
    ) -> bool {
        visible
            && self.generation == generation
            && pairing == Some(self.pairing.as_str())
            && self.origin == origin
    }
}

#[derive(Deserialize)]
pub(crate) struct Reply {
    short_code: String,
    url: String,
    expires_at: u64,
}

pub(crate) struct PairingCode {
    pub(crate) address: String,
    pub(crate) code: String,
    expires: Instant,
}

impl PairingCode {
    pub(crate) fn from_reply(
        reply: Reply,
        origin: &str,
        now: SystemTime,
        instant: Instant,
    ) -> Option<Self> {
        if Invitation::parse(&reply.url, "").ok()?.origin != origin
            || !reply.short_code.split('-').map(str::len).eq([4, 4, 4])
        {
            return None;
        }
        // A bare address in the recipient's manual form defaults to port 8443.
        // A host addressed by its key has no port to complete.
        let address =
            if origin.starts_with("iroh://") || origin.strip_prefix("https://")?.contains(':') {
                origin.to_owned()
            } else {
                format!("{origin}:443")
            };
        if Invitation::parse(&address, &reply.short_code).ok()?.origin != origin {
            return None;
        }
        let expires_at = UNIX_EPOCH.checked_add(Duration::from_secs(reply.expires_at))?;
        let remaining = expires_at.duration_since(now).ok()?;
        if remaining.is_zero() {
            return None;
        }
        Some(Self {
            address,
            code: reply.short_code,
            // A host issues five-minute invitations. The monotonic deadline
            // also limits what we show when the phone's wall clock is behind.
            expires: instant.checked_add(remaining.min(Duration::from_secs(300)))?,
        })
    }

    pub(crate) fn remaining(&self, now: Instant) -> Option<Duration> {
        self.expires
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(origin: &str) -> Reply {
        serde_json::from_value(json!({
            "short_code": "0123-4ABC-5678",
            "url": format!("{origin}/#pair={}", "A".repeat(43)),
            "qr_svg": "ignored",
            "expires_at": 1_300,
            "invited_login": "operator@example.test",
        }))
        .unwrap()
    }

    fn wall_clock(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn invitation_preserves_exact_recipient_address_and_manual_code() {
        let now = Instant::now();
        for (origin, address) in [
            (
                "https://one.example.ts.net",
                "https://one.example.ts.net:443",
            ),
            (
                "https://one.example.ts.net:8443",
                "https://one.example.ts.net:8443",
            ),
            (
                "https://one.example.ts.net:10000",
                "https://one.example.ts.net:10000",
            ),
        ] {
            let code = PairingCode::from_reply(fixture(origin), origin, wall_clock(1_100), now)
                .expect("valid fixture");
            assert_eq!(code.address, address);
            assert_eq!(code.code, "0123-4ABC-5678");
            assert_eq!(
                Invitation::parse(&code.address, &code.code).unwrap().origin,
                origin
            );
        }
    }

    #[test]
    fn invitation_rejects_another_host_wrong_port_and_invalid_codes() {
        let now = Instant::now();
        let origin = "https://one.example.ts.net";
        for wrong in [
            "https://other.example.ts.net",
            "https://one.example.ts.net:8443",
        ] {
            assert!(
                PairingCode::from_reply(fixture(wrong), origin, wall_clock(1_100), now).is_none()
            );
        }
        for invalid in [
            "0123-4ABC-567U",
            "0123-4ABC-567!",
            "0123-4ABC-567",
            "01234ABC5678",
        ] {
            let reply = Reply {
                short_code: invalid.into(),
                ..fixture(origin)
            };
            assert!(PairingCode::from_reply(reply, origin, wall_clock(1_100), now).is_none());
        }
    }

    #[test]
    fn invitation_ends_at_deadline_and_expired_reply_is_discarded() {
        let now = Instant::now();
        let origin = "https://one.example.ts.net";
        let code =
            PairingCode::from_reply(fixture(origin), origin, wall_clock(1_299), now).unwrap();
        assert_eq!(code.remaining(now), Some(Duration::from_secs(1)));
        assert_eq!(code.remaining(now + Duration::from_secs(1)), None);
        assert!(PairingCode::from_reply(fixture(origin), origin, wall_clock(1_300), now).is_none());
        let slow_clock =
            PairingCode::from_reply(fixture(origin), origin, wall_clock(500), now).unwrap();
        assert_eq!(slow_clock.remaining(now), Some(Duration::from_secs(300)));
    }

    #[test]
    fn invitation_reply_requires_same_open_screen_and_pairing() {
        let origin = "https://one.example.ts.net";
        let generation = 3;
        let owner = Owner {
            generation,
            pairing: "phone".into(),
            origin: origin.into(),
        };
        assert!(owner.owns(generation, true, Some("phone"), origin));
        assert!(!owner.owns(generation, false, Some("phone"), origin));
        assert!(!owner.owns(generation, true, Some("other phone"), origin));
        assert!(!owner.owns(
            generation,
            true,
            Some("phone"),
            "https://other.example.ts.net"
        ));
        assert!(!owner.owns(generation + 1, true, Some("phone"), origin));
    }

    #[test]
    fn qr_predicate_accepts_pair_only_and_pair_with_exact_thread() {
        assert!(is_pairing_invitation(&format!(
            "https://one.example.ts.net/#pair={}",
            "A".repeat(43)
        )));
        assert!(is_pairing_invitation(
            "https://one.example.ts.net/#pair=0123-4567-89AB"
        ));
        let scope = ox_desk_core::host_protocol::Scope {
            project: "/checkout".into(),
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
        };
        let target = ox_host_web::phone_link::session_target(&scope, "thread-1").unwrap();
        assert!(is_pairing_invitation(&format!(
            "https://one.example.ts.net/#pair={}&thread={target}",
            "A".repeat(43)
        )));
        assert!(is_pairing_invitation(&format!(
            "https://one.example.ts.net/#thread={target}&pair={}",
            "A".repeat(43)
        )));
        for text in [
            format!(
                "https://one.example.ts.net/#pair={}&thread=thread-1",
                "A".repeat(43)
            ),
            format!("https://one.example.ts.net/#pair={}&ask=1", "A".repeat(43)),
            format!("https://one.example.ts.net/#thread={target}"),
            format!("http://one.example.ts.net/#pair={}", "A".repeat(43)),
        ] {
            assert!(!is_pairing_invitation(&text), "accepted {text}");
        }
    }
}
