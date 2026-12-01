//! Recovery of an existing session subscription. Only a transport close can
//! start recovery. A host-reported runtime error or sign-in request stays visible.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Recovery {
    #[default]
    Attached,
    Interrupted,
    Opening,
    Reopened,
    Offline,
}

impl Recovery {
    pub(crate) fn in_progress(self) -> bool {
        matches!(self, Self::Interrupted | Self::Opening)
    }

    pub(crate) fn transport_closed(&mut self) {
        match self {
            Self::Attached => *self = Self::Interrupted,
            Self::Reopened => *self = Self::Offline,
            _ => {}
        }
    }

    pub(crate) fn activated(&mut self) {
        match self {
            Self::Offline => *self = Self::Interrupted,
            Self::Reopened => *self = Self::Attached,
            _ => {}
        }
    }
}

/// A read that raced the phone's network coming back gets one more chance.
pub(crate) fn transient(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        kind,
        NotConnected
            | ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | BrokenPipe
            | UnexpectedEof
            | TimedOut
            | WouldBlock
            | HostUnreachable
            | NetworkUnreachable
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_closes_and_unstable_hosts_do_not_start_retry_loops() {
        let mut state = Recovery::Attached;
        state.transport_closed();
        assert_eq!(state, Recovery::Interrupted);
        assert!(state.in_progress());
        state = Recovery::Opening;
        state.transport_closed();
        state.activated();
        assert_eq!(state, Recovery::Opening);
        state = Recovery::Reopened;
        state.transport_closed();
        state.transport_closed();
        assert_eq!(state, Recovery::Offline);
        assert!(!state.in_progress());
        state.activated();
        assert_eq!(state, Recovery::Interrupted);
    }

    #[test]
    fn retry_network_interruptions_but_surface_auth_and_protocol_errors() {
        use std::io::ErrorKind::*;
        assert!(transient(UnexpectedEof));
        assert!(transient(NotConnected));
        assert!(!transient(PermissionDenied));
        assert!(!transient(InvalidData));
        assert!(!transient(Unsupported));
    }
}
