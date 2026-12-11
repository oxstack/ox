//! Disk cache for upstream `/models` discovery and Codex's bundled model catalog.
//!
//! Caches are strictly best-effort accelerations: missing, corrupted, or unwritable
//! cache files fall back transparently to live discovery/subprocess reads. Setting
//! `OX_NO_MODEL_CACHE=1` disables both reads and writes.

use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{BufReader, BufWriter, Write as _},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use ring::digest::{Context as Sha256Context, SHA256, digest as sha256_digest};
use serde::{Deserialize, Serialize};

use crate::{
    catalog::{BundledModels, ModelSpec, ProviderModels},
    clients::ClientKind,
    provider::{SecretKey, Vendor},
};

pub(crate) const DISABLE_ENV: &str = "OX_NO_MODEL_CACHE";

const MODELS_CACHE_FILE: &str = "ox-models-cache.json";
const BUNDLED_CACHE_FILE: &str = "ox-bundled-codex-models.json";
const CACHE_VERSION: u32 = 1;
const MODEL_CACHE_TTL_SECS: u64 = 30 * 60;
const MAX_CACHED_VENDORS: usize = 64;
const SMALL_SCRIPT_HASH_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum DiscoveryCache<'a> {
    Off,
    Use(&'a Path),
    Refresh(&'a Path),
}

impl<'a> DiscoveryCache<'a> {
    pub(crate) fn home(self) -> Option<&'a Path> {
        match self {
            Self::Off => None,
            Self::Use(home) | Self::Refresh(home) => (!disabled()).then_some(home),
        }
    }

    pub(crate) fn reads_cache(self) -> bool {
        matches!(self, Self::Use(_)) && !disabled()
    }
}

pub(crate) fn disabled() -> bool {
    std::env::var_os(DISABLE_ENV).is_some_and(|value| {
        let trimmed = value.to_string_lossy();
        let trimmed = trimmed.trim();
        !trimmed.is_empty() && trimmed != "0"
    })
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Default, Serialize, Deserialize)]
struct ModelsCacheFile {
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, CachedVendorModels>,
}

#[derive(Clone, Serialize, Deserialize)]
struct CachedVendorModels {
    fetched_at: u64,
    specs: Vec<ModelSpec>,
}

pub(crate) struct ModelsCache {
    path: std::path::PathBuf,
    file: ModelsCacheFile,
    dirty: bool,
}

impl ModelsCache {
    pub(crate) fn load(home: &Path) -> Self {
        let path = home.join(MODELS_CACHE_FILE);
        let file = fs::File::open(&path)
            .ok()
            .and_then(|file| {
                serde_json::from_reader::<_, ModelsCacheFile>(BufReader::new(file)).ok()
            })
            .filter(|cache| cache.version == CACHE_VERSION)
            .unwrap_or(ModelsCacheFile {
                version: CACHE_VERSION,
                entries: BTreeMap::new(),
            });
        Self {
            path,
            file,
            dirty: false,
        }
    }

    pub(crate) fn vendor_key(
        vendor: &Vendor,
        key: &SecretKey,
        harness: Option<ClientKind>,
    ) -> String {
        let key_digest = sha256_digest(&SHA256, key.expose().as_bytes());
        let harness_tag = match harness {
            Some(ClientKind::Codex) => "codex",
            Some(ClientKind::Claude) => "claude",
            None => "shared",
        };
        let mut hasher = Sha256Context::new(&SHA256);
        hasher.update(vendor.models_url.as_str().as_bytes());
        hasher.update(&[0]);
        hasher.update(vendor.wire.as_str().as_bytes());
        hasher.update(&[0]);
        hasher.update(harness_tag.as_bytes());
        hasher.update(&[0]);
        hasher.update(key_digest.as_ref());
        hex::encode(hasher.finish().as_ref())
    }

    pub(crate) fn get_fresh(&self, cache_key: &str) -> Option<ProviderModels> {
        let entry = self.file.entries.get(cache_key)?;
        let now = now_unix_secs();
        if now.saturating_sub(entry.fetched_at) < MODEL_CACHE_TTL_SECS {
            Some(ProviderModels::from_specs(entry.specs.clone()))
        } else {
            None
        }
    }

    pub(crate) fn get_any(&self, cache_key: &str) -> Option<ProviderModels> {
        self.file
            .entries
            .get(cache_key)
            .map(|entry| ProviderModels::from_specs(entry.specs.clone()))
    }

    pub(crate) fn put(&mut self, cache_key: String, specs: Vec<ModelSpec>) {
        self.file.version = CACHE_VERSION;
        self.file.entries.insert(
            cache_key,
            CachedVendorModels {
                fetched_at: now_unix_secs(),
                specs,
            },
        );
        self.cap_entries();
        self.dirty = true;
    }

    fn cap_entries(&mut self) {
        if self.file.entries.len() <= MAX_CACHED_VENDORS {
            return;
        }
        let excess = self.file.entries.len() - MAX_CACHED_VENDORS;
        let mut by_age: Vec<(u64, String)> = self
            .file
            .entries
            .iter()
            .map(|(key, entry)| (entry.fetched_at, key.clone()))
            .collect();
        by_age.select_nth_unstable(excess);
        for (_, key) in by_age.into_iter().take(excess) {
            self.file.entries.remove(&key);
        }
    }

    pub(crate) fn save_if_dirty(&self) {
        if !self.dirty {
            return;
        }
        let _ = write_json_atomic_private(&self.path, &self.file);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct BinaryFingerprint {
    canonical_path: String,
    len: u64,
    mtime_sec: u64,
    mtime_nanos: u32,
    ino: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script_sha256: Option<String>,
}

impl BinaryFingerprint {
    fn of(exe: &Path) -> Option<Self> {
        let canonical = fs::canonicalize(exe).ok()?;
        let meta = fs::metadata(&canonical).ok()?;
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt as _;
            meta.ino()
        };
        #[cfg(not(unix))]
        let ino = 0;
        let script_sha256 = if meta.len() <= SMALL_SCRIPT_HASH_LIMIT {
            let bytes = fs::read(&canonical).ok()?;
            Some(hex::encode(sha256_digest(&SHA256, &bytes).as_ref()))
        } else {
            None
        };
        Some(Self {
            canonical_path: canonical.to_string_lossy().into_owned(),
            len: meta.len(),
            mtime_sec: modified.as_secs(),
            mtime_nanos: modified.subsec_nanos(),
            ino,
            script_sha256,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct BundledCacheFile {
    version: u32,
    fingerprint: BinaryFingerprint,
    catalog: BundledModels,
}

pub(crate) fn load_bundled(codex_home: &Path, codex_exe: &Path) -> Option<BundledModels> {
    if disabled() {
        return None;
    }
    let fingerprint = BinaryFingerprint::of(codex_exe)?;
    let path = codex_home.join(BUNDLED_CACHE_FILE);
    let file = fs::File::open(&path).ok()?;
    let cached: BundledCacheFile = serde_json::from_reader(BufReader::new(file)).ok()?;
    (cached.version == CACHE_VERSION && cached.fingerprint == fingerprint).then_some(cached.catalog)
}

pub(crate) fn save_bundled(codex_home: &Path, codex_exe: &Path, catalog: &BundledModels) {
    if disabled() {
        return;
    }
    let Some(fingerprint) = BinaryFingerprint::of(codex_exe) else {
        return;
    };
    let payload = BundledCacheFile {
        version: CACHE_VERSION,
        fingerprint,
        catalog: catalog.clone(),
    };
    let _ = write_json_atomic_private(&codex_home.join(BUNDLED_CACHE_FILE), &payload);
}

fn write_json_atomic_private<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("cache path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("invalid cache filename"))?;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(std::io::Error::other)?;
    let temporary = parent.join(format!(".{file_name}.tmp-{}", hex::encode(random)));
    let write_result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&temporary)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, value).map_err(std::io::Error::other)?;
        writer.flush()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Wire;

    fn sample_vendor(url: &str, wire: Wire) -> Vendor {
        let base = reqwest::Url::parse(url).unwrap();
        let models_url = reqwest::Url::parse(&format!("{url}/models")).unwrap();
        Vendor {
            key: "demo".into(),
            name: "Demo".into(),
            base_url: base,
            models_url,
            env_key: Some("DEMO_KEY".into()),
            wire,
            discovery: true,
            models: Vec::new(),
            openrouter_provider: None,
            max_output_tokens: None,
            anthropic: Default::default(),
            chat: Default::default(),
        }
    }

    #[test]
    fn models_cache_round_trips_and_never_stores_plaintext_key() {
        let dir = tempfile::tempdir().unwrap();
        let vendor = sample_vendor("https://api.example.test/v1", Wire::Responses);
        let secret = SecretKey::new("sk-super-secret-plaintext-token-9999".into());
        let key = ModelsCache::vendor_key(&vendor, &secret, Some(ClientKind::Codex));

        let spec = ModelSpec {
            id: "demo-1".into(),
            alias: None,
            name: Some("Demo 1".into()),
            context_window: Some(200_000),
            max_output_tokens: Some(8192),
            input_modalities: vec!["text".into()],
            reasoning_efforts: vec!["medium".into(), "high".into()],
            default_reasoning_effort: Some("medium".into()),
            reasoning_mandatory: false,
            endpoints: vec!["/api/v1/responses".into()],
            supports_tools: Some(true),
        };

        let mut cache = ModelsCache::load(dir.path());
        cache.put(key.clone(), vec![spec.clone()]);
        cache.save_if_dirty();

        let raw = fs::read_to_string(dir.path().join(MODELS_CACHE_FILE)).unwrap();
        assert!(!raw.contains("sk-super-secret-plaintext-token-9999"));

        let reloaded = ModelsCache::load(dir.path());
        let hit = reloaded.get_fresh(&key).expect("fresh cache hit");
        assert_eq!(hit.specs(), &[spec]);

        // Switching API key produces a distinct cache key and misses cleanly.
        let other_secret = SecretKey::new("sk-different-key-8888".into());
        let other_key = ModelsCache::vendor_key(&vendor, &other_secret, Some(ClientKind::Codex));
        assert_ne!(key, other_key);
        assert!(reloaded.get_fresh(&other_key).is_none());
    }

    #[test]
    fn bundled_cache_invalidates_when_script_contents_change() {
        let dir = tempfile::tempdir().unwrap();
        let fake_codex = dir.path().join("codex");
        fs::write(&fake_codex, "#!/bin/sh\necho v1\n").unwrap();
        let catalog: BundledModels =
            serde_json::from_value(serde_json::json!({"models": [{"slug": "gpt-5"}]})).unwrap();

        save_bundled(dir.path(), &fake_codex, &catalog);
        assert!(load_bundled(dir.path(), &fake_codex).is_some());

        // Modifying the small script invalidates the cached catalog immediately
        // even if mtime falls within the same second.
        fs::write(&fake_codex, "#!/bin/sh\necho v2\n").unwrap();
        assert!(load_bundled(dir.path(), &fake_codex).is_none());
    }
}
