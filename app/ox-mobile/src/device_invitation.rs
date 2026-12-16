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
    share: Option<Share>,
    expires_at: u64,
}

#[derive(Deserialize)]
struct Share {
    url: String,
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
        let address = reply
            .share
            .and_then(|share| {
                let (address, _) = share.url.split_once('#')?;
                let invitation = Invitation::parse(&share.url, "").ok()?;
                (invitation.origin == origin).then(|| address.trim_end_matches('/').to_owned())
            })
            .unwrap_or_else(|| origin.to_owned());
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

/// What one pairing code asks the host to grant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) terminal: bool,
    pub(crate) worker: bool,
    pub(crate) commands: bool,
}

/// What the form asks for. A code for a desktop or phone may add terminal
/// access; a code for another OX host never does, and links it for workers,
/// commands or both. Terminal access and commands need this phone to hold
/// terminal access itself. `None` when a host code would grant neither.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn asked(
    host: bool,
    terminal: bool,
    workers: bool,
    commands: bool,
    this_has_terminal: bool,
) -> Option<Asked> {
    if !host {
        return Some(Asked {
            terminal: terminal && this_has_terminal,
            ..Asked::default()
        });
    }
    let commands = commands && this_has_terminal;
    (workers || commands).then_some(Asked {
        terminal: false,
        worker: workers,
        commands,
    })
}

/// What the host part of the form says under its two switches.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn host_note(workers: bool, commands: bool, this_has_terminal: bool) -> &'static str {
    match (workers, commands) {
        (false, false) => "Choose at least one: start workers or run commands.",
        (_, true) => {
            "Run commands lets agents on that host open shells here and run commands as you, with no further prompt, like a saved SSH key. This host records every command; turn it off or revoke the link under Worker hosts at any time."
        }
        (true, false) if !this_has_terminal => {
            "Only a phone with terminal access on this host can let another host run commands here."
        }
        (true, false) => "Workers only: that host cannot run commands here.",
    }
}

/// The host refuses terminal access or commands this phone does not have
/// itself. A grant is named only when it is on, so a host of the previous
/// release, which knows no grants, still issues a plain invitation, and one
/// that knows no commands refuses a code with them rather than drop them.
pub(crate) fn pair_device_request(asked: Asked) -> serde_json::Value {
    let mut request = serde_json::json!({"action":"pair_device"});
    if asked.terminal {
        request["terminal"] = true.into();
    }
    if asked.worker {
        request["worker"] = true.into();
    }
    if asked.commands {
        request["commands"] = true.into();
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grants(terminal: bool, worker: bool, commands: bool) -> Option<Asked> {
        Some(Asked {
            terminal,
            worker,
            commands,
        })
    }

    #[test]
    fn a_host_code_grants_workers_commands_or_both_and_never_a_terminal() {
        assert_eq!(
            asked(false, false, true, true, true),
            grants(false, false, false)
        );
        assert_eq!(
            asked(false, true, true, true, true),
            grants(true, false, false)
        );
        // A phone without terminal access cannot pass it on.
        assert_eq!(
            asked(false, true, false, false, false),
            grants(false, false, false)
        );
        assert_eq!(
            asked(true, true, true, false, true),
            grants(false, true, false)
        );
        assert_eq!(
            asked(true, true, false, true, true),
            grants(false, false, true)
        );
        assert_eq!(
            asked(true, false, true, true, true),
            grants(false, true, true)
        );
        // Neither is no host code; commands need this phone's terminal access.
        assert_eq!(asked(true, false, false, false, true), None);
        assert_eq!(asked(true, false, false, true, false), None);
        assert_eq!(
            asked(true, false, true, true, false),
            grants(false, true, false)
        );
    }

    #[test]
    fn an_invitation_request_names_only_the_grants_that_are_on() {
        assert_eq!(
            pair_device_request(Asked::default()),
            json!({"action":"pair_device"})
        );
        assert_eq!(
            pair_device_request(grants(true, true, false).unwrap()),
            json!({"action":"pair_device","terminal":true,"worker":true})
        );
        assert_eq!(
            pair_device_request(grants(false, true, false).unwrap()),
            json!({"action":"pair_device","worker":true})
        );
        assert_eq!(
            pair_device_request(grants(false, false, true).unwrap()),
            json!({"action":"pair_device","commands":true})
        );
    }

    #[test]
    fn the_host_note_says_what_the_link_may_do() {
        assert!(host_note(false, false, true).contains("at least one"));
        assert!(host_note(true, true, true).contains("records every command"));
        assert!(host_note(false, true, true).contains("no further prompt"));
        assert!(host_note(true, false, false).contains("terminal access"));
        assert!(host_note(true, false, true).starts_with("Workers only"));
    }

    /// A host that knows no commands reads `pair_device` with exactly these
    /// fields and refuses any other, so it never makes a code without them.
    #[test]
    fn a_host_without_commands_refuses_a_code_that_asks_for_them() {
        #[derive(serde::Deserialize)]
        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
        enum Previous {
            PairDevice {
                #[serde(default)]
                #[allow(dead_code)]
                terminal: bool,
                #[serde(default)]
                #[allow(dead_code)]
                worker: bool,
            },
        }
        let read = |asked| serde_json::from_value::<Previous>(pair_device_request(asked));
        assert!(read(grants(true, true, false).unwrap()).is_ok());
        assert!(read(grants(false, false, true).unwrap()).is_err());
        assert!(read(grants(false, true, true).unwrap()).is_err());
    }

    const ONE: &str = "iroh://1111111111111111111111111111111111111111111111111111111111111111";
    const OTHER: &str = "iroh://2222222222222222222222222222222222222222222222222222222222222222";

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
        let code = PairingCode::from_reply(fixture(ONE), ONE, wall_clock(1_100), now)
            .expect("valid fixture");
        assert_eq!(code.address, ONE);
        assert_eq!(code.code, "0123-4ABC-5678");
        assert_eq!(
            Invitation::parse(&code.address, &code.code).unwrap().origin,
            ONE
        );
    }

    #[test]
    fn an_updated_phone_presents_the_branded_address_for_the_same_host() {
        let mut reply = fixture(ONE);
        let preferred = ONE.replacen("iroh://", "ox://", 1);
        reply.share = Some(Share {
            url: reply.url.replacen("iroh://", "ox://", 1),
        });
        let code = PairingCode::from_reply(reply, ONE, wall_clock(1_100), Instant::now()).unwrap();
        assert_eq!(code.address, preferred);
        assert_eq!(
            Invitation::parse(&code.address, &code.code).unwrap().origin,
            ONE
        );

        let mut wrong = fixture(ONE);
        wrong.share = Some(Share {
            url: fixture(OTHER).url.replacen("iroh://", "ox://", 1),
        });
        let code = PairingCode::from_reply(wrong, ONE, wall_clock(1_100), Instant::now()).unwrap();
        assert_eq!(code.address, ONE);
    }

    #[test]
    fn invitation_rejects_another_host_wrong_port_and_invalid_codes() {
        let now = Instant::now();
        let origin = ONE;
        for wrong in [OTHER, "https://one.example.ts.net"] {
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
        let origin = ONE;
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
        let origin = ONE;
        let generation = 3;
        let owner = Owner {
            generation,
            pairing: "phone".into(),
            origin: origin.into(),
        };
        assert!(owner.owns(generation, true, Some("phone"), origin));
        assert!(!owner.owns(generation, false, Some("phone"), origin));
        assert!(!owner.owns(generation, true, Some("other phone"), origin));
        assert!(!owner.owns(generation, true, Some("phone"), OTHER));
        assert!(!owner.owns(generation + 1, true, Some("phone"), origin));
    }

    #[test]
    fn qr_predicate_accepts_pair_only_and_pair_with_exact_thread() {
        assert!(is_pairing_invitation(&format!(
            "{ONE}/#pair={}",
            "A".repeat(43)
        )));
        assert!(is_pairing_invitation(&format!(
            "{ONE}/#pair=0123-4567-89AB"
        )));
        let scope = ox_desk_core::host_protocol::Scope {
            project: "/checkout".into(),
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
        };
        let target = ox_host_web::phone_link::session_target(&scope, "thread-1").unwrap();
        assert!(is_pairing_invitation(&format!(
            "{ONE}/#pair={}&thread={target}",
            "A".repeat(43)
        )));
        assert!(is_pairing_invitation(&format!(
            "{ONE}/#thread={target}&pair={}",
            "A".repeat(43)
        )));
        for text in [
            format!("{ONE}/#pair={}&thread=thread-1", "A".repeat(43)),
            format!("{ONE}/#pair={}&ask=1", "A".repeat(43)),
            format!("{ONE}/#thread={target}"),
            format!("https://one.example.ts.net/#pair={}", "A".repeat(43)),
        ] {
            assert!(!is_pairing_invitation(&text), "accepted {text}");
        }
    }
}
