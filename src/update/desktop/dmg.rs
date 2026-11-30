//! Update a signed Finder install at its existing path, without editing its bundle.
use super::*;
use std::ffi::CString;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

const BUNDLE_NAME: &str = "OX Desktop.app";

#[derive(Serialize)]
pub(crate) struct Installation {
    bundle: PathBuf,
    store: PathBuf,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
struct BundleIdentity {
    device: u64,
    inode: u64,
}

impl BundleIdentity {
    fn read(path: &Path) -> Result<Self, RelayError> {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() {
            return Err("The OX Desktop app moved. Open it again to check for updates.".into());
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
}

fn containing_bundle(executable: &Path) -> Option<&Path> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (executable.file_name()? == "ox"
        && macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then_some(bundle)
}

impl Installation {
    pub(crate) fn discover(executable: &Path) -> Option<Self> {
        let executable = executable.canonicalize().ok()?;
        let bundle = containing_bundle(&executable)?;
        if bundle
            .components()
            .any(|part| part.as_os_str() == "AppTranslocation")
            || !signing::desktop_release(bundle)
        {
            return None;
        }
        let state = crate::desktop_state::directory()?;
        let key = digest::digest(&digest::SHA256, bundle.as_os_str().as_bytes());
        Some(Self {
            bundle: bundle.to_owned(),
            store: state.join("dmg-updates").join(hex::encode(key)),
        })
    }

    fn parent(&self) -> Result<&Path, RelayError> {
        let parent = self
            .bundle
            .parent()
            .ok_or("Missing Applications directory.")?;
        let path = CString::new(parent.as_os_str().as_bytes())?;
        // A read-only DMG or a protected Applications folder cannot be updated.
        if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
            return Err("Move OX Desktop to an Applications folder you can write to, then reopen it to update.".into());
        }
        Ok(parent)
    }

    async fn prepare(&self, background: bool) -> Result<Option<Candidate>, RelayError> {
        let installed = parse_version(CURRENT).ok_or("Invalid installed OX version.")?;
        let identity = BundleIdentity::read(&self.bundle)?;
        // A pending record naming this running version can be left by a
        // successful swap whose host restart still needs to complete.
        if let Some((base, candidate)) = read_pending::<BundleIdentity>(&self.store)
            && (candidate.version == CURRENT
                || (base == identity
                    && parse_version(&candidate.version).is_some_and(|v| {
                        v > installed && Channel::of(v) == Channel::of(installed)
                    })
                    && verify_package_with_identity(
                        &candidate.generation(&self.store)?,
                        &candidate.version,
                        true,
                    )
                    .is_ok()))
        {
            return Ok(Some(candidate));
        }
        if background && recent_check(&self.store) {
            return Ok(None);
        }
        if background && retry_later(&self.store) {
            return Err("The last update check failed. OX will retry automatically.".into());
        }
        let result = self.download(&identity, Channel::of(installed)).await;
        record_check(&self.store, result)
    }

    async fn download(
        &self,
        identity: &BundleIdentity,
        channel: Channel,
    ) -> Result<Option<Candidate>, RelayError> {
        let client = release_client()?;
        let Some(update) = available(&client, channel).await? else {
            prune_cache(&self.store, None);
            return Ok(None);
        };
        let candidate = stage_for_installation(
            &self.store,
            identity,
            None,
            &client,
            &channel.download_url(&update),
            &update,
            true,
        )
        .await?;
        prune_cache(&self.store, Some(&candidate));
        Ok(Some(candidate))
    }

    fn apply(&self, candidate: &Candidate, stopped: Option<File>) -> Result<(), RelayError> {
        let version = parse_version(&candidate.version).ok_or("Invalid staged OX version.")?;
        let current = parse_version(CURRENT).ok_or("Invalid installed OX version.")?;
        if version != current {
            let (base, pending) = read_pending::<BundleIdentity>(&self.store)
                .ok_or("The staged OX release changed. Check for updates again.")?;
            if version < current
                || Channel::of(version) != Channel::of(current)
                || pending != *candidate
            {
                return Err(
                    "The installed or staged OX release changed. Check for updates again.".into(),
                );
            }
            self.install_bundle(
                &candidate.generation(&self.store)?,
                &candidate.version,
                base,
                true,
            )?;
        } else if candidate.version != CURRENT {
            return Err("The installed OX version changed. Check for updates again.".into());
        }
        // If the swap succeeded but the host restart failed, retry with the new
        // companion even if it is called from a window running the old version.
        restart_host_binary(
            &self.bundle.join("Contents/MacOS/ox-host"),
            &candidate.version,
            stopped,
        )?;
        if read_pending::<BundleIdentity>(&self.store)
            .is_some_and(|(_, pending)| pending == *candidate)
        {
            let _ = fs::remove_file(self.store.join("pending.json"));
            prune_cache(&self.store, None);
        }
        Ok(())
    }

    fn install_bundle(
        &self,
        generation: &Path,
        version: &str,
        base: BundleIdentity,
        release_identity: bool,
    ) -> Result<(), RelayError> {
        let staging = tempfile::Builder::new()
            .prefix(".ox-update-")
            .tempdir_in(self.parent()?)
            .map_err(|e| write_error(&self.bundle, e))?;
        let staged = staging.path().join(BUNDLE_NAME);
        checked(
            Process::new("/usr/bin/ditto")
                .arg(generation.join(BUNDLE_NAME))
                .arg(&staged),
        )?;
        verify_package_with_identity(staging.path(), version, release_identity)?;
        replace_bundle(&self.bundle, &staged, base)
    }

    pub(crate) async fn command(
        &self,
        command: &std::ffi::OsStr,
        args: &[OsString],
    ) -> Result<u8, RelayError> {
        let background = args.len() == 1 && args[0] == "--background";
        if command == "--stage-desktop" && (args.is_empty() || background) {
            if background && !automatic_enabled() {
                println!("null");
                return Ok(0);
            }
            self.parent()?;
            fs::create_dir_all(&self.store)?;
            let _lock = store_lock(&self.store, background)?;
            let candidate = self.prepare(background).await?;
            println!("{}", serde_json::to_string(&candidate)?);
            return Ok(0);
        }
        let opportunistic = command == "--try-apply-desktop";
        let (args, stopped) = stopped_host_arg(args, opportunistic)?;
        if (command == "--apply-desktop" || opportunistic)
            && let [version, digest] = args
        {
            let Some(_lock) = command_lock(&self.store, false, opportunistic)? else {
                return Ok(0);
            };
            self.apply(
                &Candidate {
                    version: version.to_string_lossy().into_owned(),
                    digest: digest.to_string_lossy().into_owned(),
                },
                stopped,
            )?;
            return Ok(0);
        }
        Err(USAGE.into())
    }
}

fn replace_bundle(installed: &Path, staged: &Path, base: BundleIdentity) -> Result<(), RelayError> {
    let from = CString::new(staged.as_os_str().as_bytes())?;
    let to = CString::new(installed.as_os_str().as_bytes())?;
    if BundleIdentity::read(installed)? != base {
        return Err("The OX Desktop app changed. Reopen it to check for updates again.".into());
    }
    // Both paths are on the same volume. An interrupted update leaves a
    // complete app at the original path, including its nested binaries.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(format!(
            "Could not replace OX Desktop at {}: {}",
            installed.display(),
            std::io::Error::last_os_error()
        )
        .into());
    }
    Ok(())
}

fn prune_cache(store: &Path, keep: Option<&Candidate>) {
    let keep = keep.and_then(|c| c.generation(store).ok());
    let Ok(entries) = fs::read_dir(store) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if Some(&path) != keep.as_ref()
            && entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix("release-"))
                .is_some_and(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_companion_in_a_renamed_app() {
        let path = Path::new("/Applications/OX for Work.app/Contents/MacOS/ox");
        assert_eq!(
            containing_bundle(path),
            Some(Path::new("/Applications/OX for Work.app"))
        );
        assert!(containing_bundle(&path.with_file_name("ox-host")).is_none());
        assert!(containing_bundle(Path::new("/usr/local/bin/ox")).is_none());
    }

    #[test]
    fn replaces_the_whole_bundle_at_the_original_path_and_refuses_a_stale_swap() {
        let temp = tempfile::tempdir().unwrap();
        let installed = temp.path().join("Renamed OX.app");
        let staged = temp.path().join(BUNDLE_NAME);
        let bytes = super::super::tests::archive_fixture(temp.path());
        let archive = temp.path().join("update.zip");
        fs::write(&archive, bytes).unwrap();
        fs::rename(&staged, &installed).unwrap();
        let identity = BundleIdentity::read(&installed).unwrap();
        let unpack = tempfile::tempdir_in(temp.path()).unwrap();
        checked(
            Process::new("/usr/bin/ditto")
                .args(["-x", "-k"])
                .arg(archive)
                .arg(unpack.path()),
        )
        .unwrap();
        let install = Installation {
            bundle: installed.clone(),
            store: temp.path().join("updates"),
        };
        assert!(
            install
                .install_bundle(unpack.path(), "2.0.1", identity, false)
                .is_err()
        );
        assert!(
            install
                .install_bundle(unpack.path(), "2.0.0", identity, true)
                .is_err()
        );
        assert!(BundleIdentity::read(&installed).unwrap() == identity);
        install
            .install_bundle(unpack.path(), "2.0.0", identity, false)
            .unwrap();
        let replaced = BundleIdentity::read(&installed).unwrap();
        assert!(replaced != identity);
        assert!(
            install
                .install_bundle(unpack.path(), "2.0.0", identity, false)
                .is_err()
        );
        assert!(BundleIdentity::read(&installed).unwrap() == replaced);
        checked(
            Process::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--deep"])
                .arg(&installed),
        )
        .unwrap();
    }
}
