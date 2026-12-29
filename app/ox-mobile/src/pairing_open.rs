//! What the pair screen makes of pasted text, and a pairing invitation that waits for the new host's project list.
//!
//! Registration is complete before this target is armed. The normal directory
//! read runs first, so verification failure leaves the Projects screen exactly
//! as a non-invitation pairing would. Only a matching, visible host consumes
//! the target, and only once the directory read has cleared `busy`.

/// What **Paste invitation** found on the clipboard. Only a complete invitation
/// pairs at once: other text is never sent anywhere as a host address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pasted {
    Invitation(String),
    /// A host address without a code. It fills the form and waits.
    Address(String),
    Other(PairHint),
}

/// Why nothing was sent, shown beside the control that was tapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) enum PairHint {
    EmptyClipboard,
    NotAnInvitation,
    AddressNeedsCode,
    NoAddress,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
impl PairHint {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::EmptyClipboard => {
                "The clipboard has no text. Copy the invitation link from the host first."
            }
            Self::NotAnInvitation => {
                "The clipboard does not hold an invitation. Copy the whole link from the host, then paste again."
            }
            Self::AddressNeedsCode => {
                "That is a host address. Enter its pairing code, or leave the code blank if the host is waiting for a device."
            }
            Self::NoAddress => "Paste an invitation or enter the host address.",
        }
    }

    /// Whether the hint belongs to the form below, not to the Paste button.
    pub(crate) fn about_form(self) -> bool {
        matches!(self, Self::AddressNeedsCode | Self::NoAddress)
    }
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn pasted(clipboard: Option<&str>) -> Pasted {
    let Some(text) = clipboard.map(str::trim).filter(|text| !text.is_empty()) else {
        return Pasted::Other(PairHint::EmptyClipboard);
    };
    if ox_host_web::client::Invitation::is_qr_payload(text) {
        Pasted::Invitation(text.to_owned())
    } else if ox_host_web::iroh_link::origin(text).is_some() {
        Pasted::Address(text.to_owned())
    } else {
        Pasted::Other(PairHint::NotAnInvitation)
    }
}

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

    const HOST: &str = "iroh://dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const OTHER: &str = "iroh://eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    fn armed() -> Pending {
        let mut pending = Pending::default();
        pending.arm(
            "thread-1~AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            HOST.into(),
            "phone".into(),
            7,
        );
        pending
    }

    #[test]
    fn only_a_complete_invitation_pairs_from_the_clipboard() {
        let address = format!("iroh://{}", "a1".repeat(32));
        let link = format!("{address}#pair=ABCD-EFGH-JKMN");
        assert_eq!(
            pasted(Some(&format!("  {link}\n"))),
            Pasted::Invitation(link)
        );
        assert_eq!(pasted(Some(&address)), Pasted::Address(address.clone()));
        for text in [
            "my shopping list",
            "https://example.com/#pair=ABCD-EFGH-JKMN",
            "iroh://short#pair=ABCD-EFGH-JKMN",
            &format!("{address}#thread=x"),
        ] {
            assert_eq!(
                pasted(Some(text)),
                Pasted::Other(PairHint::NotAnInvitation),
                "{text}"
            );
        }
        for empty in [None, Some(""), Some("  \n")] {
            assert_eq!(pasted(empty), Pasted::Other(PairHint::EmptyClipboard));
        }
    }

    #[test]
    fn a_target_waits_for_the_directory_read_and_is_claimed_once() {
        let mut pending = armed();
        assert_eq!(
            pending.after_directory(true, 7, true, Some("phone"), HOST),
            None
        );
        assert_eq!(
            pending.after_directory(false, 7, true, Some("phone"), HOST),
            Some((
                "thread-1~AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                HOST.into()
            ))
        );
        assert_eq!(
            pending.after_directory(false, 7, true, Some("phone"), HOST),
            None
        );
    }

    #[test]
    fn navigation_or_a_changed_host_drops_the_target() {
        for (epoch, visible, pairing, origin) in [
            (8, true, Some("phone"), HOST),
            (7, false, Some("phone"), HOST),
            (7, true, Some("other"), HOST),
            (7, true, None, HOST),
            (7, true, Some("phone"), OTHER),
        ] {
            let mut pending = armed();
            assert_eq!(
                pending.after_directory(false, epoch, visible, pairing, origin),
                None
            );
            assert_eq!(
                pending.after_directory(false, 7, true, Some("phone"), HOST),
                None
            );
        }
    }
}
