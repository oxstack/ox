//! Opaque routing metadata for native approval alerts.

use ox_host_web::approval_ref;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct PairingHint(String);

impl PairingHint {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        approval_ref::is_ref(value).then(|| Self(value.into()))
    }

    #[cfg(target_os = "ios")]
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PairingHint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PairingHint(<redacted>)")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum TapHint {
    #[default]
    Legacy,
    Routed(PairingHint),
    Malformed,
}

impl TapHint {
    pub(crate) fn present(value: Option<&str>) -> Self {
        value
            .and_then(PairingHint::parse)
            .map_or(Self::Malformed, Self::Routed)
    }
}

pub(crate) fn status_hint(reply: &serde_json::Value) -> Option<PairingHint> {
    (reply["status"] == "enabled")
        .then(|| reply["routing_hint"].as_str().and_then(PairingHint::parse))
        .flatten()
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
pub(crate) async fn read_status(
    client: &ox_host_web::client::PairedClient,
) -> std::io::Result<serde_json::Value> {
    use serde_json::json;
    use std::io::ErrorKind;

    match client
        .settings(json!({"action":"native_push_status", "routing_hint_version":1}))
        .await
    {
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported
            ) =>
        {
            client
                .settings(json!({"action":"native_push_status"}))
                .await
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HINT: &str = "AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ";

    #[test]
    fn routing_status_accepts_only_an_enabled_canonical_digest() {
        let hint = PairingHint::parse(HINT).unwrap();
        assert_eq!(
            status_hint(&json!({"status":"enabled", "routing_hint":HINT})),
            Some(hint)
        );
        for response in [
            json!({"status":"enabled"}),
            json!({"status":"pending", "routing_hint":HINT}),
            json!({"status":"disabled", "routing_hint":HINT}),
            json!({"status":"enabled", "routing_hint":format!("{}R", &HINT[..42])}),
            json!({"status":"enabled", "routing_hint":23}),
        ] {
            assert_eq!(status_hint(&response), None);
        }
    }

    #[test]
    fn a_present_bad_hint_is_distinct_from_legacy() {
        assert!(matches!(TapHint::present(Some(HINT)), TapHint::Routed(_)));
        assert_eq!(TapHint::present(None), TapHint::Malformed);
        assert_eq!(TapHint::present(Some("")), TapHint::Malformed);
        assert_eq!(TapHint::default(), TapHint::Legacy);
    }
}
