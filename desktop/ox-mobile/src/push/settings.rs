//! The phone's local opt-in and the paired host's enrollment are separate.
//! Only the signed host command carries the APNs token.

use super::DeviceToken;
use ox_host_web::client::{self, PairedClient};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde_json::json;
use std::io;

const SERVICE: &str = "dev.ox.mobile.approval-alerts";
const ACCOUNT: &str = "intent";
const NOT_FOUND: i32 = -25300;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    On,
    Off,
}

impl Intent {
    pub(crate) fn load(client: &PairedClient) -> io::Result<Option<Self>> {
        match get_generic_password(SERVICE, ACCOUNT) {
            Ok(bytes) => Self::decode(client.local_pairing_id(), &bytes),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(_) => Err(io::Error::other(
                "Could not read the phone's alert preference.",
            )),
        }
    }

    pub(crate) fn save(self, client: &PairedClient) -> io::Result<()> {
        let value = match self {
            Self::On => '1',
            Self::Off => '0',
        };
        let record = format!("{}:{value}", client.local_pairing_id());
        set_generic_password(SERVICE, ACCOUNT, record.as_bytes())
            .map_err(|_| io::Error::other("Could not save the phone's alert preference."))
    }

    fn decode(pairing_id: &str, bytes: &[u8]) -> io::Result<Option<Self>> {
        let invalid = || io::Error::other("The phone's alert preference could not be read.");
        let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        let (saved_id, value) = text.split_once(':').ok_or_else(invalid)?;
        if saved_id != pairing_id {
            return Ok(None);
        }
        match value {
            "1" => Ok(Some(Self::On)),
            "0" => Ok(Some(Self::Off)),
            _ => Err(invalid()),
        }
    }
}

/// Forget the saved alert preference of `pairing_id` only.
///
/// There is one record on the phone, tagged with the credential it was saved
/// for. Another saved host's choice, and a record this build cannot read, are
/// left for their own host.
pub(crate) fn clear_intent(pairing_id: &str) -> io::Result<()> {
    match get_generic_password(SERVICE, ACCOUNT) {
        Ok(bytes) if matches!(Intent::decode(pairing_id, &bytes), Ok(Some(_))) => {
            match delete_generic_password(SERVICE, ACCOUNT) {
                Ok(()) => Ok(()),
                Err(error) if error.code() == NOT_FOUND => Ok(()),
                Err(_) => Err(io::Error::other(
                    "Could not clear the phone's alert preference.",
                )),
            }
        }
        Ok(_) => Ok(()),
        Err(error) if error.code() == NOT_FOUND => Ok(()),
        Err(_) => Err(io::Error::other(
            "Could not read the phone's alert preference.",
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostStatus {
    NotConfigured,
    Disabled,
    Pending,
    Enabled,
}

pub(crate) enum EnrollmentCommand {
    Status,
    Enable(DeviceToken),
    Disable,
}

impl EnrollmentCommand {
    pub(crate) fn run(self, client: &PairedClient) -> io::Result<HostStatus> {
        let request = match self {
            Self::Status => json!({"action": "native_push_status"}),
            Self::Enable(token) => json!({
                "action": "native_push_enable",
                "provider": "apns",
                "routing_token": token.as_str(),
            }),
            Self::Disable => json!({"action": "native_push_disable"}),
        };
        let response = client::runtime()?.block_on(client.settings(request))?;
        match response["status"].as_str() {
            Some("not_configured") => Ok(HostStatus::NotConfigured),
            Some("disabled") => Ok(HostStatus::Disabled),
            Some("pending") => Ok(HostStatus::Pending),
            Some("enabled") => Ok(HostStatus::Enabled),
            _ => Err(io::Error::other(
                "The host returned an unknown alert status.",
            )),
        }
    }
}
