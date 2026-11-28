//! Installed Chromium discovery and explicit Chrome for Testing provisioning.

use super::{absolute_env, component, is_executable, private_dir, private_directory};
use crate::provider::RelayError;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const STABLE_FEED: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions.json";
const HISTORY: &str = "https://versionhistory.googleapis.com/v1/chrome/platforms";
const STORAGE: &str = "https://storage.googleapis.com";
const BUCKET: &str = "chrome-for-testing-public";
const CACHE: &str = "chrome-for-testing";
const WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Copy)]
struct Platform {
    archive: &'static str,
    history: &'static str,
    executable: &'static str,
}

const LINUX: Platform = Platform {
    archive: "linux64",
    history: "linux",
    executable: "chrome",
};
const MAC_EXE: &str = "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";
const MAC_INTEL: Platform = Platform {
    archive: "mac-x64",
    history: "mac",
    executable: MAC_EXE,
};
const MAC_ARM: Platform = Platform {
    archive: "mac-arm64",
    history: "mac_arm64",
    executable: MAC_EXE,
};

fn platform() -> Option<Platform> {
    match (env::consts::OS, env::consts::ARCH) {
        ("linux", "x86_64") => Some(LINUX),
        ("macos", "x86_64") => Some(MAC_INTEL),
        ("macos", "aarch64") => Some(MAC_ARM),
        _ => None,
    }
}

impl Platform {
    fn archive_dir(self) -> String {
        format!("chrome-{}", self.archive)
    }

    fn object(self, version: &str) -> String {
        let archive = self.archive_dir();
        format!("{version}/{}/{archive}.zip", self.archive)
    }

    fn executable_in(self, dir: &Path) -> Option<PathBuf> {
        let nested = dir.join(self.archive_dir());
        [nested.as_path(), dir].into_iter().find_map(|entry| {
            let binary = entry.join(self.executable);
            let complete = if self.archive == "linux64" {
                entry.join("resources.pak").is_file() && entry.join("icudtl.dat").is_file()
            } else {
                let contents = entry.join("Google Chrome for Testing.app/Contents");
                contents.join("Info.plist").is_file() && contents.join("Frameworks").is_dir()
            };
            (complete && is_executable(&binary)).then_some(binary)
        })
    }
}

fn version_parts(version: &str) -> Option<[u32; 4]> {
    let mut parts = version.split('.');
    let mut numbers = [0; 4];
    for number in &mut numbers {
        let part = parts.next()?;
        if (part.len() > 1 && part.starts_with('0')) || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

struct CachedBrowser {
    version: [u32; 4],
    executable: PathBuf,
}

fn cached_in(dir: &Path, platform: Platform, managed: bool) -> Option<CachedBrowser> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let label = name.to_str()?.strip_prefix("chrome-")?;
            let (version, generation) = if managed {
                let (version, generation) = label.split_once('-')?;
                let generation = generation.parse::<u64>().ok().filter(|n| *n != 0)?;
                (version, generation)
            } else {
                (label, 0)
            };
            Some((
                version_parts(version)?,
                generation,
                platform.executable_in(&entry.path())?,
            ))
        })
        .max_by_key(|(version, generation, _)| (*version, *generation))
        .map(|(version, _, executable)| CachedBrowser {
            version,
            executable,
        })
}

fn discover_cached(root: &Path) -> Result<Option<CachedBrowser>, RelayError> {
    let Some(platform) = platform() else {
        return Ok(None);
    };
    let managed = root.join(CACHE);
    if private_directory(&managed)?
        && let Some(path) = cached_in(&managed, platform, true)
    {
        return Ok(Some(path));
    }
    let stock = |home: &Path| cached_in(&home.join(".agent-browser/browsers"), platform, false);
    Ok(stock(root).or_else(|| absolute_env("HOME").as_deref().and_then(stock)))
}

pub(super) fn cached(root: &Path) -> Result<Option<PathBuf>, RelayError> {
    Ok(discover_cached(root)?.map(|browser| browser.executable))
}

pub(super) async fn reusable_cached(root: &Path) -> Result<Option<PathBuf>, RelayError> {
    let Some(browser) = discover_cached(root)? else {
        return Ok(None);
    };
    let [major, minor, build, patch] = browser.version;
    let version = format!("{major}.{minor}.{build}.{patch}");
    if check_version(root, &browser.executable, &version)
        .await
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(browser.executable))
}

#[derive(Deserialize)]
struct Channels {
    channels: Stable,
}

#[derive(Deserialize)]
struct Stable {
    #[serde(rename = "Stable")]
    stable: StableVersion,
}

#[derive(Deserialize)]
struct StableVersion {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Releases {
    releases: Vec<Rollout>,
    #[serde(default)]
    next_page_token: String,
}

#[derive(Deserialize)]
struct Rollout {
    version: String,
    fraction: f64,
    serving: Serving,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Serving {
    start_time: DateTime<Utc>,
}

impl Rollout {
    fn eligible(&self, newest: [u32; 4], cutoff: DateTime<Utc>) -> bool {
        self.fraction > 0.0
            && self.serving.start_time <= cutoff
            && version_parts(&self.version).is_some_and(|version| version <= newest)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageObject {
    bucket: String,
    name: String,
    generation: String,
    size: String,
    time_created: DateTime<Utc>,
    time_finalized: DateTime<Utc>,
    crc32c: String,
    md5_hash: String,
}

struct Archive {
    version: String,
    generation: u64,
    size: u64,
    crc32c: u32,
    md5: [u8; 16],
    url: Url,
}

fn storage_url(api_prefix: &str, object: &str) -> Result<Url, RelayError> {
    let mut url = Url::parse(&format!("{STORAGE}/{api_prefix}/b/{BUCKET}/o/"))?;
    url.path_segments_mut()
        .map_err(|_| "Invalid Chrome for Testing storage address.")?
        .pop_if_empty()
        .push(object);
    Ok(url)
}

impl StorageObject {
    fn eligible_archive(
        self,
        object: &str,
        version: String,
        cutoff: DateTime<Utc>,
    ) -> Result<Option<Archive>, RelayError> {
        if self.bucket != BUCKET || self.name != object {
            return Err("Google returned an unexpected Chrome for Testing object.".into());
        }
        if [self.time_created, self.time_finalized]
            .into_iter()
            .any(|published| published > cutoff)
        {
            return Ok(None);
        }
        let generation = self.generation.parse::<u64>()?;
        let size = self.size.parse::<u64>()?;
        if generation == 0 || !(1..=MAX_ARCHIVE_BYTES).contains(&size) {
            return Err("Chrome for Testing has invalid generation or size metadata.".into());
        }
        let crc = STANDARD
            .decode(self.crc32c)?
            .try_into()
            .map_err(|_| "Chrome for Testing has an invalid CRC32C checksum.")?;
        let md5 = STANDARD
            .decode(self.md5_hash)?
            .try_into()
            .map_err(|_| "Chrome for Testing has an invalid MD5 checksum.")?;
        let mut url = storage_url("download/storage/v1", object)?;
        url.query_pairs_mut()
            .append_pair("generation", &generation.to_string())
            .append_pair("alt", "media");
        Ok(Some(Archive {
            version,
            generation,
            size,
            crc32c: u32::from_be_bytes(crc),
            md5,
            url,
        }))
    }
}

fn cutoff(now: DateTime<Utc>, allow_fresh: bool) -> DateTime<Utc> {
    if allow_fresh { now } else { now - WAIT }
}

async fn metadata<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, RelayError> {
    let response = response.error_for_status()?;
    let bytes = crate::read_upstream(response, MAX_METADATA_BYTES)
        .await
        .map_err(|_| "Could not read the Chrome for Testing metadata.")?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn resolve(
    client: &Client,
    platform: Platform,
    now: DateTime<Utc>,
    allow_fresh: bool,
) -> Result<Archive, RelayError> {
    let stable: Channels = metadata(client.get(STABLE_FEED).send().await?).await?;
    let newest = version_parts(&stable.channels.stable.version)
        .ok_or("Google returned an invalid Chrome for Testing Stable version.")?;
    let cutoff = cutoff(now, allow_fresh);
    let filter = format!(
        "version<={},starttime<={}",
        stable.channels.stable.version,
        cutoff.to_rfc3339_opts(SecondsFormat::Secs, true)
    );
    let url = format!(
        "{HISTORY}/{}/channels/stable/versions/all/releases",
        platform.history
    );
    let mut page = String::new();
    let mut checked = HashSet::new();
    loop {
        let response = client
            .get(&url)
            .query(&[
                ("filter", filter.as_str()),
                ("order_by", "version desc,starttime asc"),
                ("page_size", "30"),
                ("page_token", page.as_str()),
            ])
            .send()
            .await?;
        let releases: Releases = metadata(response).await?;
        for rollout in releases.releases {
            if !rollout.eligible(newest, cutoff) || !checked.insert(rollout.version.clone()) {
                continue;
            }
            let object = platform.object(&rollout.version);
            let response = client
                .get(storage_url("storage/v1", &object)?)
                .send()
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            let stored: StorageObject = metadata(response).await?;
            if let Some(archive) = stored.eligible_archive(&object, rollout.version, cutoff)? {
                return Ok(archive);
            }
        }
        if releases.next_page_token.is_empty() {
            break;
        }
        if releases.next_page_token == page {
            return Err("Chrome VersionHistory repeated its pagination token.".into());
        }
        page = releases.next_page_token;
    }
    Err(if allow_fresh {
        "No published Stable Chrome for Testing archive is available for this platform."
    } else {
        "No Stable Chrome for Testing release and archive have been available for at least 24 hours."
    }.into())
}

async fn download(client: &Client, archive: &Archive, dir: &Path) -> Result<File, RelayError> {
    println!("Downloading Chrome for Testing {}…", archive.version);
    let mut result = download_archive(client, archive, dir).await;
    for delay in [2, 4] {
        let transient = result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<reqwest::Error>())
            .is_some_and(|error| {
                error.is_connect()
                    || error.is_timeout()
                    || error.is_body()
                    || error
                        .status()
                        .is_some_and(|status| status.is_server_error())
            });
        if !transient {
            break;
        }
        eprintln!("\nRetrying the Chrome for Testing download…");
        tokio::time::sleep(Duration::from_secs(delay)).await;
        result = download_archive(client, archive, dir).await;
    }
    result
}

async fn download_archive(
    client: &Client,
    archive: &Archive,
    dir: &Path,
) -> Result<File, RelayError> {
    let mut response = client
        .get(archive.url.clone())
        .send()
        .await?
        .error_for_status()?;
    let generation = response
        .headers()
        .get("x-goog-generation")
        .and_then(|header| header.to_str().ok())
        .and_then(|generation| generation.parse().ok());
    if response.status() != StatusCode::OK
        || generation != Some(archive.generation)
        || response
            .content_length()
            .is_some_and(|size| size != archive.size)
    {
        return Err(
            "Google returned a different Chrome for Testing archive generation or size.".into(),
        );
    }
    let mut file = tempfile::tempfile_in(dir)?;
    let mut md5 = Md5::new();
    let mut crc = 0;
    let mut bytes = 0;
    let mut reported = 0;
    while let Some(chunk) = response.chunk().await? {
        bytes += chunk.len() as u64;
        if bytes > archive.size {
            return Err("Chrome for Testing download exceeds its published size.".into());
        }
        md5.update(&chunk);
        crc = crc32c::crc32c_append(crc, &chunk);
        file.write_all(&chunk)?;
        let progress = bytes * 100 / archive.size;
        if progress >= reported + 10 {
            eprint!("\r  Chrome for Testing {progress}%");
            reported = progress;
        }
    }
    if reported != 0 {
        eprintln!();
    }
    let actual_md5: [u8; 16] = md5.finalize().into();
    if bytes != archive.size || crc != archive.crc32c || actual_md5 != archive.md5 {
        return Err(
            "Chrome for Testing download failed Google's size or checksum verification.".into(),
        );
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
fn check_macos() -> Result<(), RelayError> {
    let output = std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()?;
    let version = std::str::from_utf8(&output.stdout)?.trim();
    let parts: Vec<_> = version.split('.').map(|part| part.parse::<u32>()).collect();
    let [Ok(major), Ok(_), rest @ ..] = parts.as_slice() else {
        return Err("Could not determine the macOS version for Chrome for Testing.".into());
    };
    if !output.status.success() || rest.len() > 1 || rest.first().is_some_and(Result::is_err) {
        return Err("Could not determine the macOS version for Chrome for Testing.".into());
    }
    if *major < 13 {
        return Err("Chrome for Testing requires macOS 13 or later. Install compatible Chromium and set OX_BROWSER_EXECUTABLE.".into());
    }
    Ok(())
}

async fn check_version(root: &Path, binary: &Path, version: &str) -> Result<(), RelayError> {
    let mut command = tokio::process::Command::new(binary);
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        command
            .arg("--version")
            .env_clear()
            .env("HOME", root)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    if !output.status.success()
        || std::str::from_utf8(&output.stdout)?
            .split_whitespace()
            .last()
            != Some(version)
    {
        return Err(format!("Chrome for Testing {version} did not report the expected version. Check its system dependencies or set OX_BROWSER_EXECUTABLE.").into());
    }
    Ok(())
}

fn validate_bundle_links(directory: &Path) -> Result<(), RelayError> {
    let root = directory.canonicalize()?;
    let mut pending = vec![root.clone()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_symlink()
                && (fs::read_link(&path)?.is_absolute() || !path.canonicalize()?.starts_with(&root))
            {
                return Err("Chrome for Testing has an archive link outside its bundle.".into());
            }
        }
    }
    Ok(())
}

pub(super) async fn install(root: &Path, allow_fresh: bool) -> Result<PathBuf, RelayError> {
    let platform =
        platform().ok_or("Install Chromium on this host and set OX_BROWSER_EXECUTABLE.")?;
    #[cfg(target_os = "macos")]
    check_macos()?;
    let client = component::download_client(
        Client::builder()
            .user_agent(concat!("ox/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(15)),
    )?;
    println!("Checking for an eligible Chrome for Testing release…");
    let archive = resolve(&client, platform, SystemTime::now().into(), allow_fresh).await?;
    let store = root.join(CACHE);
    private_dir(&store)?;
    if !private_directory(&store)? {
        return Err("The Chrome for Testing directory became unavailable.".into());
    }
    let file = download(&client, &archive, &store).await?;
    println!("Unpacking verified Chrome for Testing {}…", archive.version);
    let staged = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(&store)?;
    zip::ZipArchive::new(file)?.extract(staged.path())?;
    validate_bundle_links(staged.path())?;
    let binary = platform
        .executable_in(staged.path())
        .ok_or("The Chrome for Testing archive is missing its executable or resources.")?;
    check_version(root, &binary, &archive.version).await?;
    let relative = binary.strip_prefix(staged.path())?;
    let dest = store.join(format!("chrome-{}-{}", archive.version, archive.generation));
    fs::rename(staged.path(), &dest)?;
    Ok(dest.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const VERSION: &str = "158.0.8127.88";

    fn now() -> DateTime<Utc> {
        "2026-11-24T00:00:00Z".parse().unwrap()
    }

    fn saved_object() -> StorageObject {
        serde_json::from_str(
            r#"{
          "bucket":"chrome-for-testing-public",
          "name":"158.0.8127.88/linux64/chrome-linux64.zip",
          "generation":"1795320956174850",
          "size":"208082347",
          "timeCreated":"2026-11-22T04:15:56.246Z",
          "timeFinalized":"2026-11-22T04:15:56.246Z",
          "updated":"2026-11-23T23:59:00Z",
          "md5Hash":"wzZUs7pb+43cGs5o1Ua8pA==",
          "crc32c":"pJLuyg=="
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn stable_rollout_must_have_served_users_and_wait_one_day() {
        let mut rollout = Rollout {
            version: VERSION.to_owned(),
            fraction: 0.25,
            serving: Serving {
                start_time: "2026-11-23T00:01:00Z".parse().unwrap(),
            },
        };
        let newest = version_parts(VERSION).unwrap();
        assert!(!rollout.eligible(newest, cutoff(now(), false)));
        assert!(rollout.eligible(newest, cutoff(now(), true)));
        rollout.serving.start_time = cutoff(now(), false);
        assert!(rollout.eligible(newest, cutoff(now(), false)));
        rollout.fraction = 0.0;
        assert!(!rollout.eligible(newest, cutoff(now(), true)));
        rollout.fraction = 1.0;
        rollout.version = "159.0.8154.34".to_owned();
        assert!(!rollout.eligible(newest, cutoff(now(), true)));
    }

    #[test]
    fn replacement_archive_waits_and_media_url_binds_its_generation() {
        let expected = LINUX.object(VERSION);
        let version = VERSION.to_owned();
        let mut replacement = saved_object();
        replacement.time_finalized = "2026-11-23T23:59:00Z".parse().unwrap();
        assert!(
            replacement
                .eligible_archive(&expected, version.clone(), cutoff(now(), false))
                .unwrap()
                .is_none()
        );
        let mut replacement = saved_object();
        replacement.time_created = "2026-11-23T23:59:00Z".parse().unwrap();
        replacement.time_finalized = replacement.time_created;
        let archive = replacement
            .eligible_archive(&expected, version.clone(), cutoff(now(), true))
            .unwrap()
            .unwrap();
        assert_eq!(
            archive.url.as_str(),
            "https://storage.googleapis.com/download/storage/v1/b/chrome-for-testing-public/o/158.0.8127.88%2Flinux64%2Fchrome-linux64.zip?generation=1795320956174850&alt=media"
        );
        assert_eq!(archive.size, 208_082_347);
        assert_eq!(archive.crc32c, 0xa492_eeca);
        assert_eq!(hex::encode(archive.md5), "c33654b3ba5bfb8ddc1ace68d546bca4");

        // This fixture's metadata update is recent, while the archive bytes are old.
        assert!(
            saved_object()
                .eligible_archive(&expected, version.clone(), cutoff(now(), false))
                .unwrap()
                .is_some()
        );

        let mut bad = saved_object();
        bad.md5_hash = "not a checksum".to_owned();
        assert!(
            bad.eligible_archive(&expected, version.clone(), cutoff(now(), true))
                .is_err()
        );
        let mut wrong_object = saved_object();
        wrong_object.name = MAC_ARM.object(VERSION);
        assert!(
            wrong_object
                .eligible_archive(&expected, version, cutoff(now(), true))
                .is_err()
        );
    }

    #[test]
    fn cache_recognizes_complete_stock_and_published_bundles() {
        let temp = tempfile::tempdir().unwrap();
        let stock = temp.path().join("chrome-158.0.8127.88");
        let incomplete = temp.path().join("chrome-159.0.8154.34");
        fs::create_dir(&stock).unwrap();
        fs::create_dir(&incomplete).unwrap();
        for dir in [&stock, &incomplete] {
            let binary = dir.join("chrome");
            fs::write(&binary, "browser executable").unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(stock.join("resources.pak"), "resources").unwrap();
        fs::write(stock.join("icudtl.dat"), "ICU data").unwrap();
        assert_eq!(
            cached_in(temp.path(), LINUX, false).map(|browser| browser.executable),
            Some(stock.join("chrome"))
        );

        let managed = temp.path().join("chrome-158.0.8127.88-1795320956174850");
        fs::rename(&stock, &managed).unwrap();
        assert_eq!(
            cached_in(temp.path(), LINUX, true).map(|browser| browser.executable),
            Some(managed.join("chrome"))
        );
    }

    #[test]
    fn keeps_relative_bundle_links_valid_after_publish_and_rejects_external_links() {
        let temp = tempfile::tempdir().unwrap();
        let stage = temp.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("resource"), "resource").unwrap();
        symlink("resource", stage.join("Current")).unwrap();
        validate_bundle_links(&stage).unwrap();

        let published = temp.path().join("published");
        fs::rename(stage, &published).unwrap();
        validate_bundle_links(&published).unwrap();
        assert_eq!(fs::read(published.join("Current")).unwrap(), b"resource");

        fs::write(temp.path().join("outside"), "outside").unwrap();
        symlink("../outside", published.join("external")).unwrap();
        assert!(validate_bundle_links(&published).is_err());
    }

    #[tokio::test]
    async fn download_retries_transport_and_checks_generation_and_bytes() {
        let scratch = tempfile::tempdir().unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let expected = b"test archive";
        for (unavailable, generation, bytes, accepted) in [
            (true, 42, expected.as_slice(), true),
            (false, 43, expected.as_slice(), false),
            (false, 42, b"bad archive!".as_slice(), false),
        ] {
            // The content-length is valid in each case, even for the different bytes.
            assert_eq!(bytes.len(), expected.len());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                if unavailable {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = [0; 1024];
                    assert_ne!(socket.read(&mut request).await.unwrap(), 0);
                    socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                }
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let read = socket.read(&mut request).await.unwrap();
                assert_ne!(read, 0);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-goog-generation: {generation}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                socket.write_all(header.as_bytes()).await.unwrap();
                let _ = socket.write_all(bytes).await;
            });
            let archive = Archive {
                version: VERSION.to_owned(),
                generation: 42,
                size: expected.len() as u64,
                crc32c: crc32c::crc32c(expected),
                md5: Md5::digest(expected).into(),
                url: Url::parse(&format!("http://{address}/archive")).unwrap(),
            };
            assert_eq!(
                download(&client, &archive, scratch.path()).await.is_ok(),
                accepted
            );
            server.await.unwrap();
        }
    }
}
