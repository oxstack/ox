//! Short-lived addresses for session alerts this host sent to a paired phone.

use super::InstallationId;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ox_desk_core::host_protocol::Scope;
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::VecDeque;

/// Distinguishes references with a host lookup from older session alert IDs.
const PREFIX: &str = "s1_";
const CAPACITY: usize = 2048;

pub(crate) fn new_reference() -> Option<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(format!("{PREFIX}{}", B64.encode(bytes)))
}

pub(crate) fn reference_suffix(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(PREFIX)
        .filter(|suffix| crate::approval_ref::is_ref(suffix))
}

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

pub(crate) struct Sent {
    pub(crate) target: Target,
    pub(crate) installation: InstallationId,
    pub(crate) expires_at: i64,
}

#[derive(Default)]
pub(crate) struct Cache(VecDeque<(String, String, Sent)>);

impl Cache {
    pub(crate) fn remember(&mut self, device: String, reference: String, sent: Sent, now: i64) {
        self.0.retain(|(_, _, entry)| entry.expires_at > now);
        if self.0.len() == CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back((device, reference, sent));
    }

    pub(crate) fn get(&self, device: &str, reference: &str, now: i64) -> Option<&Sent> {
        self.0
            .iter()
            .rev()
            .find(|(owner, id, sent)| owner == device && id == reference && sent.expires_at > now)
            .map(|(_, _, sent)| sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::{Billing, Route, Runtime};

    fn sent(expires_at: i64) -> Sent {
        Sent {
            target: Target {
                scope: Scope {
                    project: "/fixture/project".into(),
                    route: Route {
                        runtime: Runtime::Codex,
                        billing: Billing::Subscription,
                    },
                },
                thread: "thread".into(),
            },
            installation: InstallationId::new("fixture-installation").unwrap(),
            expires_at,
        }
    }

    #[test]
    fn routing_references_are_distinct_and_compatible_with_the_relay() {
        let first = new_reference().unwrap();
        let second = new_reference().unwrap();
        assert_ne!(first, second);
        assert!(super::super::EventRef::new(&first).is_ok());
        assert!(reference_suffix(&first).is_some());
        assert!(reference_suffix(&first[3..]).is_none());
        assert!(reference_suffix("s1_short").is_none());
    }

    #[test]
    fn cache_is_recipient_bound_and_expires_at_the_deadline() {
        let mut cache = Cache::default();
        cache.remember("first".into(), "reference".into(), sent(10), 0);
        assert!(cache.get("other", "reference", 5).is_none());
        assert!(cache.get("first", "other", 5).is_none());
        assert!(cache.get("first", "reference", 9).is_some());
        assert!(cache.get("first", "reference", 10).is_none());
    }

    #[test]
    fn cache_evicts_the_oldest_address_when_full() {
        let mut cache = Cache::default();
        for index in 0..=CAPACITY {
            cache.remember("phone".into(), index.to_string(), sent(10), 0);
        }
        assert!(cache.get("phone", "0", 0).is_none());
        assert!(cache.get("phone", "1", 0).is_some());
        assert_eq!(cache.0.len(), CAPACITY);
    }
}
