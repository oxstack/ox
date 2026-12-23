//! Durable storage for the phone's paired hosts.
//!
//! [`crate::credentials_store`] owns the versioned envelope, migration and
//! update rules. This module supplies the platform record, serializes migration
//! and updates within the process, and turns the active entry back into a
//! [`Credential`].
//!
//! The new record is a separate account (iOS) or file (Android) from the legacy
//! single-host record. Once it exists it is authoritative: startup folds the
//! legacy record in only when no envelope is stored, and otherwise removes a
//! stale one best-effort without letting a read failure block the load. An
//! envelope that does not parse is never overwritten; [`reset`] is the explicit
//! recovery for it.
//!
//! Decode failures surface as [`io::ErrorKind::InvalidData`], so the Pair
//! screen can offer that reset only for unreadable data and not for a
//! temporary access failure. A credential that decodes but whose saved
//! software key or cookie is definitively malformed gets its own explicit
//! removal, revalidated under the same lock.

use crate::approval_routing::{PairingHint, TapHint};
use crate::credentials_store::{self, Storage};
use ox_host_web::client::Credential;
use std::{
    io,
    sync::{Mutex, MutexGuard},
};

/// Migration and every update share this lock: two tasks must not read the same
/// envelope and then write it back in the other order.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    // A panic in a background task must not wedge every later read or write.
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A fresh pairing reference: 16 random bytes as 32 lowercase hex digits.
fn pairing_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(target_os = "ios")]
fn storage() -> ios::PlatformStorage {
    ios::PlatformStorage
}

#[cfg(target_os = "android")]
fn storage() -> android::PlatformStorage {
    android::PlatformStorage
}

pub(crate) fn load() -> io::Result<Option<(String, Credential)>> {
    let _guard = lock();
    credentials_store::load(&mut storage(), &pairing_id()?)?
        .map(|(pairing, value)| {
            serde_json::from_value(value)
                .map(|credential| (pairing, credential))
                .map_err(|_| invalid_credential())
        })
        .transpose()
}

/// Every saved pairing with its canonical origin, as the host list shows it.
/// This reads the phone's own storage and contacts no host.
pub(crate) fn hosts() -> io::Result<Vec<credentials_store::PairedHost>> {
    let _guard = lock();
    credentials_store::hosts(&mut storage())
}

/// The credential for one saved pairing. The caller builds a client from it and
/// only then calls [`activate`], so a pairing that cannot be opened is never
/// recorded as the phone's choice.
pub(crate) fn credential(pairing: &str) -> io::Result<Credential> {
    let _guard = lock();
    let value = credentials_store::credential(&mut storage(), pairing)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "This paired host is no longer saved on this phone.",
        )
    })?;
    serde_json::from_value(value).map_err(|_| invalid_credential())
}

pub(crate) fn accepts_approval_tap(
    pairing: &str,
    identity: &str,
    hint: &TapHint,
) -> io::Result<bool> {
    let _guard = lock();
    credentials_store::accepts_approval_tap(&mut storage(), pairing, identity, hint)
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
pub(crate) fn approval_pairing(hint: &PairingHint) -> io::Result<Option<(String, String)>> {
    let _guard = lock();
    credentials_store::approval_pairing(&mut storage(), hint)
}

#[cfg(target_os = "ios")]
pub(crate) fn routing_hint(pairing: &str, identity: &str) -> io::Result<Option<PairingHint>> {
    let _guard = lock();
    credentials_store::routing_hint(&mut storage(), pairing, identity)
}

pub(crate) fn save_routing_hint(
    pairing: &str,
    identity: &str,
    hint: Option<PairingHint>,
) -> io::Result<()> {
    let _guard = lock();
    credentials_store::save_routing_hint(&mut storage(), pairing, identity, hint)
}

/// Make a saved pairing the one the phone opens next.
pub(crate) fn activate(pairing: &str) -> io::Result<()> {
    let _guard = lock();
    credentials_store::activate(&mut storage(), pairing)
}

pub(crate) fn save(credential: &Credential) -> io::Result<String> {
    let _guard = lock();
    credentials_store::save(
        &mut storage(),
        &pairing_id()?,
        serde_json::to_value(credential)?,
        credential.host_name(),
    )
}

/// Save the name a host reported on connect for the pairing with `identity`.
pub(crate) fn rename(identity: &str, name: &str) -> io::Result<()> {
    let _guard = lock();
    credentials_store::rename(&mut storage(), identity, name)
}

/// Remove a pairing made through Tailscale and discard its device key. The
/// host it named is not reachable any more, so nothing is revoked there.
pub(crate) fn remove_tailscale(pairing: &str) -> io::Result<()> {
    let removed = {
        let _guard = lock();
        credentials_store::remove_tailscale(&mut storage(), pairing)?
    };
    if let Some(credential) =
        removed.and_then(|value| serde_json::from_value::<Credential>(value).ok())
    {
        let _ = credential.discard_key();
    }
    Ok(())
}

/// Remove one saved pairing. Returns the pairing that is active afterwards, or
/// `None` when no host remains. Other saved hosts are untouched.
pub(crate) fn remove(pairing: &str) -> io::Result<Option<String>> {
    let _guard = lock();
    credentials_store::remove(&mut storage(), pairing)
}

fn invalid_credential() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid saved device credential.",
    )
}

/// Explicit recovery for stored data this build cannot read. The Pair screen
/// only offers it after a decode failure; it never runs on its own. Returns
/// whether anything was reset.
pub(crate) fn reset() -> io::Result<bool> {
    let _guard = lock();
    credentials_store::reset(&mut storage())
}

/// Explicit recovery for one active pairing whose saved software key or
/// cookie is malformed. Only the Pair screen calls this, after a startup
/// load reported that exact defect. The record is revalidated against
/// `identity` under the storage lock, so a changed or usable record is
/// preserved. Returns whether the damaged pairing was removed.
pub(crate) fn discard_damaged(pairing: &str, identity: &str) -> io::Result<bool> {
    let _guard = lock();
    credentials_store::discard_damaged_active(&mut storage(), pairing, identity)
}

#[cfg(target_os = "ios")]
mod ios {
    use super::Storage;
    use crate::credentials_store::Committed;
    use security_framework::passwords::{delete_generic_password, get_generic_password};
    use std::io;

    const SERVICE: &str = "dev.ox.mobile.pairing";
    const ACCOUNT: &str = "hosts";
    const LEGACY_ACCOUNT: &str = "host";
    const NOT_FOUND: i32 = -25300;

    pub(crate) struct PlatformStorage;

    use core_foundation::{
        base::{CFType, TCFType},
        data::CFData,
        dictionary::CFDictionary,
        string::{CFString, CFStringRef},
    };
    use security_framework_sys::{
        access_control::kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        item::{
            kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecValueData,
        },
        keychain_item::{SecItemAdd, SecItemUpdate},
    };

    unsafe extern "C" {
        static kSecAttrAccessible: CFStringRef;
    }

    // Updating the existing item's attributes also covers pairings saved by older builds.
    // A new item gets its protection class in the same SecItemAdd as its secret.
    fn protect(account: &str, bytes: Option<&[u8]>) -> io::Result<bool> {
        let string = |key| unsafe { CFString::wrap_under_get_rule(key) };
        let mut identity = vec![
            (
                string(unsafe { kSecClass }),
                string(unsafe { kSecClassGenericPassword }).as_CFType(),
            ),
            (
                string(unsafe { kSecAttrService }),
                CFString::new(SERVICE).as_CFType(),
            ),
            (
                string(unsafe { kSecAttrAccount }),
                CFString::new(account).as_CFType(),
            ),
        ];
        let query = CFDictionary::from_CFType_pairs(&identity);
        let mut attrs: Vec<(CFString, CFType)> = vec![(
            string(unsafe { kSecAttrAccessible }),
            string(unsafe { kSecAttrAccessibleWhenUnlockedThisDeviceOnly }).as_CFType(),
        )];
        if let Some(bytes) = bytes {
            attrs.push((
                string(unsafe { kSecValueData }),
                CFData::from_buffer(bytes).as_CFType(),
            ));
        }
        let changes = CFDictionary::from_CFType_pairs(&attrs);
        let mut status =
            unsafe { SecItemUpdate(query.as_concrete_TypeRef(), changes.as_concrete_TypeRef()) };
        if status == NOT_FOUND {
            if bytes.is_none() {
                return Ok(false);
            }
            identity.extend(attrs);
            let item = CFDictionary::from_CFType_pairs(&identity);
            status = unsafe { SecItemAdd(item.as_concrete_TypeRef(), std::ptr::null_mut()) };
        }
        if status == 0 {
            Ok(true)
        } else {
            Err(io::Error::other(
                security_framework::base::Error::from_code(status),
            ))
        }
    }

    use std::sync::atomic::{AtomicBool, Ordering};

    static ACCOUNT_PROTECTED: AtomicBool = AtomicBool::new(false);
    static LEGACY_PROTECTED: AtomicBool = AtomicBool::new(false);

    fn protected_flag(account: &str) -> Option<&'static AtomicBool> {
        if account == ACCOUNT {
            Some(&ACCOUNT_PROTECTED)
        } else if account == LEGACY_ACCOUNT {
            Some(&LEGACY_PROTECTED)
        } else {
            None
        }
    }

    fn read(account: &str) -> io::Result<Option<Vec<u8>>> {
        let flag = protected_flag(account);
        if flag.is_none_or(|migrated| !migrated.load(Ordering::Acquire)) {
            if !protect(account, None)? {
                return Ok(None);
            }
            if let Some(migrated) = flag {
                migrated.store(true, Ordering::Release);
            }
        }
        match get_generic_password(SERVICE, account) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    impl Storage for PlatformStorage {
        fn envelope(&mut self) -> io::Result<Option<Vec<u8>>> {
            read(ACCOUNT)
        }

        fn legacy(&mut self) -> io::Result<Option<Vec<u8>>> {
            read(LEGACY_ACCOUNT)
        }

        fn write(&mut self, bytes: &[u8]) -> io::Result<Committed> {
            let committed = protect(ACCOUNT, Some(bytes)).map(|_| Committed::Durable)?;
            ACCOUNT_PROTECTED.store(true, Ordering::Release);
            Ok(committed)
        }

        fn delete_legacy(&mut self) -> io::Result<()> {
            match delete_generic_password(SERVICE, LEGACY_ACCOUNT) {
                Ok(()) => {
                    LEGACY_PROTECTED.store(false, Ordering::Release);
                    Ok(())
                }
                Err(error) if error.code() == NOT_FOUND => {
                    LEGACY_PROTECTED.store(false, Ordering::Release);
                    Ok(())
                }
                Err(error) => Err(io::Error::other(error)),
            }
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) mod android {
    use super::Storage;
    use crate::credentials_store::Committed;
    use std::{
        fs,
        io::{self, Write},
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
        path::{Path, PathBuf},
        sync::OnceLock,
    };

    // NativeActivity returns its UID-private files directory. The manifest
    // disables backup.
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();

    const ENVELOPE: &str = "paired-hosts.json";
    const LEGACY: &str = "paired-host.json";
    const PRIVATE: u32 = 0o600;

    pub(crate) fn initialize(directory: Option<PathBuf>) {
        if let Some(directory) = directory {
            let _ = DIRECTORY.set(directory);
        }
    }

    pub(crate) fn directory() -> io::Result<&'static Path> {
        DIRECTORY
            .get()
            .map(PathBuf::as_path)
            .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
    }

    fn path(name: &str) -> io::Result<PathBuf> {
        directory().map(|directory| directory.join(name))
    }

    fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remove(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Replace `path` with one rename in the same directory, after the bytes
    /// and the directory entry reach the device. The temporary file is forced
    /// to 0600, and the rename keeps that mode on the result.
    ///
    /// The rename is visible as soon as it returns, so a failed directory sync
    /// is reported as [`Committed::Visible`] rather than as a failed save: the
    /// caller must not revoke a credential the phone now holds. Only
    /// [`Committed::Durable`] lets the caller remove the legacy record.
    fn write_private(path: &Path, bytes: &[u8]) -> io::Result<Committed> {
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("Storage path has no directory."))?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("Storage path has no file name."))?;
        fs::create_dir_all(directory)?;
        let nonce = getrandom::u64().map_err(io::Error::other)?;
        let temp = directory.join(format!(".{}.{nonce:016x}.tmp", name.to_string_lossy()));
        let written = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(PRIVATE)
                .open(&temp)?;
            // `mode` is filtered by the umask; set it explicitly as well.
            file.set_permissions(fs::Permissions::from_mode(PRIVATE))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, path)?;
            let durable = fs::File::open(directory)
                .and_then(|dir| dir.sync_all())
                .is_ok();
            Ok(if durable {
                Committed::Durable
            } else {
                Committed::Visible
            })
        })();
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }

    pub(crate) struct PlatformStorage;

    impl Storage for PlatformStorage {
        fn envelope(&mut self) -> io::Result<Option<Vec<u8>>> {
            read(&path(ENVELOPE)?)
        }

        fn legacy(&mut self) -> io::Result<Option<Vec<u8>>> {
            read(&path(LEGACY)?)
        }

        fn write(&mut self, bytes: &[u8]) -> io::Result<Committed> {
            write_private(&path(ENVELOPE)?, bytes)
        }

        fn delete_legacy(&mut self) -> io::Result<()> {
            // A prior launch may have seen the rename before its directory
            // reached durable storage. Sync it again before removing the
            // only copy that survived the previous write.
            let directory = fs::File::open(directory()?)?;
            directory.sync_all()?;
            remove(&path(LEGACY)?)?;
            directory.sync_all()
        }
    }
}
