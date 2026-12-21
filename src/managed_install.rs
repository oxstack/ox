//! Layout written by install.sh --desktop. Public launchers all follow current.
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
pub const BIN_DIR: &str = "OX Desktop.app/Contents/MacOS";
#[cfg(not(target_os = "macos"))]
pub const BIN_DIR: &str = "ox-desktop";

/// The app that directly contains this executable, including renamed Finder copies.
#[cfg(target_os = "macos")]
pub fn containing_bundle<'a>(executable: &'a Path, name: &str) -> Option<&'a Path> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (executable.file_name()? == name
        && macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

pub fn generation_dir(executable: &Path) -> Option<PathBuf> {
    let executable = executable.canonicalize().ok()?;
    let bin = executable.parent()?;
    if !bin.ends_with(BIN_DIR) {
        return None;
    }
    let generation = bin
        .ancestors()
        .nth(Path::new(BIN_DIR).components().count())?;
    generation
        .parent()?
        .ends_with(".ox-desktop")
        .then(|| generation.to_owned())
}

pub fn package_store(executable: &Path) -> Option<PathBuf> {
    let generation = generation_dir(executable)?;
    let store = generation.parent()?;
    (generation.join(".ready").is_file() && store.join("current").is_symlink())
        .then(|| store.to_owned())
}

pub fn active_binary(store: &Path, name: &str) -> PathBuf {
    store.join("current").join(BIN_DIR).join(name)
}

/// Keep this immutable package available to helpers started later by this process.
/// An updater may retire an older generation only after its last user exits.
pub fn hold_generation() -> Option<std::fs::File> {
    let generation = generation_dir(&std::env::current_exe().ok()?)?;
    let file = std::fs::File::open(generation.join(".in-use")).ok()?;
    file.lock_shared().ok()?;
    Some(file)
}

/// Hold the lock used by the installer and updater, without waiting for
/// downloads or activation. The caller must hold it while retiring releases.
pub fn try_update_lock(store: &Path) -> std::io::Result<std::fs::File> {
    let lock = update_lock_file(store)?;
    lock.try_lock().map_err(std::io::Error::from)?;
    Ok(lock)
}

pub fn update_lock_file(store: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join("update.lock"))
}

/// The installer marks legacy-style directories only once it can lease them.
pub fn managed_release(path: &Path) -> bool {
    let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.strip_prefix("release-").is_some_and(digest)
                || name.split_once('.').is_some_and(|(hash, suffix)| {
                    digest(hash)
                        && suffix.len() == 6
                        && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                        && path.join(".installer-managed").is_file()
                })
        })
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

pub fn try_release_lease(path: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::File::open(path.join(".in-use"))?;
    file.try_lock().map_err(std::io::Error::from)?;
    Ok(file)
}

/// Retire an exclusively leased release by renaming it out of the package
/// namespace before removal. The caller holds both update and release locks.
pub fn retire_release(store: &Path, path: &Path) -> std::io::Result<()> {
    let trash = tempfile::tempdir_in(store)?;
    std::fs::rename(path, trash.path().join("retired"))?;
    trash.close()
}
