use crate::{
    Kind, MAX_PROVENANCE_CHARS, MemoryEntry, MemoryError, MemoryProvenance, NewMemory, RecallHit,
    RecallQuery, Scope, Sensitivity, format_tier1_brief, generate_id, normalize_capability,
    normalize_provenance_field, normalize_tags, normalize_text, now_ms, now_secs, rank_memories,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    os::fd::AsRawFd,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    entries: Vec<MemoryEntry>,
    #[serde(default, flatten, skip_serializing_if = "BTreeMap::is_empty")]
    extra: BTreeMap<String, serde_json::Value>,
}

impl Default for StoreFile {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            next_seq: 0,
            entries: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl StoreFile {
    fn normalize_seq(&mut self) {
        let max_existing = self.entries.iter().map(|e| e.seq).max().unwrap_or(0);
        if self.next_seq < max_existing {
            self.next_seq = max_existing;
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let next = self.next_seq.saturating_add(1);
        self.next_seq = next;
        next
    }
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

const KNOWN_CLEARED_PROVENANCE_TAGS: &[&str] =
    &["source_run", "verified", "applies_to_capability", "stale"];

fn normalize_entry_provenance(entry: &mut MemoryEntry) {
    entry.source_run = entry
        .source_run
        .as_deref()
        .and_then(|s| normalize_provenance_field(s, MAX_PROVENANCE_CHARS));
    entry.verified_at = entry.verified_at.filter(|ts| *ts > 0);
    entry.verified_host = entry
        .verified_host
        .as_deref()
        .and_then(|s| normalize_provenance_field(s, MAX_PROVENANCE_CHARS));
    entry.applies_to_capability = entry
        .applies_to_capability
        .as_deref()
        .and_then(normalize_capability);
    entry.stale_reason = entry
        .stale_reason
        .as_deref()
        .and_then(|s| normalize_provenance_field(s, MAX_PROVENANCE_CHARS));
    if entry.stale_reason.is_none() {
        entry.stale_since = None;
    }
    entry
        .cleared_provenance
        .retain(|tag| KNOWN_CLEARED_PROVENANCE_TAGS.contains(&tag.as_str()));
    if entry.source_run.is_some() {
        entry.cleared_provenance.remove("source_run");
    }
    if entry.verified_at.is_some() || entry.verified_host.is_some() {
        entry.cleared_provenance.remove("verified");
    }
    if entry.applies_to_capability.is_some() {
        entry.cleared_provenance.remove("applies_to_capability");
    }
    if entry.stale_reason.is_some() {
        entry.cleared_provenance.remove("stale");
    }
}

/// When a newer revision arrives from an older release (which omits provenance fields and
/// unknown `extra` fields rather than recording explicit clears in `cleared_provenance`),
/// preserve the omitted metadata from `local`.
fn preserve_omitted_fields_from_local(newer: &mut MemoryEntry, local: &MemoryEntry) {
    if newer.deleted || local.deleted {
        return;
    }
    if newer.source_run.is_none() && !newer.cleared_provenance.contains("source_run") {
        newer.source_run = local.source_run.clone();
    }
    if !newer.cleared_provenance.contains("verified") {
        if newer.verified_at.is_none() {
            newer.verified_at = local.verified_at;
        }
        if newer.verified_host.is_none() {
            newer.verified_host = local.verified_host.clone();
        }
    }
    if newer.applies_to_capability.is_none()
        && !newer.cleared_provenance.contains("applies_to_capability")
    {
        newer.applies_to_capability = local.applies_to_capability.clone();
    }
    if newer.stale_reason.is_none() && !newer.cleared_provenance.contains("stale") {
        newer.stale_reason = local.stale_reason.clone();
        newer.stale_since = local.stale_since;
    }
    for tag in &local.cleared_provenance {
        let superseded = match tag.as_str() {
            "source_run" => newer.source_run.is_some(),
            "verified" => newer.verified_at.is_some() || newer.verified_host.is_some(),
            "applies_to_capability" => newer.applies_to_capability.is_some(),
            "stale" => newer.stale_reason.is_some(),
            _ => true,
        };
        if !superseded {
            newer.cleared_provenance.insert(tag.clone());
        }
    }
    for (k, v) in &local.extra {
        newer.extra.entry(k.clone()).or_insert_with(|| v.clone());
    }
}

/// Converge provenance, `cleared_provenance` tombstones, and `extra` fields when two peers
/// exchange the exact same LWW revision `(updated_at_ms, source_host, deleted)` after one of them
/// merged a legacy peer edit.
///
/// Incoming `cleared_provenance` markers are merged into `local` BEFORE enriching `None` fields
/// so an explicit clear marker always wins over an un-cleared preserved value at equal revision
/// and all peers converge deterministically regardless of merge order.
fn enrich_equal_revision_from_remote(local: &mut MemoryEntry, remote: &MemoryEntry) -> bool {
    if local.deleted || remote.deleted {
        return false;
    }
    let mut changed = false;
    for tag in &remote.cleared_provenance {
        if !KNOWN_CLEARED_PROVENANCE_TAGS.contains(&tag.as_str()) {
            continue;
        }
        if local.cleared_provenance.insert(tag.clone()) {
            changed = true;
        }
        match tag.as_str() {
            "source_run" => {
                if local.source_run.take().is_some() {
                    changed = true;
                }
            }
            "verified" => {
                if local.verified_at.take().is_some() {
                    changed = true;
                }
                if local.verified_host.take().is_some() {
                    changed = true;
                }
            }
            "applies_to_capability" => {
                if local.applies_to_capability.take().is_some() {
                    changed = true;
                }
            }
            "stale" => {
                if local.stale_reason.take().is_some() {
                    changed = true;
                }
                if local.stale_since.take().is_some() {
                    changed = true;
                }
            }
            _ => {}
        }
    }
    if local.source_run.is_none()
        && !local.cleared_provenance.contains("source_run")
        && remote.source_run.is_some()
    {
        local.source_run = remote.source_run.clone();
        changed = true;
    }
    if !local.cleared_provenance.contains("verified") {
        if local.verified_at.is_none() && remote.verified_at.is_some() {
            local.verified_at = remote.verified_at;
            changed = true;
        }
        if local.verified_host.is_none() && remote.verified_host.is_some() {
            local.verified_host = remote.verified_host.clone();
            changed = true;
        }
    }
    if local.applies_to_capability.is_none()
        && !local.cleared_provenance.contains("applies_to_capability")
        && remote.applies_to_capability.is_some()
    {
        local.applies_to_capability = remote.applies_to_capability.clone();
        changed = true;
    }
    if local.stale_reason.is_none()
        && !local.cleared_provenance.contains("stale")
        && remote.stale_reason.is_some()
    {
        local.stale_reason = remote.stale_reason.clone();
        local.stale_since = remote.stale_since;
        changed = true;
    }
    for (k, v) in &remote.extra {
        if let std::collections::btree_map::Entry::Vacant(e) = local.extra.entry(k.clone()) {
            e.insert(v.clone());
            changed = true;
        }
    }
    changed
}

fn enrich_equal_or_older_extra(
    local: &mut MemoryEntry,
    incoming: &MemoryEntry,
    same_revision: bool,
) -> bool {
    if local.deleted || incoming.deleted {
        return false;
    }
    let mut changed = if same_revision {
        enrich_equal_revision_from_remote(local, incoming)
    } else {
        false
    };
    for (k, v) in &incoming.extra {
        if let std::collections::btree_map::Entry::Vacant(e) = local.extra.entry(k.clone()) {
            e.insert(v.clone());
            changed = true;
        }
    }
    changed
}

/// Result of upserting a memory entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpsertOutcome {
    Created(MemoryEntry),
    Updated(MemoryEntry),
    Deduplicated(MemoryEntry),
}

impl UpsertOutcome {
    pub fn entry(&self) -> &MemoryEntry {
        match self {
            Self::Created(e) | Self::Updated(e) | Self::Deduplicated(e) => e,
        }
    }

    pub fn action(&self) -> &'static str {
        match self {
            Self::Created(_) => "created",
            Self::Updated(_) => "updated",
            Self::Deduplicated(_) => "deduplicated",
        }
    }
}

/// Result of an exact, revision-checked text edit.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EditOutcome {
    Saved(MemoryEntry),
    Stale,
    Unavailable,
}

/// Result of reverifying a memory entry against the active host's capabilities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReverifyOutcome {
    Verified(MemoryEntry),
    StillStale { entry: MemoryEntry, reason: String },
}

/// Summary of a remote LWW sync merge.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MergeStats {
    pub inserted: usize,
    pub updated: usize,
    pub ignored: usize,
    pub rejected_local_only: usize,
}

/// File-backed, lock-protected memory store.
#[derive(Clone, Debug)]
pub struct MemoryStore {
    path: PathBuf,
}

impl MemoryStore {
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn open_default() -> Result<Self, MemoryError> {
        Ok(Self::open(crate::default_store_path()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Create, update (by `id`), or deduplicate a memory entry.
    pub fn upsert(&self, input: NewMemory) -> Result<UpsertOutcome, MemoryError> {
        self.upsert_with_provenance(input, MemoryProvenance::default())
    }

    /// Create, update (by `id`), or deduplicate a memory entry with optional provenance metadata.
    pub fn upsert_with_provenance(
        &self,
        input: NewMemory,
        provenance: MemoryProvenance,
    ) -> Result<UpsertOutcome, MemoryError> {
        let text = normalize_text(&input.text)?;
        let tags = normalize_tags(&input.tags);
        let provenance = provenance.normalized();

        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();

        if let Some(id) = input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let idx = file
                .entries
                .iter()
                .position(|e| e.id == id)
                .ok_or_else(|| MemoryError::NotFound(format!("No memory found with id '{id}'.")))?;
            if file.entries[idx].deleted {
                return Err(MemoryError::InvalidInput(format!(
                    "Memory '{id}' was removed; create a new memory instead of resurrecting it."
                )));
            }
            if file.entries[idx].scope != input.scope {
                return Err(MemoryError::InvalidInput(format!(
                    "Cannot change scope of memory '{id}' in place; forget it and create a new memory."
                )));
            }
            if input.sensitivity < file.entries[idx].sensitivity {
                return Err(MemoryError::InvalidInput(format!(
                    "Cannot lower sensitivity of memory '{id}' from {} to {} in place.",
                    file.entries[idx].sensitivity, input.sensitivity
                )));
            }
            // Promoting a previously shareable entry to LocalOnly withdraws the old shared ID
            // via a payload-free exportable tombstone and stores the local-only copy under a new ID.
            if file.entries[idx].sensitivity != Sensitivity::LocalOnly
                && input.sensitivity == Sensitivity::LocalOnly
            {
                let created_at_ms = file.entries[idx].created_at_ms;
                let prev_source_run = provenance
                    .source_run
                    .or_else(|| file.entries[idx].source_run.clone());
                let prev_verified_at = provenance.verified_at.or(file.entries[idx].verified_at);
                let prev_verified_host = provenance
                    .verified_host
                    .or_else(|| file.entries[idx].verified_host.clone());
                let prev_capability = provenance
                    .applies_to_capability
                    .or_else(|| file.entries[idx].applies_to_capability.clone());
                let mut prev_cleared = file.entries[idx].cleared_provenance.clone();
                if prev_source_run.is_some() {
                    prev_cleared.remove("source_run");
                }
                if prev_verified_at.is_some() || prev_verified_host.is_some() {
                    prev_cleared.remove("verified");
                }
                if prev_capability.is_some() {
                    prev_cleared.remove("applies_to_capability");
                }
                if file.entries[idx].stale_reason.is_some()
                    || file.entries[idx].stale_since.is_some()
                {
                    prev_cleared.insert("stale".into());
                }
                let prev_extra = file.entries[idx].extra.clone();
                let tomb_seq = file.alloc_seq();
                let old = &mut file.entries[idx];
                old.scrub_for_tombstone();
                old.updated_at_ms = now.max(old.updated_at_ms.saturating_add(1));
                old.source_host = input.source_host.clone();
                old.seq = tomb_seq;

                let mut new_id = generate_id();
                while file.entries.iter().any(|e| e.id == new_id) {
                    new_id = generate_id();
                }
                let new_seq = file.alloc_seq();
                let promoted = MemoryEntry {
                    id: new_id,
                    scope: input.scope,
                    kind: input.kind,
                    sensitivity: Sensitivity::LocalOnly,
                    text,
                    tags,
                    pin: input.pin,
                    created_at_ms,
                    updated_at_ms: now,
                    source_host: input.source_host,
                    seq: new_seq,
                    deleted: false,
                    source_run: prev_source_run,
                    verified_at: prev_verified_at,
                    verified_host: prev_verified_host,
                    applies_to_capability: prev_capability,
                    stale_reason: None,
                    stale_since: None,
                    cleared_provenance: prev_cleared,
                    extra: prev_extra,
                };
                file.entries.push(promoted.clone());
                self.write_unlocked(&file)?;
                return Ok(UpsertOutcome::Updated(promoted));
            }

            let seq = file.alloc_seq();
            let entry = &mut file.entries[idx];
            entry.kind = input.kind;
            entry.sensitivity = input.sensitivity;
            entry.text = text;
            entry.tags = tags;
            entry.pin = input.pin;
            if let Some(run) = provenance.source_run {
                entry.source_run = Some(run);
                entry.cleared_provenance.remove("source_run");
            }
            if let Some(at) = provenance.verified_at {
                entry.verified_at = Some(at);
                entry.cleared_provenance.remove("verified");
            }
            if let Some(host) = provenance.verified_host {
                entry.verified_host = Some(host);
                entry.cleared_provenance.remove("verified");
            }
            if provenance.applies_to_capability.is_some() {
                entry.applies_to_capability = provenance.applies_to_capability;
                entry.cleared_provenance.remove("applies_to_capability");
            }
            if entry.stale_reason.is_some() || entry.stale_since.is_some() {
                entry.cleared_provenance.insert("stale".into());
            }
            entry.stale_reason = None;
            entry.stale_since = None;
            entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
            entry.source_host = input.source_host;
            entry.seq = seq;
            let saved = entry.clone();
            self.write_unlocked(&file)?;
            return Ok(UpsertOutcome::Updated(saved));
        }

        // Deduplicate only within the exact same (scope, kind, sensitivity) boundary.
        let existing_idx = file.entries.iter().position(|e| {
            !e.deleted
                && e.scope == input.scope
                && e.kind == input.kind
                && e.sensitivity == input.sensitivity
                && e.text.eq_ignore_ascii_case(&text)
        });
        if let Some(idx) = existing_idx {
            let mut changed = false;
            if !file.entries[idx].pin && input.pin {
                file.entries[idx].pin = true;
                changed = true;
            }
            for tag in tags {
                if !file.entries[idx].tags.contains(&tag)
                    && file.entries[idx].tags.len() < crate::MAX_TAGS
                {
                    file.entries[idx].tags.push(tag);
                    changed = true;
                }
            }
            if let Some(run) = provenance.source_run
                && file.entries[idx].source_run.as_deref() != Some(run.as_str())
            {
                file.entries[idx].source_run = Some(run);
                file.entries[idx].cleared_provenance.remove("source_run");
                changed = true;
            }
            if let Some(at) = provenance.verified_at {
                let had_stale = file.entries[idx].stale_reason.is_some()
                    || file.entries[idx].stale_since.is_some();
                if file.entries[idx].verified_at != Some(at) || had_stale {
                    file.entries[idx].verified_at = Some(at);
                    file.entries[idx].cleared_provenance.remove("verified");
                    file.entries[idx].clear_provenance_fields(&["stale"]);
                    changed = true;
                }
            }
            if let Some(host) = provenance.verified_host
                && file.entries[idx].verified_host.as_deref() != Some(host.as_str())
            {
                file.entries[idx].verified_host = Some(host);
                file.entries[idx].cleared_provenance.remove("verified");
                changed = true;
            }
            if let Some(cap) = provenance.applies_to_capability
                && file.entries[idx].applies_to_capability.as_deref() != Some(cap.as_str())
            {
                file.entries[idx].applies_to_capability = Some(cap);
                file.entries[idx]
                    .cleared_provenance
                    .remove("applies_to_capability");
                changed = true;
            }
            if changed {
                let seq = file.alloc_seq();
                let entry = &mut file.entries[idx];
                entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
                entry.source_host = input.source_host;
                entry.seq = seq;
                let saved = entry.clone();
                self.write_unlocked(&file)?;
                return Ok(UpsertOutcome::Updated(saved));
            }
            return Ok(UpsertOutcome::Deduplicated(file.entries[idx].clone()));
        }

        let mut id = generate_id();
        while file.entries.iter().any(|e| e.id == id) {
            id = generate_id();
        }
        let seq = file.alloc_seq();
        let entry = MemoryEntry {
            id,
            scope: input.scope,
            kind: input.kind,
            sensitivity: input.sensitivity,
            text,
            tags,
            pin: input.pin,
            created_at_ms: now,
            updated_at_ms: now,
            source_host: input.source_host,
            seq,
            deleted: false,
            source_run: provenance.source_run,
            verified_at: provenance.verified_at,
            verified_host: provenance.verified_host,
            applies_to_capability: provenance.applies_to_capability,
            stale_reason: None,
            stale_since: None,
            cleared_provenance: BTreeSet::new(),
            extra: BTreeMap::new(),
        };
        file.entries.push(entry.clone());
        self.write_unlocked(&file)?;
        Ok(UpsertOutcome::Created(entry))
    }

    /// Tombstone-delete a memory entry by id.
    ///
    /// Clears `text`, `tags`, and provenance so tombstones remain payload-free during peer sync.
    pub fn forget(&self, id: &str, source_host: &str) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && !e.deleted)
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.scrub_for_tombstone();
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = source_host.to_string();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    /// Edit text without changing scope, sensitivity, or a newer revision of the entry.
    pub fn edit_text(
        &self,
        id: &str,
        expected_seq: u64,
        text: &str,
        source_host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        match self
            .edit_text_matching(id, expected_seq, text, source_host, |entry| !entry.deleted)?
        {
            EditOutcome::Saved(saved) => Ok(saved),
            EditOutcome::Stale => Err(MemoryError::InvalidInput(
                "This memory changed on the host. Refresh it before editing.".into(),
            )),
            EditOutcome::Unavailable => Err(MemoryError::NotFound(
                "This memory is no longer available.".into(),
            )),
        }
    }

    /// Edit only a private, local preference in this canonical project.
    pub fn edit_project_preference(
        &self,
        project: &str,
        id: &str,
        expected_seq: u64,
        text: &str,
        host: &str,
    ) -> Result<EditOutcome, MemoryError> {
        self.edit_text_matching(id, expected_seq, text, host, |entry| {
            entry.is_editable_project_preference(project, host)
        })
    }

    /// Edit any active entry visible to this project or host (global, project, or host).
    pub fn edit_for_project(
        &self,
        project: &str,
        id: &str,
        expected_seq: u64,
        text: &str,
        host: &str,
    ) -> Result<EditOutcome, MemoryError> {
        self.edit_text_matching(id, expected_seq, text, host, |entry| {
            !entry.deleted && entry.scope.applies_to(Some(project), Some(host))
        })
    }

    /// Edit any active entry on the host without silently overwriting a newer revision.
    pub fn edit_entry(
        &self,
        id: &str,
        expected_seq: u64,
        text: &str,
        source_host: &str,
    ) -> Result<EditOutcome, MemoryError> {
        self.edit_text_matching(id, expected_seq, text, source_host, |entry| !entry.deleted)
    }

    /// Pin or unpin an active entry visible to this project or host.
    pub fn set_pin_for_project(
        &self,
        project: &str,
        id: &str,
        pin: bool,
        host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && !e.deleted && e.scope.applies_to(Some(project), Some(host)))
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.pin = pin;
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = host.to_string();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    /// Tombstone-delete an active entry visible to this project or host.
    pub fn forget_for_project(
        &self,
        project: &str,
        id: &str,
        host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && !e.deleted && e.scope.applies_to(Some(project), Some(host)))
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.scrub_for_tombstone();
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = host.to_string();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    /// Flag an active memory entry stale (e.g. when a verified command fails or a host loses a capability).
    pub fn mark_stale(
        &self,
        id: &str,
        reason: &str,
        stale_at_secs: i64,
        source_host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let reason = normalize_provenance_field(reason, MAX_PROVENANCE_CHARS).ok_or_else(|| {
            MemoryError::InvalidInput("Provide a non-empty stale reason.".to_string())
        })?;
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && !e.deleted)
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.stale_reason = Some(reason);
        entry.stale_since = Some(entry.stale_since.unwrap_or(stale_at_secs.max(1)));
        entry.cleared_provenance.remove("stale");
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = source_host.to_string();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    /// Re-check capability requirements and refresh `verified_at` / `verified_host`, or persist
    /// the missing-capability stale reason when the required capability is still absent.
    pub fn reverify(
        &self,
        id: &str,
        host: &str,
        available_capabilities: Option<&BTreeSet<String>>,
        verified_at_secs: i64,
    ) -> Result<ReverifyOutcome, MemoryError> {
        self.reverify_matching(id, host, available_capabilities, verified_at_secs, |e| {
            !e.deleted
        })
    }

    /// Project-scoped `reverify`.
    pub fn reverify_for_project(
        &self,
        project: &str,
        id: &str,
        host: &str,
        available_capabilities: Option<&BTreeSet<String>>,
        verified_at_secs: i64,
    ) -> Result<ReverifyOutcome, MemoryError> {
        self.reverify_matching(id, host, available_capabilities, verified_at_secs, |e| {
            !e.deleted && e.scope.applies_to(Some(project), Some(host))
        })
    }

    fn reverify_matching(
        &self,
        id: &str,
        host: &str,
        available_capabilities: Option<&BTreeSet<String>>,
        verified_at_secs: i64,
        eligible: impl Fn(&MemoryEntry) -> bool,
    ) -> Result<ReverifyOutcome, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let at = if verified_at_secs > 0 {
            verified_at_secs
        } else {
            now_secs()
        };
        let idx = file
            .entries
            .iter()
            .position(|e| e.id == id && eligible(e))
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        if let Some(cap) = file.entries[idx]
            .applies_to_capability
            .as_deref()
            .and_then(normalize_capability)
            && let Some(caps) = available_capabilities
            && !crate::capability_satisfied(&cap, caps)
        {
            let reason = format!("Capability '{cap}' is still unavailable on {host}.");
            let seq = file.alloc_seq();
            let entry = &mut file.entries[idx];
            entry.stale_reason = Some(reason.clone());
            entry.stale_since = Some(entry.stale_since.unwrap_or(at));
            entry.cleared_provenance.remove("stale");
            entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
            entry.source_host = host.to_owned();
            entry.seq = seq;
            let saved = entry.clone();
            self.write_unlocked(&file)?;
            return Ok(ReverifyOutcome::StillStale {
                entry: saved,
                reason,
            });
        }
        let seq = file.alloc_seq();
        let entry = &mut file.entries[idx];
        entry.verified_at = Some(at);
        entry.verified_host = normalize_provenance_field(host, MAX_PROVENANCE_CHARS);
        entry.cleared_provenance.remove("verified");
        entry.stale_reason = None;
        entry.stale_since = None;
        entry.cleared_provenance.insert("stale".into());
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = host.to_owned();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(ReverifyOutcome::Verified(saved))
    }

    /// Acknowledge and keep an entry ("Keep" lifecycle action), clearing any persisted stale marker.
    pub fn keep_fresh(&self, id: &str, host: &str) -> Result<MemoryEntry, MemoryError> {
        self.keep_fresh_matching(id, host, |e| !e.deleted)
    }

    /// Project-scoped `keep_fresh`.
    pub fn keep_fresh_for_project(
        &self,
        project: &str,
        id: &str,
        host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        self.keep_fresh_matching(id, host, |e| {
            !e.deleted && e.scope.applies_to(Some(project), Some(host))
        })
    }

    fn keep_fresh_matching(
        &self,
        id: &str,
        host: &str,
        eligible: impl Fn(&MemoryEntry) -> bool,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && eligible(e))
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.stale_reason = None;
        entry.stale_since = None;
        entry.cleared_provenance.insert("stale".into());
        if entry.verified_at.is_some() {
            entry.verified_at = Some(now_secs());
            entry.cleared_provenance.remove("verified");
        }
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = host.to_owned();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    fn edit_text_matching(
        &self,
        id: &str,
        expected_seq: u64,
        text: &str,
        source_host: &str,
        eligible: impl Fn(&MemoryEntry) -> bool,
    ) -> Result<EditOutcome, MemoryError> {
        let text = normalize_text(text)?;
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let Some(index) = file
            .entries
            .iter()
            .position(|entry| entry.id == id && eligible(entry))
        else {
            return Ok(EditOutcome::Unavailable);
        };
        if file.entries[index].seq != expected_seq {
            return Ok(EditOutcome::Stale);
        }
        let seq = file.alloc_seq();
        let now = now_ms();
        let entry = &mut file.entries[index];
        entry.text = text;
        if entry.stale_reason.is_some() || entry.stale_since.is_some() {
            entry.cleared_provenance.insert("stale".into());
        }
        entry.stale_reason = None;
        entry.stale_since = None;
        if entry.verified_at.is_some() {
            entry.verified_at = Some((now / 1000) as i64);
            entry.verified_host = normalize_provenance_field(source_host, MAX_PROVENANCE_CHARS);
            entry.cleared_provenance.remove("verified");
        }
        entry.seq = seq;
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = source_host.to_owned();
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(EditOutcome::Saved(saved))
    }

    /// Pin or unpin an active memory entry.
    pub fn set_pin(
        &self,
        id: &str,
        pin: bool,
        source_host: &str,
    ) -> Result<MemoryEntry, MemoryError> {
        let id = id.trim();
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let now = now_ms();
        let seq = file.alloc_seq();
        let entry = file
            .entries
            .iter_mut()
            .find(|e| e.id == id && !e.deleted)
            .ok_or_else(|| {
                MemoryError::NotFound(format!("No active memory found with id '{id}'."))
            })?;
        entry.pin = pin;
        entry.updated_at_ms = now.max(entry.updated_at_ms.saturating_add(1));
        entry.source_host = source_host.to_string();
        entry.seq = seq;
        let saved = entry.clone();
        self.write_unlocked(&file)?;
        Ok(saved)
    }

    /// List active entries, optionally filtered by scope, kind, and sensitivity ceiling.
    pub fn list(
        &self,
        scope: Option<&Scope>,
        kind: Option<Kind>,
        max_sensitivity: Sensitivity,
    ) -> Result<Vec<MemoryEntry>, MemoryError> {
        let entries = self.snapshot_entries()?;
        let mut items: Vec<MemoryEntry> = entries
            .into_iter()
            .filter(|e| {
                !e.deleted
                    && e.sensitivity <= max_sensitivity
                    && scope.is_none_or(|s| &e.scope == s)
                    && kind.is_none_or(|k| e.kind == k)
            })
            .collect();
        items.sort_by(|a, b| {
            b.pin
                .cmp(&a.pin)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(items)
    }

    /// Active memories available to the project or this host, without other projects.
    pub fn list_for_project(
        &self,
        project: &Path,
        host: &str,
        max_sensitivity: Sensitivity,
    ) -> Result<Vec<MemoryEntry>, MemoryError> {
        self.list_for_project_id(&crate::canonical_project_id(project), host, max_sensitivity)
    }

    /// Use an already resolved project ID for a single request's write and readback.
    pub fn list_for_project_id(
        &self,
        project: &str,
        host: &str,
        max_sensitivity: Sensitivity,
    ) -> Result<Vec<MemoryEntry>, MemoryError> {
        let project_scope = Scope::Project(project.to_owned());
        let host_scope = Scope::Host(host.to_owned());
        let mut entries = self.list(None, None, max_sensitivity)?;
        entries.retain(|entry| {
            entry.scope == Scope::Global
                || entry.scope == project_scope
                || entry.scope == host_scope
        });
        Ok(entries)
    }

    /// Rank and recall memories matching `query`.
    pub fn recall(&self, query: &RecallQuery) -> Result<Vec<RecallHit>, MemoryError> {
        let entries = self.snapshot_entries()?;
        Ok(rank_memories(&entries, query))
    }

    /// Build a compact, token-budgeted Tier-1 brief of pinned memories.
    pub fn tier1_brief(
        &self,
        project: Option<&str>,
        host: Option<&str>,
        max_sensitivity: Sensitivity,
        max_chars: usize,
    ) -> Result<Option<String>, MemoryError> {
        let entries = self.snapshot_entries()?;
        Ok(format_tier1_brief(
            &entries,
            project,
            host,
            max_sensitivity,
            max_chars,
        ))
    }

    /// Export non-`LocalOnly` entries with `seq > since_seq` (including payload-free tombstones)
    /// for peer synchronization. Returns `(entries, latest_seq)`.
    ///
    /// By construction, this API can never export `Sensitivity::LocalOnly` records.
    pub fn export_peer_since(
        &self,
        since_seq: u64,
    ) -> Result<(Vec<MemoryEntry>, u64), MemoryError> {
        let file = {
            let _lock = self.lock_shared()?;
            self.read_unlocked()?
        };
        let mut entries: Vec<MemoryEntry> = file
            .entries
            .into_iter()
            .filter(|e| e.seq > since_seq && e.sensitivity != Sensitivity::LocalOnly)
            .collect();
        entries.sort_by_key(|e| e.seq);
        Ok((entries, file.next_seq))
    }

    /// Conflict-free LWW merge of remote entries ordered by `(updated_at_ms, source_host)`.
    ///
    /// Rejects incoming `LocalOnly` records and never overwrites an existing local `LocalOnly` entry.
    pub fn merge_remote(&self, incoming: &[MemoryEntry]) -> Result<MergeStats, MemoryError> {
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let mut stats = MergeStats::default();
        let mut dirty = false;
        let mut by_id: std::collections::HashMap<String, usize> = file
            .entries
            .iter()
            .enumerate()
            .map(|(idx, e)| (e.id.clone(), idx))
            .collect();

        for remote in incoming {
            if remote.sensitivity == Sensitivity::LocalOnly {
                stats.rejected_local_only += 1;
                continue;
            }
            if remote.id.trim().is_empty()
                || remote.id.len() > 64
                || (!remote.deleted && remote.text.chars().count() > crate::MAX_TEXT_CHARS)
            {
                stats.ignored += 1;
                continue;
            }
            let mut sanitized = remote.clone();
            if sanitized.deleted {
                sanitized.scrub_for_tombstone();
            } else {
                sanitized.tags = normalize_tags(&sanitized.tags);
                normalize_entry_provenance(&mut sanitized);
            }
            if let Some(&idx) = by_id.get(&sanitized.id) {
                if file.entries[idx].sensitivity == Sensitivity::LocalOnly {
                    stats.rejected_local_only += 1;
                    continue;
                }
                let merged_sensitivity = file.entries[idx].sensitivity.max(sanitized.sensitivity);
                let cmp = (
                    sanitized.updated_at_ms,
                    sanitized.source_host.as_str(),
                    sanitized.deleted,
                )
                    .cmp(&(
                        file.entries[idx].updated_at_ms,
                        file.entries[idx].source_host.as_str(),
                        file.entries[idx].deleted,
                    ));
                if cmp == std::cmp::Ordering::Greater {
                    preserve_omitted_fields_from_local(&mut sanitized, &file.entries[idx]);
                    sanitized.sensitivity = merged_sensitivity;
                    sanitized.seq = file.alloc_seq();
                    file.entries[idx] = sanitized;
                    stats.updated += 1;
                    dirty = true;
                } else {
                    let mut changed = false;
                    if merged_sensitivity > file.entries[idx].sensitivity {
                        file.entries[idx].sensitivity = merged_sensitivity;
                        changed = true;
                    }
                    if cmp == std::cmp::Ordering::Equal
                        && enrich_equal_revision_from_remote(&mut file.entries[idx], &sanitized)
                    {
                        changed = true;
                    }
                    if changed {
                        let seq = file.alloc_seq();
                        file.entries[idx].seq = seq;
                        stats.updated += 1;
                        dirty = true;
                    } else {
                        stats.ignored += 1;
                    }
                }
            } else {
                sanitized.seq = file.alloc_seq();
                let idx = file.entries.len();
                by_id.insert(sanitized.id.clone(), idx);
                file.entries.push(sanitized);
                stats.inserted += 1;
                dirty = true;
            }
        }

        if dirty {
            self.write_unlocked(&file)?;
        }
        Ok(stats)
    }

    /// Same-host rolling-generation absorption (`other` -> `self`).
    ///
    /// Unlike `export_peer_since` + `merge_remote`, this runs within one host's local state
    /// boundary: it preserves `Sensitivity::LocalOnly` memories, tombstones, provenance fields,
    /// and unknown `extra` fields (both per-entry and store-level), and propagates any read,
    /// validation, or persistence failure to the caller.
    pub fn absorb_generation_store(&self, other: &MemoryStore) -> Result<MergeStats, MemoryError> {
        let other_file = {
            let _other_lock = other.lock_shared()?;
            other.read_unlocked()?
        };
        let _lock = self.lock_exclusive()?;
        let mut file = self.read_unlocked()?;
        let mut stats = MergeStats::default();
        let mut dirty = false;

        for (k, v) in other_file.extra {
            if let std::collections::btree_map::Entry::Vacant(e) = file.extra.entry(k) {
                e.insert(v);
                dirty = true;
            }
        }

        let mut by_id: std::collections::HashMap<String, usize> = file
            .entries
            .iter()
            .enumerate()
            .map(|(idx, e)| (e.id.clone(), idx))
            .collect();

        for incoming in other_file.entries {
            if incoming.id.trim().is_empty() || incoming.id.len() > 64 {
                return Err(MemoryError::InvalidInput(format!(
                    "Invalid memory ID '{}' in absorbed generation store.",
                    incoming.id
                )));
            }
            if !incoming.deleted && incoming.text.chars().count() > crate::MAX_TEXT_CHARS {
                return Err(MemoryError::InvalidInput(format!(
                    "Memory '{}' in absorbed generation store exceeds maximum text length.",
                    incoming.id
                )));
            }
            let mut sanitized = incoming;
            if sanitized.deleted {
                sanitized.scrub_for_tombstone();
            } else {
                sanitized.tags = normalize_tags(&sanitized.tags);
                normalize_entry_provenance(&mut sanitized);
            }
            if let Some(&idx) = by_id.get(&sanitized.id) {
                let merged_sensitivity = file.entries[idx].sensitivity.max(sanitized.sensitivity);
                let cmp = (
                    sanitized.updated_at_ms,
                    sanitized.source_host.as_str(),
                    sanitized.deleted,
                )
                    .cmp(&(
                        file.entries[idx].updated_at_ms,
                        file.entries[idx].source_host.as_str(),
                        file.entries[idx].deleted,
                    ));
                if cmp == std::cmp::Ordering::Greater {
                    preserve_omitted_fields_from_local(&mut sanitized, &file.entries[idx]);
                    sanitized.sensitivity = merged_sensitivity;
                    sanitized.seq = file.alloc_seq();
                    file.entries[idx] = sanitized;
                    stats.updated += 1;
                    dirty = true;
                } else {
                    let mut changed = false;
                    if merged_sensitivity > file.entries[idx].sensitivity {
                        file.entries[idx].sensitivity = merged_sensitivity;
                        changed = true;
                    }
                    if enrich_equal_or_older_extra(
                        &mut file.entries[idx],
                        &sanitized,
                        cmp == std::cmp::Ordering::Equal,
                    ) {
                        changed = true;
                    }
                    if changed {
                        let seq = file.alloc_seq();
                        file.entries[idx].seq = seq;
                        stats.updated += 1;
                        dirty = true;
                    } else {
                        stats.ignored += 1;
                    }
                }
            } else {
                sanitized.seq = file.alloc_seq();
                let idx = file.entries.len();
                by_id.insert(sanitized.id.clone(), idx);
                file.entries.push(sanitized);
                stats.inserted += 1;
                dirty = true;
            }
        }

        if dirty || !self.path.exists() {
            self.write_unlocked(&file)?;
        }
        Ok(stats)
    }

    fn snapshot_entries(&self) -> Result<Vec<MemoryEntry>, MemoryError> {
        let _lock = self.lock_shared()?;
        Ok(self.read_unlocked()?.entries)
    }

    /// Return the persisted [`Scope`] of any entry (live or tombstoned) matching `id`.
    pub fn scope_of(&self, id: &str) -> Result<Option<Scope>, MemoryError> {
        let _lock = self.lock_shared()?;
        Ok(self
            .read_unlocked()?
            .entries
            .into_iter()
            .find(|e| e.id == id)
            .map(|e| e.scope))
    }

    fn lock_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| "memory.json".into());
        name.push(".lock");
        self.path.with_file_name(name)
    }

    fn ensure_parent_dir(&self) -> Result<(), MemoryError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            if let Ok(meta) = fs::symlink_metadata(parent) {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(MemoryError::InvalidInput(format!(
                        "Refusing non-directory or symlink memory parent '{}'.",
                        parent.display()
                    )));
                }
            } else {
                fs::create_dir_all(parent)?;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    fn refuse_symlink(path: &Path) -> Result<(), MemoryError> {
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(MemoryError::InvalidInput(format!(
                "Refusing symlink at '{}'.",
                path.display()
            )));
        }
        Ok(())
    }

    fn lock_shared(&self) -> Result<FileLock, MemoryError> {
        self.lock_with(libc::LOCK_SH)
    }

    fn lock_exclusive(&self) -> Result<FileLock, MemoryError> {
        self.lock_with(libc::LOCK_EX)
    }

    fn lock_with(&self, op: libc::c_int) -> Result<FileLock, MemoryError> {
        self.ensure_parent_dir()?;
        let lock_path = self.lock_path();
        Self::refuse_symlink(&lock_path)?;
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)?;
        loop {
            let rc = unsafe { libc::flock(lock_file.as_raw_fd(), op) };
            if rc == 0 {
                return Ok(FileLock(lock_file));
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(MemoryError::Io(err));
            }
        }
    }

    fn read_unlocked(&self) -> Result<StoreFile, MemoryError> {
        Self::refuse_symlink(&self.path)?;
        match fs::read_to_string(&self.path) {
            Ok(raw) if raw.trim().is_empty() => Ok(StoreFile::default()),
            Ok(raw) => {
                let parsed: StoreFile = serde_json::from_str(&raw)?;
                if parsed.version != SCHEMA_VERSION {
                    return Err(MemoryError::InvalidInput(format!(
                        "Unsupported memory store schema version {} (expected {SCHEMA_VERSION}).",
                        parsed.version
                    )));
                }
                let mut parsed = parsed;
                parsed.normalize_seq();
                Ok(parsed)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(StoreFile::default()),
            Err(err) => Err(MemoryError::Io(err)),
        }
    }

    fn write_unlocked(&self, file: &StoreFile) -> Result<(), MemoryError> {
        self.ensure_parent_dir()?;
        Self::refuse_symlink(&self.path)?;
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
        let payload = serde_json::to_vec_pretty(file)?;
        tmp.write_all(&payload)?;
        tmp.write_all(b"\n")?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)
            .map_err(|e| MemoryError::Io(e.error))?;
        if let Ok(dir) = File::open(parent) {
            unsafe {
                let _ = libc::fsync(dir.as_raw_fd());
            }
        }
        Ok(())
    }
}

struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_edits_preserve_scope_and_reject_stale_revisions() {
        let temp = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(temp.path().join("memory.json"));
        let initial = store
            .upsert(new_mem(
                "Test in the sandbox.",
                Scope::Project("payments".into()),
                Kind::Preference,
                Sensitivity::LocalOnly,
                true,
            ))
            .unwrap();
        let initial = initial.entry();
        let updated = store
            .edit_text(
                &initial.id,
                initial.seq,
                "Keep tests in the sandbox.",
                "host-a",
            )
            .unwrap();
        assert_eq!(updated.scope, initial.scope);
        assert_eq!(updated.sensitivity, Sensitivity::LocalOnly);
        assert_eq!(updated.tags, initial.tags);
        assert!(updated.pin);
        assert!(
            store
                .edit_text(&initial.id, initial.seq, "Stale change.", "host-b")
                .is_err()
        );
        assert_eq!(
            store.list(None, None, Sensitivity::LocalOnly).unwrap(),
            vec![updated]
        );
    }

    #[test]
    fn a_project_preference_edit_updates_only_text_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.json"));
        let initial = store
            .upsert(new_mem(
                "Use the sandbox.",
                Scope::Project("project".into()),
                Kind::Preference,
                Sensitivity::Private,
                true,
            ))
            .unwrap()
            .entry()
            .clone();
        let EditOutcome::Saved(saved) = store
            .edit_project_preference(
                "project",
                &initial.id,
                initial.seq,
                " Keep tests\nin the sandbox. ",
                "host-a",
            )
            .unwrap()
        else {
            panic!("the current local preference is editable")
        };
        assert!(saved.seq > initial.seq);
        assert!(saved.updated_at_ms > initial.updated_at_ms);
        assert_eq!(
            saved,
            MemoryEntry {
                text: "Keep tests in the sandbox.".into(),
                seq: saved.seq,
                updated_at_ms: saved.updated_at_ms,
                ..initial.clone()
            }
        );
        let before = fs::read(store.path()).unwrap();
        assert_eq!(
            store
                .edit_project_preference(
                    "project",
                    &initial.id,
                    initial.seq,
                    "Stale edit",
                    "host-a"
                )
                .unwrap(),
            EditOutcome::Stale
        );
        assert_eq!(
            store
                .edit_project_preference(
                    "other-project",
                    &initial.id,
                    saved.seq,
                    "Wrong project",
                    "host-a"
                )
                .unwrap(),
            EditOutcome::Unavailable
        );
        assert_eq!(fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn project_edit_rechecks_eligibility_after_the_projected_version_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.json"));
        type Change = (&'static str, fn(&mut MemoryEntry));
        let changes: [Change; 4] = [
            ("scope", |entry| {
                entry.scope = Scope::Project("other-project".into())
            }),
            ("kind", |entry| entry.kind = Kind::Fact),
            ("source", |entry| entry.source_host = "host-b".into()),
            ("gone", |entry| entry.deleted = true),
        ];
        for (change, update) in changes {
            let initial = store
                .upsert(new_mem(
                    change,
                    Scope::Project("project".into()),
                    Kind::Preference,
                    Sensitivity::Private,
                    false,
                ))
                .unwrap()
                .entry()
                .clone();
            assert!(initial.is_editable_project_preference("project", "host-a"));
            let mut replacement = initial.clone();
            replacement.updated_at_ms += 1;
            update(&mut replacement);
            assert_eq!(store.merge_remote(&[replacement]).unwrap().updated, 1);
            let before = fs::read(store.path()).unwrap();
            let current = store
                .snapshot_entries()
                .unwrap()
                .into_iter()
                .find(|entry| entry.id == initial.id)
                .unwrap();
            assert!(!current.is_editable_project_preference("project", "host-a"));
            for seq in [initial.seq, current.seq] {
                assert_eq!(
                    store
                        .edit_project_preference(
                            "project",
                            &initial.id,
                            seq,
                            "Refused edit",
                            "host-a"
                        )
                        .unwrap(),
                    EditOutcome::Unavailable,
                    "{change}"
                );
            }
            assert_eq!(fs::read(store.path()).unwrap(), before);
        }
    }

    fn new_mem(
        text: &str,
        scope: Scope,
        kind: Kind,
        sensitivity: Sensitivity,
        pin: bool,
    ) -> NewMemory {
        NewMemory {
            id: None,
            scope,
            kind,
            sensitivity,
            text: text.to_string(),
            tags: vec!["Rust".to_string(), "OX".to_string()],
            pin,
            source_host: "host-a".to_string(),
        }
    }

    #[test]
    fn upsert_deduplicates_within_sensitivity_and_scrubs_tombstones() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.json"));

        let first = store
            .upsert(new_mem(
                "Use Claude subscription for private work.",
                Scope::Global,
                Kind::RoutingPolicy,
                Sensitivity::Private,
                false,
            ))
            .unwrap();
        assert_eq!(first.action(), "created");
        let id = first.entry().id.clone();

        // Exact duplicate with same sensitivity returns Deduplicated
        let dup = store
            .upsert(new_mem(
                "use claude subscription for private work.",
                Scope::Global,
                Kind::RoutingPolicy,
                Sensitivity::Private,
                false,
            ))
            .unwrap();
        assert_eq!(dup.action(), "deduplicated");
        assert_eq!(dup.entry().id, id);

        // Saving same text at a different sensitivity creates a distinct entry (no downgrade/leak)
        let public_copy = store
            .upsert(new_mem(
                "Use Claude subscription for private work.",
                Scope::Global,
                Kind::RoutingPolicy,
                Sensitivity::Public,
                false,
            ))
            .unwrap();
        assert_eq!(public_copy.action(), "created");
        assert_ne!(public_copy.entry().id, id);

        // Updating by id cannot lower sensitivity
        let downgrade = store.upsert(NewMemory {
            id: Some(id.clone()),
            ..new_mem(
                "Use Claude subscription for private work.",
                Scope::Global,
                Kind::RoutingPolicy,
                Sensitivity::Public,
                false,
            )
        });
        assert!(downgrade.is_err());

        // Forget leaves a payload-free tombstone excluded from list()
        store.forget(&id, "host-a").unwrap();
        let (exported, seq) = store.export_peer_since(0).unwrap();
        assert!(seq >= 3);
        let tomb = exported.iter().find(|e| e.id == id).unwrap();
        assert!(tomb.deleted);
        assert!(tomb.text.is_empty());
        assert!(tomb.tags.is_empty());
    }

    #[test]
    fn remote_sync_uses_monotonic_seq_respects_lww_and_blocks_local_only() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = MemoryStore::open(dir.path().join("a.json"));
        let store_b = MemoryStore::open(dir.path().join("b.json"));

        let shared = store_a
            .upsert(new_mem(
                "Prefer fast models for web research.",
                Scope::Global,
                Kind::RoutingPolicy,
                Sensitivity::Public,
                true,
            ))
            .unwrap()
            .entry()
            .clone();
        let local_secret = store_a
            .upsert(new_mem(
                "Local GPU box has 24GB VRAM.",
                Scope::Host("yoga".to_string()),
                Kind::Fact,
                Sensitivity::LocalOnly,
                false,
            ))
            .unwrap()
            .entry()
            .clone();

        // Peer export never returns LocalOnly
        let (exported, cursor) = store_a.export_peer_since(0).unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].id, shared.id);
        assert_eq!(store_a.export_peer_since(cursor).unwrap().0.len(), 0);

        // Merge into store_b inserts shared; attempting to force local_only is rejected
        let stats = store_b
            .merge_remote(&[shared.clone(), local_secret])
            .unwrap();
        assert_eq!(stats.inserted, 1);
        assert_eq!(stats.rejected_local_only, 1);

        // Newer update wins over older
        let mut newer = shared.clone();
        newer.text = "Prefer OpenRouter fast models for public research.".to_string();
        newer.updated_at_ms = shared.updated_at_ms + 50;
        newer.source_host = "host-b".to_string();
        let stats = store_a.merge_remote(&[newer.clone()]).unwrap();
        assert_eq!(stats.updated, 1);

        // Stale update is ignored
        let stats = store_a.merge_remote(&[shared]).unwrap();
        assert_eq!(stats.ignored, 1);
        let listed = store_a.list(None, None, Sensitivity::Private).unwrap();
        assert_eq!(listed[0].text, newer.text);
    }

    #[test]
    fn concurrent_writers_do_not_lose_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        let handles: Vec<_> = (0..4)
            .map(|worker| {
                let p = path.clone();
                std::thread::spawn(move || {
                    let store = MemoryStore::open(p);
                    for i in 0..10 {
                        store
                            .upsert(NewMemory {
                                id: None,
                                scope: Scope::Global,
                                kind: Kind::Fact,
                                sensitivity: Sensitivity::Private,
                                text: format!("worker {worker} fact {i}"),
                                tags: vec![format!("w{worker}")],
                                pin: false,
                                source_host: "host-a".to_string(),
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let store = MemoryStore::open(path);
        let items = store.list(None, None, Sensitivity::LocalOnly).unwrap();
        assert_eq!(items.len(), 40);
    }

    #[test]
    fn merge_remote_preserves_monotonic_sensitivity() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = MemoryStore::open(dir.path().join("a.json"));
        let store_b = MemoryStore::open(dir.path().join("b.json"));

        let base = store_a
            .upsert(new_mem(
                "Shared public note.",
                Scope::Global,
                Kind::Fact,
                Sensitivity::Public,
                false,
            ))
            .unwrap()
            .entry()
            .clone();
        store_b.merge_remote(std::slice::from_ref(&base)).unwrap();

        // Store A promotes to Private
        let promoted = store_a
            .upsert(NewMemory {
                id: Some(base.id.clone()),
                ..new_mem(
                    "Shared public note.",
                    Scope::Global,
                    Kind::Fact,
                    Sensitivity::Private,
                    false,
                )
            })
            .unwrap()
            .entry()
            .clone();

        // Store B concurrently edits still-Public copy with a higher timestamp
        let mut concurrent_public = base;
        concurrent_public.text = "Edited public copy.".to_string();
        concurrent_public.updated_at_ms = promoted.updated_at_ms + 100;
        concurrent_public.source_host = "host-b".to_string();

        // Merging B into A updates text, but NEVER downgrades sensitivity back to Public
        let stats = store_a.merge_remote(&[concurrent_public]).unwrap();
        assert_eq!(stats.updated, 1);
        let listed = store_a.list(None, None, Sensitivity::LocalOnly).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].text, "Edited public copy.");
        assert_eq!(listed[0].sensitivity, Sensitivity::Private);
    }

    #[test]
    fn promoting_shared_entry_to_local_only_withdraws_peer_copy() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = MemoryStore::open(dir.path().join("a.json"));
        let store_b = MemoryStore::open(dir.path().join("b.json"));

        let shared = store_a
            .upsert(new_mem(
                "Originally shared note.",
                Scope::Global,
                Kind::Fact,
                Sensitivity::Private,
                true,
            ))
            .unwrap()
            .entry()
            .clone();
        let (batch1, cursor1) = store_a.export_peer_since(0).unwrap();
        store_b.merge_remote(&batch1).unwrap();
        assert_eq!(
            store_b
                .list(None, None, Sensitivity::LocalOnly)
                .unwrap()
                .len(),
            1
        );

        // Promote to LocalOnly on store A
        let promoted = store_a
            .upsert(NewMemory {
                id: Some(shared.id.clone()),
                ..new_mem(
                    "Now strictly local note.",
                    Scope::Global,
                    Kind::Fact,
                    Sensitivity::LocalOnly,
                    true,
                )
            })
            .unwrap()
            .entry()
            .clone();
        assert_ne!(promoted.id, shared.id);
        assert_eq!(promoted.sensitivity, Sensitivity::LocalOnly);

        // Export delta from store A: only payload-free tombstone for old shared ID is exported
        let (batch2, _cursor2) = store_a.export_peer_since(cursor1).unwrap();
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0].id, shared.id);
        assert!(batch2[0].deleted);
        assert!(batch2[0].text.is_empty());

        // Merging delta into store B removes the old copy completely
        store_b.merge_remote(&batch2).unwrap();
        assert!(
            store_b
                .list(None, None, Sensitivity::LocalOnly)
                .unwrap()
                .is_empty()
        );
        // Store A still keeps the promoted LocalOnly entry
        let local_items = store_a.list(None, None, Sensitivity::LocalOnly).unwrap();
        assert_eq!(local_items.len(), 1);
        assert_eq!(local_items[0].id, promoted.id);
        assert_eq!(local_items[0].text, "Now strictly local note.");
    }

    #[test]
    fn lifecycle_actions_reverify_update_keep_and_forget_manage_stale_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.json"));

        let created = store
            .upsert_with_provenance(
                new_mem(
                    "Build container images with docker compose.",
                    Scope::Project("github.com/oxstack/ox".into()),
                    Kind::Fact,
                    Sensitivity::Private,
                    true,
                ),
                MemoryProvenance {
                    source_run: Some("turn-42".into()),
                    verified_at: Some(1_700_000_000),
                    verified_host: Some("host-a".into()),
                    applies_to_capability: Some("Docker".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();
        assert_eq!(created.applies_to_capability.as_deref(), Some("docker"));
        assert_eq!(created.source_run.as_deref(), Some("turn-42"));

        // Mark stale when command fails
        let stale = store
            .mark_stale(
                &created.id,
                "Command `docker compose build` failed (daemon unavailable).",
                1_700_000_500,
                "host-a",
            )
            .unwrap();
        assert!(stale.stale_reason.is_some());
        assert_eq!(stale.stale_since, Some(1_700_000_500));

        // Reverify when capability is still missing keeps it stale
        let missing_caps = BTreeSet::from(["linux".to_string(), "git".to_string()]);
        let outcome = store
            .reverify(&created.id, "host-a", Some(&missing_caps), 1_700_000_600)
            .unwrap();
        assert!(matches!(outcome, ReverifyOutcome::StillStale { .. }));

        // Reverify when capability returns clears stale and updates verified_at
        let with_docker = BTreeSet::from(["linux".to_string(), "docker".to_string()]);
        let ReverifyOutcome::Verified(verified) = store
            .reverify(&created.id, "host-b", Some(&with_docker), 1_700_001_000)
            .unwrap()
        else {
            panic!("expected reverify to succeed");
        };
        assert_eq!(verified.stale_reason, None);
        assert_eq!(verified.stale_since, None);
        assert_eq!(verified.verified_at, Some(1_700_001_000));
        assert_eq!(verified.verified_host.as_deref(), Some("host-b"));

        // Mark stale again, then Keep clears stale state
        store
            .mark_stale(&created.id, "Age check", 1_700_002_000, "host-b")
            .unwrap();
        let kept = store.keep_fresh(&created.id, "host-b").unwrap();
        assert_eq!(kept.stale_reason, None);
        assert_eq!(kept.stale_since, None);

        // Mark stale again, then Update (edit_entry) updates text and clears stale
        let stale2 = store
            .mark_stale(&created.id, "Outdated flags", 1_700_003_000, "host-b")
            .unwrap();
        let EditOutcome::Saved(edited) = store
            .edit_entry(
                &created.id,
                stale2.seq,
                "Build container images with docker buildx.",
                "host-b",
            )
            .unwrap()
        else {
            panic!("expected edit to save");
        };
        assert_eq!(edited.stale_reason, None);
        assert_eq!(edited.text, "Build container images with docker buildx.");

        // Forget scrubs provenance from tombstone
        let forgotten = store.forget(&created.id, "host-b").unwrap();
        assert!(forgotten.deleted);
        assert_eq!(forgotten.source_run, None);
        assert_eq!(forgotten.applies_to_capability, None);
        assert_eq!(forgotten.verified_at, None);
    }

    #[test]
    fn equal_revision_merges_propagate_cleared_provenance_and_converge_across_three_peers() {
        // Scenario:
        // - Base entry `m-eq` starts with `source_run`, `verified_at`/`verified_host`,
        //   `applies_to_capability`, and `stale_reason`/`stale_since`.
        // - Peer A holds that pre-clear revision (`R0`).
        // - Peer B holds a later modern clear (`R1`) that explicitly cleared `verified` and
        //   `applies_to_capability` (recording `"verified"` and `"applies_to_capability"` in
        //   `cleared_provenance`), while keeping `source_run = Some("turn-1")`.
        // - Legacy peer L (which omits provenance fields and `cleared_provenance`) edits text
        //   at newer revision `R2 = (2000, "legacy-host")`.
        // - Peer A merges `R2` (preserving `verified` + `applies_to_capability` + `source_run` + `stale`),
        //   Peer B merges `R2` (preserving `cleared_provenance = {"verified", "applies_to_capability"}` + `source_run`),
        //   and Peer C receives `R2` directly from Legacy peer L (no provenance or clear markers yet).
        let setup_three_peers = |dir: &Path| {
            let store_a = MemoryStore::open(dir.join("peer-a.json"));
            let store_b = MemoryStore::open(dir.join("peer-b.json"));
            let store_c = MemoryStore::open(dir.join("peer-c.json"));

            let mut r0 = MemoryEntry {
                id: "m-eq".into(),
                scope: Scope::Project("github.com/oxstack/ox".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::Private,
                text: "Initial note".into(),
                tags: vec!["ci".into()],
                pin: true,
                created_at_ms: 1000,
                updated_at_ms: 1000,
                source_host: "host-a".into(),
                seq: 1,
                deleted: false,
                source_run: Some("turn-1".into()),
                verified_at: Some(1_700_000_000),
                verified_host: Some("mac-a".into()),
                applies_to_capability: Some("ios-simulator".into()),
                stale_reason: Some("Simulator check pending".into()),
                stale_since: Some(1_700_000_100),
                cleared_provenance: BTreeSet::new(),
                extra: BTreeMap::from([("extra_a".into(), serde_json::json!("from-a"))]),
            };
            store_a.merge_remote(std::slice::from_ref(&r0)).unwrap();

            r0.updated_at_ms = 1500;
            r0.source_host = "host-b".into();
            r0.stale_reason = None;
            r0.stale_since = None;
            r0.clear_provenance_fields(&["verified", "applies_to_capability"]);
            r0.extra = BTreeMap::from([("extra_b".into(), serde_json::json!("from-b"))]);
            store_b.merge_remote(&[r0]).unwrap();

            let legacy_r2 = MemoryEntry {
                id: "m-eq".into(),
                scope: Scope::Project("github.com/oxstack/ox".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::Private,
                text: "Edited by legacy release".into(),
                tags: vec!["ci".into()],
                pin: true,
                created_at_ms: 1000,
                updated_at_ms: 2000,
                source_host: "legacy-host".into(),
                seq: 1,
                deleted: false,
                ..Default::default()
            };
            store_a
                .merge_remote(std::slice::from_ref(&legacy_r2))
                .unwrap();
            store_b
                .merge_remote(std::slice::from_ref(&legacy_r2))
                .unwrap();
            store_c.merge_remote(&[legacy_r2]).unwrap();

            (store_a, store_b, store_c)
        };

        let read_entry = |path: PathBuf| -> MemoryEntry {
            // Re-open from disk to prove serialization and reload preserve exact state!
            let reopened = MemoryStore::open(path);
            let (mut entries, _) = reopened.export_peer_since(0).unwrap();
            assert_eq!(entries.len(), 1);
            let mut e = entries.pop().unwrap();
            e.seq = 0;
            e
        };

        let tmp = tempfile::tempdir().unwrap();

        // Order 1: A -> B -> C, then C -> A (and A -> B again to verify cleared values cannot resurrect!)
        let dir_abc = tmp.path().join("abc");
        fs::create_dir_all(&dir_abc).unwrap();
        let (a1, b1, c1) = setup_three_peers(&dir_abc);
        let (from_a, _) = a1.export_peer_since(0).unwrap();
        assert_eq!(
            from_a[0].applies_to_capability.as_deref(),
            Some("ios-simulator")
        );
        assert_eq!(from_a[0].verified_at, Some(1_700_000_000));

        // A -> B: B already holds clear markers for `verified` and `applies_to_capability`,
        // so B must keep them cleared while enriching un-cleared `stale` and `extra_a`.
        b1.merge_remote(&from_a).unwrap();
        let (from_b, _) = b1.export_peer_since(0).unwrap();
        c1.merge_remote(&from_b).unwrap();
        let (from_c, _) = c1.export_peer_since(0).unwrap();
        a1.merge_remote(&from_c).unwrap();
        // Re-merging A's old pre-sync snapshot into C or B must NEVER resurrect cleared provenance!
        c1.merge_remote(&from_a).unwrap();
        b1.merge_remote(&from_a).unwrap();

        let final_a1 = read_entry(dir_abc.join("peer-a.json"));
        let final_b1 = read_entry(dir_abc.join("peer-b.json"));
        let final_c1 = read_entry(dir_abc.join("peer-c.json"));
        assert_eq!(final_a1, final_b1);
        assert_eq!(final_b1, final_c1);
        assert_eq!(final_a1.verified_at, None);
        assert_eq!(final_a1.verified_host, None);
        assert_eq!(final_a1.applies_to_capability, None);
        assert!(final_a1.cleared_provenance.contains("verified"));
        assert!(
            final_a1
                .cleared_provenance
                .contains("applies_to_capability")
        );
        assert_eq!(final_a1.source_run.as_deref(), Some("turn-1"));
        assert_eq!(
            final_a1.stale_reason.as_deref(),
            Some("Simulator check pending")
        );
        assert_eq!(
            final_a1.extra.get("extra_a"),
            Some(&serde_json::json!("from-a"))
        );
        assert_eq!(
            final_a1.extra.get("extra_b"),
            Some(&serde_json::json!("from-b"))
        );

        // Order 2: Reverse order C -> B -> A, and A -> C before B -> C (proving C clears
        // values previously enriched from A when B's equal-revision clear marker arrives!).
        let dir_cba = tmp.path().join("cba");
        fs::create_dir_all(&dir_cba).unwrap();
        let (a2, b2, c2) = setup_three_peers(&dir_cba);
        let (init_c, _) = c2.export_peer_since(0).unwrap();
        b2.merge_remote(&init_c).unwrap();
        // First A -> C (C temporarily acquires A's un-cleared `verified` and `applies_to_capability`)
        let (init_a, _) = a2.export_peer_since(0).unwrap();
        c2.merge_remote(&init_a).unwrap();
        assert_eq!(
            read_entry(dir_cba.join("peer-c.json"))
                .applies_to_capability
                .as_deref(),
            Some("ios-simulator")
        );
        // Now B -> A and C -> B -> C: B's clear markers wipe A's and C's stale preserved fields!
        let (mid_b, _) = b2.export_peer_since(0).unwrap();
        a2.merge_remote(&mid_b).unwrap();
        let (after_a, _) = a2.export_peer_since(0).unwrap();
        b2.merge_remote(&after_a).unwrap();
        c2.merge_remote(&after_a).unwrap();

        let final_a2 = read_entry(dir_cba.join("peer-a.json"));
        let final_b2 = read_entry(dir_cba.join("peer-b.json"));
        let final_c2 = read_entry(dir_cba.join("peer-c.json"));
        assert_eq!(final_a2, final_b2);
        assert_eq!(final_b2, final_c2);
        assert_eq!(final_a2, final_a1);

        // Same-host rolling generation absorption (`absorb_generation_store`) must converge
        // identically in both directions (`A.absorb(&B)` and `B.absorb(&A)`).
        let dir_gen1 = tmp.path().join("gen1");
        let dir_gen2 = tmp.path().join("gen2");
        fs::create_dir_all(&dir_gen1).unwrap();
        fs::create_dir_all(&dir_gen2).unwrap();
        let (ga1, gb1, _) = setup_three_peers(&dir_gen1);
        let (ga2, gb2, _) = setup_three_peers(&dir_gen2);
        ga1.absorb_generation_store(&gb1).unwrap();
        gb2.absorb_generation_store(&ga2).unwrap();
        let absorbed_ab = read_entry(dir_gen1.join("peer-a.json"));
        let absorbed_ba = read_entry(dir_gen2.join("peer-b.json"));
        assert_eq!(absorbed_ab, absorbed_ba);
        assert_eq!(absorbed_ab, final_a1);
    }

    #[test]
    fn deduplication_refresh_records_stale_tombstone_and_keeps_stale_cleared_across_peer_merges() {
        let tmp = tempfile::tempdir().unwrap();
        let store_a = MemoryStore::open(tmp.path().join("peer-a.json"));
        let store_b = MemoryStore::open(tmp.path().join("peer-b.json"));

        // 1. Peer A creates a verified fact and marks it stale, then syncs to Peer B so
        //    BOTH peers hold the stale fact.
        let initial = store_a
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: Scope::Project("github.com/oxstack/ox".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Run ./scripts/verify-db.sh before migrations.".into(),
                    tags: vec!["db".into()],
                    pin: true,
                    source_host: "host-a".into(),
                },
                MemoryProvenance {
                    source_run: Some("turn-1".into()),
                    verified_at: Some(1_700_000_000),
                    verified_host: Some("host-a".into()),
                    applies_to_capability: None,
                },
            )
            .unwrap()
            .entry()
            .clone();
        let stale_on_a = store_a
            .mark_stale(
                &initial.id,
                "Script exited 1 while Postgres container was stopped.",
                1_700_000_500,
                "host-a",
            )
            .unwrap();
        assert!(stale_on_a.stale_reason.is_some());

        let (initial_export, _) = store_a.export_peer_since(0).unwrap();
        store_b.merge_remote(&initial_export).unwrap();
        let b_before = store_b
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(b_before.id, initial.id);
        assert_eq!(
            b_before.stale_reason.as_deref(),
            Some("Script exited 1 while Postgres container was stopped.")
        );

        // 2. Agent on Peer A saves the SAME text (`id: None`) with a newer `verified_at`,
        //    exercising the deduplication refresh branch.
        let refreshed = match store_a
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: Scope::Project("github.com/oxstack/ox".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Run ./scripts/verify-db.sh before migrations.".into(),
                    tags: vec!["db".into()],
                    pin: true,
                    source_host: "host-a".into(),
                },
                MemoryProvenance {
                    source_run: Some("turn-2".into()),
                    verified_at: Some(1_700_001_000),
                    verified_host: Some("host-a".into()),
                    applies_to_capability: None,
                },
            )
            .unwrap()
        {
            UpsertOutcome::Updated(entry) => entry,
            other => panic!("expected deduplication refresh Updated, got {other:?}"),
        };
        assert_eq!(refreshed.id, initial.id);
        assert_eq!(refreshed.stale_reason, None);
        assert_eq!(refreshed.stale_since, None);
        assert!(
            refreshed.cleared_provenance.contains("stale"),
            "deduplication refresh must record 'stale' in cleared_provenance"
        );

        // 3. Merge A -> B, then B -> A (and A -> B again at equal revision):
        //    stale metadata must stay cleared on BOTH peers without resurrection!
        let (a_to_b, _) = store_a.export_peer_since(0).unwrap();
        store_b.merge_remote(&a_to_b).unwrap();
        let (b_to_a, _) = store_b.export_peer_since(0).unwrap();
        store_a.merge_remote(&b_to_a).unwrap();
        let (a_again, _) = store_a.export_peer_since(0).unwrap();
        store_b.merge_remote(&a_again).unwrap();

        for (label, store) in [("peer-a", &store_a), ("peer-b", &store_b)] {
            let items = store.list(None, None, Sensitivity::LocalOnly).unwrap();
            assert_eq!(items.len(), 1);
            let item = &items[0];
            assert_eq!(item.id, initial.id);
            assert_eq!(
                item.stale_reason, None,
                "{label} resurrected stale_reason after peer sync: {item:?}"
            );
            assert_eq!(
                item.stale_since, None,
                "{label} resurrected stale_since after peer sync: {item:?}"
            );
            assert!(
                item.cleared_provenance.contains("stale"),
                "{label} lost 'stale' cleared_provenance marker"
            );
            assert_eq!(item.verified_at, Some(1_700_001_000));
            assert!(!item.is_stale(None));
        }
    }
}
