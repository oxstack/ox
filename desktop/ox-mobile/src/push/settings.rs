//! The phone's local opt-in and the paired host's enrollment are separate.
//! Only the signed host command carries the APNs token.

use super::DeviceToken;
use crate::approval_routing::{self, PairingHint};
use ox_host_web::client::{self, PairedClient};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde_json::json;
use std::io;

const SERVICE: &str = "dev.ox.mobile.approval-alerts";
const LEGACY_ACCOUNT: &str = "intent";
const NOT_FOUND: i32 = -25300;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    On,
    Off,
}

impl Intent {
    pub(crate) fn enabled(identity: &str) -> io::Result<bool> {
        Ok(read_intent(&account(identity), identity)? == Some(Self::On))
    }

    pub(crate) fn load(client: &PairedClient) -> io::Result<Option<Self>> {
        let pairing_id = client.local_pairing_id();
        if let Some(intent) = read_intent(&account(pairing_id), pairing_id)? {
            return Ok(Some(intent));
        }
        let Some(intent) = read_intent(LEGACY_ACCOUNT, pairing_id)? else {
            return Ok(None);
        };
        intent.save(client)?;
        let _ = remove_account(LEGACY_ACCOUNT);
        Ok(Some(intent))
    }

    pub(crate) fn save(self, client: &PairedClient) -> io::Result<()> {
        let pairing_id = client.local_pairing_id();
        let value = match self {
            Self::On => '1',
            Self::Off => '0',
        };
        let record = format!("{pairing_id}:{value}");
        set_generic_password(SERVICE, &account(pairing_id), record.as_bytes())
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

fn account(pairing_id: &str) -> String {
    format!("intent-{pairing_id}")
}

fn read_intent(account: &str, pairing_id: &str) -> io::Result<Option<Intent>> {
    match get_generic_password(SERVICE, account) {
        Ok(bytes) => Intent::decode(pairing_id, &bytes),
        Err(error) if error.code() == NOT_FOUND => Ok(None),
        Err(_) => Err(io::Error::other(
            "Could not read the phone's alert preference.",
        )),
    }
}

fn remove_account(account: &str) -> io::Result<()> {
    match delete_generic_password(SERVICE, account) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == NOT_FOUND => Ok(()),
        Err(_) => Err(io::Error::other(
            "Could not clear the phone's alert preference.",
        )),
    }
}

/// Remove only the intent for the removed pairing.
pub(crate) fn clear_intent(pairing_id: &str) -> io::Result<()> {
    remove_account(&account(pairing_id))?;
    if matches!(read_intent(LEGACY_ACCOUNT, pairing_id), Ok(Some(_))) {
        remove_account(LEGACY_ACCOUNT)?;
    }
    Ok(())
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
    pub(crate) fn run(
        self,
        client: &PairedClient,
    ) -> io::Result<(HostStatus, Option<PairingHint>)> {
        let runtime = client::runtime()?;
        let request = match self {
            Self::Status => {
                return parse_status(runtime.block_on(approval_routing::read_status(client))?);
            }
            Self::Enable(token) => json!({
                "action": "native_push_enable",
                "provider": "apns",
                "routing_token": token.as_str(),
            }),
            Self::Disable => json!({"action": "native_push_disable"}),
        };
        let (status, _) = parse_status(runtime.block_on(client.settings(request))?)?;
        if status == HostStatus::Enabled
            && let Ok(response) = runtime.block_on(approval_routing::read_status(client))
        {
            return parse_status(response);
        }
        Ok((status, None))
    }
}

fn parse_status(response: serde_json::Value) -> io::Result<(HostStatus, Option<PairingHint>)> {
    let status = match response["status"].as_str() {
        Some("not_configured") => HostStatus::NotConfigured,
        Some("disabled") => HostStatus::Disabled,
        Some("pending") => HostStatus::Pending,
        Some("enabled") => HostStatus::Enabled,
        _ => {
            return Err(io::Error::other(
                "The host returned an unknown alert status.",
            ));
        }
    };
    Ok((status, approval_routing::status_hint(&response)))
}
