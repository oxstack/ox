//! A pairing invitation that waits for the new host's project list.
//!
//! Registration is complete before this target is armed. The normal directory
//! read runs first, so verification failure leaves the Projects screen exactly
//! as a non-invitation pairing would. Only a matching, visible host consumes
//! the target, and only once the directory read has cleared `busy`.

#[derive(Clone, Debug, PartialEq, Eq)]
struct Invitation {
    target: String,
    origin: String,
    pairing: String,
    epoch: u64,
}

#[derive(Default)]
pub(crate) struct Pending {
    invitation: Option<Invitation>,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
impl Pending {
    pub(crate) fn arm(&mut self, target: String, origin: String, pairing: String, epoch: u64) {
        self.invitation = Some(Invitation {
            target,
            origin,
            pairing,
            epoch,
        });
    }

    pub(crate) fn clear(&mut self) {
        self.invitation = None;
    }

    /// Claim the target after the project directory read returned.
    ///
    /// A busy app, a different screen, host or pairing, or a later pairing
    /// epoch drops a stale target. While busy it stays armed: the caller calls
    /// this again when that read has actually finished.
    pub(crate) fn after_directory(
        &mut self,
        busy: bool,
        epoch: u64,
        visible: bool,
        pairing: Option<&str>,
        origin: &str,
    ) -> Option<(String, String)> {
        let invitation = self.invitation.as_ref()?;
        if busy {
            return None;
        }
        if !visible
            || invitation.epoch != epoch
            || pairing != Some(invitation.pairing.as_str())
            || invitation.origin != origin
        {
            self.invitation = None;
            return None;
        }
        self.invitation
            .take()
            .map(|invitation| (invitation.target, invitation.origin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> Pending {
        let mut pending = Pending::default();
        pending.arm(
            "thread-1~AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            "https://host.tail.ts.net".into(),
            "phone".into(),
            7,
        );
        pending
    }

    #[test]
    fn a_target_waits_for_the_directory_read_and_is_claimed_once() {
        let mut pending = armed();
        assert_eq!(
            pending.after_directory(true, 7, true, Some("phone"), "https://host.tail.ts.net"),
            None
        );
        assert_eq!(
            pending.after_directory(false, 7, true, Some("phone"), "https://host.tail.ts.net"),
            Some((
                "thread-1~AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                "https://host.tail.ts.net".into()
            ))
        );
        assert_eq!(
            pending.after_directory(false, 7, true, Some("phone"), "https://host.tail.ts.net"),
            None
        );
    }

    #[test]
    fn navigation_or_a_changed_host_drops_the_target() {
        for (epoch, visible, pairing, origin) in [
            (8, true, Some("phone"), "https://host.tail.ts.net"),
            (7, false, Some("phone"), "https://host.tail.ts.net"),
            (7, true, Some("other"), "https://host.tail.ts.net"),
            (7, true, None, "https://host.tail.ts.net"),
            (7, true, Some("phone"), "https://other.tail.ts.net"),
        ] {
            let mut pending = armed();
            assert_eq!(
                pending.after_directory(false, epoch, visible, pairing, origin),
                None
            );
            assert_eq!(
                pending.after_directory(false, 7, true, Some("phone"), "https://host.tail.ts.net"),
                None
            );
        }
    }
}
