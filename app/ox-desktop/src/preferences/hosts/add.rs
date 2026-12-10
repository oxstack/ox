//! Add host: pair this desktop with a host, and with the same invitation link
//! this computer's own host to it, for workers, commands or both, as the
//! invitation grants.
use ox_host_web::Grants;
use std::io;

/// Shown when the invitation did not allow a host link.
pub(super) const WORKER_HINT: &str =
    "Run ox host pair --worker-host, --commands or both on that host to allow this";

/// What was typed in the one Add host field: an invitation link, a host
/// address waiting in a pairing window, or an address followed by its code.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub address: String,
    pub code: String,
}
impl Entry {
    pub fn parse(text: &str) -> Self {
        let mut words = text.split_whitespace();
        let address = words.next().unwrap_or_default().to_owned();
        let code = words.collect::<Vec<_>>().join(" ");
        Self { address, code }
    }
    /// A bare address asks the host's pairing window; nothing is redeemed, so
    /// there is no invitation to grant a worker link.
    pub fn is_window(&self) -> bool {
        crate::platform::hosts::window_address(&self.address, &self.code)
    }
}

/// Pair the device first. When `link_workers` is set and the invitation
/// grants a host link, for workers, commands or both (or the host is too old
/// to say), redeem that role of the same invitation on this computer's host. The device pairing
/// stands even when that second step fails; the returned notice says why.
pub(super) fn add<T>(
    link_workers: bool,
    pair_device: impl FnOnce() -> io::Result<(T, Option<Grants>)>,
    link_worker: impl FnOnce() -> io::Result<()>,
) -> io::Result<(T, Option<String>)> {
    let (host, grants) = pair_device()?;
    if !link_workers {
        return Ok((host, None));
    }
    if grants.is_some_and(|grants| !grants.host_link()) {
        return Ok((
            host,
            Some(format!(
                "Host added. This invitation does not link another host. {WORKER_HINT}."
            )),
        ));
    }
    let notice = match link_worker() {
        Err(error) => Some(format!("Host added; host link failed: {error}")),
        Ok(()) => grants.and_then(linked),
    };
    Ok((host, notice))
}

/// What a host link made from `grants` lets this computer do there, when it
/// is not the usual worker link.
fn linked(grants: Grants) -> Option<String> {
    match (grants.worker, grants.commands) {
        (true, true) => {
            Some("Host added. Agents here may start workers and run commands there.".into())
        }
        (false, true) => {
            Some("Host added. Agents here may run commands there; it does not take workers.".into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const WORKER_HOST: Grants = Grants {
        device: true,
        terminal: false,
        worker: true,
        commands: false,
    };

    fn run(
        link_workers: bool,
        grants: Option<Grants>,
        linked: io::Result<()>,
    ) -> (io::Result<(&'static str, Option<String>)>, bool) {
        let called = Cell::new(false);
        let result = add(
            link_workers,
            || Ok(("studio", grants)),
            || {
                called.set(true);
                linked
            },
        );
        (result, called.get())
    }

    #[test]
    fn a_worker_host_invitation_pairs_the_desktop_and_links_this_computer() {
        let (result, linked) = run(true, Some(WORKER_HOST), Ok(()));
        assert_eq!(result.unwrap(), ("studio", None));
        assert!(linked);
    }

    #[test]
    fn a_failed_worker_link_keeps_the_device_and_says_why() {
        let (result, linked) = run(true, Some(WORKER_HOST), Err(io::Error::other("refused")));
        assert!(linked);
        assert_eq!(
            result.unwrap(),
            (
                "studio",
                Some("Host added; host link failed: refused".into())
            )
        );
    }

    #[test]
    fn a_device_only_invitation_is_not_redeemed_twice() {
        let (result, linked) = run(true, Some(Grants::DEVICE), Ok(()));
        assert!(!linked);
        let notice = result.unwrap().1.unwrap();
        assert!(notice.contains(WORKER_HINT), "{notice}");
    }

    #[test]
    fn a_commands_invitation_links_this_computer_and_says_what_it_allows() {
        let commands = ox_host_web::admin::host_invitation(false, true).unwrap();
        let (result, linked) = run(true, Some(commands), Ok(()));
        assert!(linked);
        let notice = result.unwrap().1.unwrap();
        assert!(notice.contains("run commands") && notice.contains("does not take workers"));
        let both = ox_host_web::admin::host_invitation(true, true).unwrap();
        let (result, linked) = run(true, Some(both), Ok(()));
        assert!(linked);
        assert!(
            result
                .unwrap()
                .1
                .unwrap()
                .contains("start workers and run commands")
        );
    }

    #[test]
    fn an_unticked_box_links_nothing() {
        let (result, linked) = run(false, Some(WORKER_HOST), Ok(()));
        assert_eq!(result.unwrap(), ("studio", None));
        assert!(!linked);
    }

    #[test]
    fn a_host_that_does_not_report_grants_is_still_asked_for_the_worker_link() {
        let (result, linked) = run(true, None, Err(io::Error::other("not allowed")));
        assert!(linked);
        assert!(
            result
                .unwrap()
                .1
                .unwrap()
                .starts_with("Host added; host link failed")
        );
    }

    #[test]
    fn a_failed_device_pairing_does_not_try_the_worker_link() {
        let called = Cell::new(false);
        let result = add::<()>(
            true,
            || Err(io::Error::other("expired")),
            || {
                called.set(true);
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().to_string(), "expired");
        assert!(!called.get());
    }

    #[test]
    fn one_field_takes_a_link_an_address_or_an_address_and_code() {
        let key = format!("iroh://{}", "a".repeat(64));
        let link = Entry::parse(&format!(" {key}/#pair=abc "));
        assert_eq!(link.address, format!("{key}/#pair=abc"));
        assert!(!link.is_window());
        let bare = Entry::parse(&key);
        assert!(bare.is_window());
        let typed = Entry::parse(&format!("{key} Y02Z-1NET-TDH8"));
        assert_eq!(typed.code, "Y02Z-1NET-TDH8");
        assert!(!typed.is_window());
    }
}
