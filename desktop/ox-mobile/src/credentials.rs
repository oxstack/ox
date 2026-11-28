#[cfg(target_os = "ios")]
mod ios {
    use ox_host_web::client::Credential;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    use std::io;

    const SERVICE: &str = "dev.ox.mobile.pairing";
    const ACCOUNT: &str = "host";
    const NOT_FOUND: i32 = -25300;

    pub(crate) fn load() -> io::Result<Option<Credential>> {
        match get_generic_password(SERVICE, ACCOUNT) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    pub(crate) fn save(credential: &Credential) -> io::Result<()> {
        set_generic_password(SERVICE, ACCOUNT, &serde_json::to_vec(credential)?)
            .map_err(io::Error::other)
    }

    pub(crate) fn clear() -> io::Result<()> {
        match delete_generic_password(SERVICE, ACCOUNT) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == NOT_FOUND => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::{clear, load, save};

#[cfg(target_os = "android")]
pub(crate) mod android {
    use ox_host_web::client::Credential;
    use std::{fs, io};

    // NativeActivity returns its UID-private files directory. The manifest disables backup,
    // and the shared atomic writer creates the replacement with mode 0600.
    fn path() -> io::Result<std::path::PathBuf> {
        crate::storage::path("paired-host.json")
    }

    pub(crate) fn load() -> io::Result<Option<Credential>> {
        match fs::read(path()?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn save(credential: &Credential) -> io::Result<()> {
        ox_desk_core::state_file::write_json(&path()?, credential)
    }

    pub(crate) fn clear() -> io::Result<()> {
        match fs::remove_file(path()?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::{clear, load, save};
