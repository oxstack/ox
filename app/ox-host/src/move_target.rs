//! Destination-owned checkout and transcript, verified before fencing the source.
use crate::{
    move_archive::Archive,
    move_bundle::{BundlePlan, Presentation, plan_digest, read_portable_sidecar, verified_file},
    move_ledger::{Ledger, Plan, Prepared, Proposal, Stage},
};
use ox_desk_core::{
    codex::history::ThreadRow,
    handoff::{self, HandoffSource, SelectionRefs, SourceHost, SourceItem},
    host_protocol::{Scope, SessionView},
    modes::Decision,
    portable_task::{PORTABLE_TASK_SCHEMA_VERSION, PortableTaskBundle},
    runtime::Runtime,
};
use ox_host_service::checkout::receive_move;
use ox_host_web::move_manifest::{CHECKOUT, FileSpec, Manifest, PLAN, PORTABLE_TASK, TRANSCRIPT};
use ox_memory::Sensitivity;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

/// Received from the authenticated upload adapter. A receipt for these bytes
/// allows verification here, but confers no native write authority.
pub(crate) struct Files<'a> {
    pub(crate) directory: &'a Path,
    pub(crate) manifest: &'a Manifest,
    pub(crate) manifest_sha256: [u8; 32],
    pub(crate) expected_plan: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    bundle: BundlePlan,
    manifest_sha256: [u8; 32],
    transcript_sha256: [u8; 32],
    checkout_sha256: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    portable_task: Option<FileSpec>,
}

pub(crate) struct VerifiedTarget {
    directory: PathBuf,
    saved: Saved,
}

impl VerifiedTarget {
    pub(crate) fn reserve_plan(
        workspace: &Path,
        ledger: &Ledger,
        source: Uuid,
        target: Uuid,
        transfer: Uuid,
        proposal: Proposal,
    ) -> io::Result<Plan> {
        let relative = Path::new(OsStr::from_bytes(&proposal.project_in_checkout));
        if proposal.project_in_checkout.contains(&0)
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(invalid(
                "The project must be inside its transferred checkout.",
            ));
        }
        let checkout_name = proposal
            .source
            .scope
            .project
            .ancestors()
            .nth(relative.components().count())
            .and_then(Path::file_name)
            .unwrap_or_else(|| OsStr::new("project"));
        let mut project = workspace
            .canonicalize()?
            .join(transfer.to_string())
            .join("checkout")
            .join(checkout_name);
        // The web projection keys scopes by their serialized path. Keep a
        // checkout-root move identical to the path the actor can canonicalize.
        project.extend(relative.components());
        let route = proposal.source.scope.route.clone();
        let plan = Plan {
            id: transfer,
            session: proposal.session,
            source: proposal.source,
            target_host: target,
            target_scope: Scope { project, route },
        };
        ledger.prepared_receiver(source, &plan)?;
        Ok(plan)
    }

    pub(crate) fn plan(&self) -> &Plan {
        &self.saved.bundle.plan
    }

    pub(crate) fn matches_prepared(&self, prepared: &Prepared) -> bool {
        prepared.plan == self.saved.bundle.plan
            && prepared.stage.digest == self.saved.manifest_sha256
    }

    pub(crate) fn check_activation(&self, prepared: &Prepared) -> io::Result<()> {
        if !self.matches_prepared(prepared) {
            return Err(invalid("The destination files belong to another move."));
        }
        self.check_project()?;
        self.history()?;
        let _ = self.portable_task()?;
        Ok(())
    }

    /// Return the checksum-verified and validated [`PortableTaskBundle`] sidecar if the move
    /// negotiated `portable_task_v1`, or `Ok(None)` for a legacy 3-file peer move.
    pub(crate) fn portable_task(&self) -> io::Result<Option<PortableTaskBundle>> {
        let Some(spec) = &self.saved.portable_task else {
            return Ok(None);
        };
        ox_host_web::move_manifest::check_portable_task_sidecar_size(spec.bytes)?;
        verified_file(&self.directory.join(PORTABLE_TASK), spec)?;
        let Some(parsed) = read_portable_sidecar(&self.directory)? else {
            return Err(invalid("The staged portable task sidecar is missing."));
        };
        validate_ingested_portable_sidecar(
            &parsed,
            &self.saved.bundle.plan,
            self.saved.bundle.plan.source.host,
        )?;
        Ok(Some(parsed))
    }

    /// Each move receives a fresh checkout in the destination state directory.
    /// The host actor serializes this step and reserves the scope in preflight.
    pub(crate) fn install(
        workspace: &Path,
        ledger: &Ledger,
        authenticated_source: Uuid,
        files: Files<'_>,
    ) -> io::Result<Self> {
        if files.manifest.sha256()? != files.manifest_sha256 {
            return Err(invalid("The files do not match the staged manifest."));
        }
        let bundle: BundlePlan = serde_json::from_reader(verified_file(
            &files.directory.join(PLAN),
            &files.manifest.plan,
        )?)?;
        let plan = &bundle.plan;
        if let Some(expected) = files.expected_plan
            && plan_digest(plan)? != expected
        {
            return Err(invalid("The source changed the approved session move."));
        }
        let prepared = ledger.prepared_receiver(authenticated_source, plan)?;
        if prepared
            .as_ref()
            .is_some_and(|receipt| receipt.stage.digest != files.manifest_sha256)
        {
            return Err(invalid(
                "The destination is already prepared for other files.",
            ));
        }
        let workspace = workspace.canonicalize()?;
        let directory = workspace.join(plan.id.to_string());
        let project = plan
            .target_scope
            .project
            .strip_prefix(directory.join("checkout"))
            .map_err(|_| invalid("The checkout is outside the reserved move directory."))?;
        if !project
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(invalid("The destination checkout path is invalid."));
        }
        let checkout_name = project
            .components()
            .next()
            .ok_or_else(|| invalid("The destination checkout needs a folder name."))?
            .as_os_str()
            .to_owned();
        let saved = Saved {
            bundle,
            manifest_sha256: files.manifest_sha256,
            transcript_sha256: files.manifest.transcript.sha256,
            checkout_sha256: files.manifest.checkout.sha256,
            portable_task: files.manifest.portable_task.clone(),
        };
        let target = Self { directory, saved };
        match target.directory.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {
                let file = File::open(target.directory.join("receipt.json"))?;
                if serde_json::from_reader::<_, Saved>(file)? != target.saved {
                    return Err(invalid("This directory belongs to another move."));
                }
                target.history()?;
                let _ = target.portable_task()?;
                target.check_project()?;
                File::open(workspace)?.sync_all()?;
                return Ok(target);
            }
            Ok(_) => return Err(invalid("The reserved move directory is already in use.")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if prepared.is_some() {
            return Err(invalid("The prepared destination files are missing."));
        }
        let stage = tempfile::Builder::new()
            .prefix(".receiving-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&workspace)?;
        let transcript = stage.path().join(TRANSCRIPT);
        let mut source = verified_file(
            &files.directory.join(TRANSCRIPT),
            &files.manifest.transcript,
        )?;
        let mut retained = File::create_new(&transcript)?;
        io::copy(&mut source, &mut retained)?;
        retained.sync_all()?;
        Archive::open(
            File::open(transcript)?,
            &target.saved.bundle.plan,
            target.saved.transcript_sha256,
        )?;

        if let Some(portable_spec) = &files.manifest.portable_task {
            ox_host_web::move_manifest::check_portable_task_sidecar_size(portable_spec.bytes)?;
            let _ = verified_file(&files.directory.join(PORTABLE_TASK), portable_spec)?;
            let Some(parsed) = read_portable_sidecar(files.directory)? else {
                return Err(invalid("Portable task sidecar is missing from move stage."));
            };
            validate_ingested_portable_sidecar(
                &parsed,
                &target.saved.bundle.plan,
                authenticated_source,
            )?;
            if !parsed.memories.is_empty() {
                if !files.manifest.portable_task_has_memories {
                    return Err(invalid(
                        "Session move sidecar contains memories not declared in manifest.",
                    ));
                }
                if ox_host_web::move_link_may_sync_memory(
                    &workspace,
                    &target.saved.bundle.plan.id.to_string(),
                    &authenticated_source.to_string(),
                )? == Some(false)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        ox_host_web::move_manifest::MEMORY_SHARING_DISABLED_ERROR,
                    ));
                }
            }
            let mut portable_src =
                verified_file(&files.directory.join(PORTABLE_TASK), portable_spec)?;
            let retained_portable_path = stage.path().join(PORTABLE_TASK);
            let mut retained_portable = File::create_new(&retained_portable_path)?;
            io::copy(&mut portable_src, &mut retained_portable)?;
            retained_portable.sync_all()?;
        }

        let checkout = verified_file(&files.directory.join(CHECKOUT), &files.manifest.checkout)?;
        let staged_checkouts = stage.path().join("checkout");
        fs::create_dir(&staged_checkouts)?;
        let installed = receive_move(
            &staged_checkouts,
            1,
            checkout,
            &target.saved.bundle.checkout_commit,
        )?;
        let transient_checkout = staged_checkouts.join("1");
        let relative = installed
            .strip_prefix(&transient_checkout)
            .map_err(|_| invalid("The checkout is outside the move directory."))?;
        let fixed_checkout = staged_checkouts.join(&checkout_name);
        let destination_checkout = target.directory.join("checkout").join(checkout_name);
        if destination_checkout.join(relative) != target.saved.bundle.plan.target_scope.project {
            return Err(invalid(
                "The checkout project differs from the reserved destination.",
            ));
        }
        if transient_checkout != fixed_checkout {
            fs::rename(transient_checkout, &fixed_checkout)?;
        }
        sync_checkout(&fixed_checkout)?;
        File::open(staged_checkouts)?.sync_all()?;
        let receipt = File::create_new(stage.path().join("receipt.json"))?;
        serde_json::to_writer(&receipt, &target.saved)?;
        receipt.sync_all()?;
        File::open(stage.path())?.sync_all()?;
        fs::rename(stage.path(), &target.directory)?;
        File::open(workspace)?.sync_all()?;
        Ok(target)
    }

    pub(crate) fn load(workspace: &Path, plan: &Plan) -> io::Result<Self> {
        let directory = workspace.canonicalize()?.join(plan.id.to_string());
        let saved =
            serde_json::from_reader::<_, Saved>(File::open(directory.join("receipt.json"))?)?;
        if saved.bundle.plan != *plan {
            return Err(invalid("The archive belongs to another session move."));
        }
        Ok(Self { directory, saved })
    }

    fn history(&self) -> io::Result<Archive> {
        Archive::open(
            File::open(self.directory.join(TRANSCRIPT))?,
            &self.saved.bundle.plan,
            self.saved.transcript_sha256,
        )
    }

    /// Build the checkpoint input for a fresh Codex writer in the verified checkout.
    /// The bounded items are injected before the operator submits the next turn.
    pub(crate) fn codex_checkpoint(
        &self,
        window: Option<u64>,
    ) -> io::Result<Vec<serde_json::Value>> {
        let plan = &self.saved.bundle.plan;
        if plan.target_scope.route.runtime != Runtime::Codex {
            return Err(invalid("Codex context requires the verified Codex route."));
        }
        let recent = self.history()?.continuation_items()?;
        let selection =
            handoff::select_for_continuation(&recent, window).map_err(io::Error::other)?;
        let source = self.history_source(selection.refs.clone());
        Ok(handoff::codex_items(&source, &selection))
    }

    pub(crate) fn claude_request(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
        request: &str,
    ) -> io::Result<String> {
        if scope.route.runtime != Runtime::Claude {
            return Err(invalid(
                "Claude context requires the verified Claude route.",
            ));
        }
        self.context_request(ledger, scope, native, request)
    }

    /// The first turn of a moved OpenCode session: the conversation it
    /// continues, then the request.
    pub(crate) fn opencode_request(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
        request: &str,
    ) -> io::Result<String> {
        if scope.route.runtime != Runtime::OpenCode {
            return Err(invalid(
                "OpenCode context requires the verified OpenCode route.",
            ));
        }
        self.context_request(ledger, scope, native, request)
    }

    fn context_request(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
        request: &str,
    ) -> io::Result<String> {
        let items = self
            .history_for(ledger, scope, native)?
            .continuation_items()?;
        let selection = handoff::select(&items, request, None).map_err(io::Error::other)?;
        let source = self.history_source(selection.refs.clone());
        Ok(handoff::claude_turn(&source, &selection, request))
    }

    /// The moved session's title, shown before its destination writer has one.
    pub(crate) fn title(&self) -> &str {
        &self.saved.bundle.presentation.title
    }

    fn history_source(&self, selection: SelectionRefs) -> HandoffSource {
        let plan = self.plan();
        HandoffSource {
            history_broker: None,
            host: Some(SourceHost {
                id: plan.source.host.to_string(),
                name: plan.source.host.to_string(),
            }),
            scope: plan.source.scope.clone(),
            session: plan.session.to_string(),
            native: Some(plan.source.native.clone()),
            title: self.saved.bundle.presentation.title.clone(),
            runtime: plan.source.scope.route.runtime,
            route: plan.source.scope.route.clone(),
            source_access: None,
            source_level: None,
            decision: Decision::Inherited,
            selection,
        }
    }

    pub(crate) fn moved_history_for(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
    ) -> io::Result<(HandoffSource, Vec<SourceItem>)> {
        let items = self
            .history_for(ledger, scope, native)?
            .continuation_items()?;
        let selection = handoff::select_for_continuation(&items, None).map_err(io::Error::other)?;
        Ok((self.history_source(selection.refs), items))
    }

    /// The session resolved by the destination actor must be the one that
    /// owns this exact continuation. A verified upload alone cannot read it.
    pub(crate) fn history_for(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
    ) -> io::Result<Archive> {
        self.verify_owner(ledger, scope, native)?;
        self.history()
    }

    pub(crate) fn presentation_for(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
    ) -> io::Result<&Presentation> {
        self.verify_owner(ledger, scope, native)?;
        Ok(&self.saved.bundle.presentation)
    }

    pub(crate) fn catalog_row_for(
        &self,
        ledger: &Ledger,
        scope: &Scope,
        native: &str,
    ) -> io::Result<SessionView> {
        let presentation = self.presentation_for(ledger, scope, native)?;
        let row = ThreadRow {
            worker: false,
            parent_thread_id: None,
            agent_nickname: None,
            id: native.into(),
            cwd: scope.project.clone(),
            model_provider: presentation.model_provider.clone(),
            model: None,
            name: Some(presentation.title.clone()),
            preview: String::new(),
            generated_title: None,
            updated_at: presentation.updated_at,
            status: None,
            unread: false,
            activity_order: 0,
        };
        let mut detail = serde_json::json!({
            "row": row,
            "owned": true,
            "logical_session_id": self.plan().session,
            "last_result": presentation.last_result,
        });
        match self.portable_task()? {
            Some(portable) => {
                let ingestion = ledger.sidecar_ingestion(self.plan().id);
                let memory_omitted = portable.memory_transfer_disabled
                    || ingestion.is_some_and(|s| s.memories_omitted_reason.is_some());
                let omitted_unshared = if !portable.memories.is_empty() && memory_omitted {
                    portable.memories.len()
                } else {
                    portable.withheld_unshared_memories
                };
                let included_memories = if memory_omitted {
                    0
                } else {
                    portable.memories.len()
                };
                let queued_count = if !portable.queued_prompt_items.is_empty() {
                    portable.queued_prompt_items.len()
                } else {
                    portable.queued_prompts.len()
                };
                detail["portable_task_status"] = serde_json::json!("ingested");
                detail["portable_task"] = serde_json::json!({
                    "schema_version": portable.schema_version,
                    "source_host_id": portable.source_host_id,
                    "source_session": portable.source_session,
                    "objective": portable.objective,
                    "context_chips": portable.context_chips,
                    "queued_prompt_count": queued_count,
                    "workers": portable.workers,
                    "verification_summary": portable.verification_summary,
                    "included_memories": included_memories,
                    "withheld_sensitive_memories": portable.withheld_sensitive_memories,
                    "withheld_unshared_memories": omitted_unshared,
                    "memory_transfer_omitted": memory_omitted,
                    "memory_omission_reason": memory_omitted.then_some(
                        "Memory sharing (may_sync_memory) is disabled for this host link."
                    ),
                    "head_commit": portable.workspace.head_commit,
                    "branch": portable.workspace.branch,
                    "dirty_files": portable.workspace.dirty_files,
                });
            }
            None => {
                detail["portable_task_status"] = serde_json::json!("legacy_move");
            }
        }
        Ok(SessionView {
            id: native.into(),
            title: presentation.title.clone(),
            parent: None,
            status: "idle".into(),
            updated_at: presentation.updated_at,
            capabilities: vec!["open".into()],
            detail,
        })
    }

    fn verify_owner(&self, ledger: &Ledger, scope: &Scope, native: &str) -> io::Result<()> {
        let plan = &self.saved.bundle.plan;
        let allowed = ledger.owner(plan.session)?.is_some_and(|owner| {
            owner.host == plan.target_host
                && owner.generation == plan.source.generation + 1
                && owner.scope == *scope
                && owner.native == native
        });
        let verified = ledger
            .prepared_receiver(plan.source.host, plan)?
            .is_some_and(|receipt| receipt.stage.digest == self.saved.manifest_sha256);
        if !allowed || !verified {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The move history belongs to another session or has not arrived.",
            ));
        }
        Ok(())
    }

    /// Call after reserving an idle native session in the verified checkout.
    /// Recording Prepared still keeps that native session fenced until activation.
    pub(crate) fn prepare(
        &self,
        ledger: &mut Ledger,
        authenticated_source: Uuid,
        native: String,
    ) -> io::Result<Prepared> {
        self.check_project()?;
        ledger.prepare_receiver(
            authenticated_source,
            &Prepared {
                plan: self.saved.bundle.plan.clone(),
                stage: Stage {
                    native,
                    digest: self.saved.manifest_sha256,
                },
            },
        )
    }

    fn check_project(&self) -> io::Result<()> {
        let project = &self.saved.bundle.plan.target_scope.project;
        if project.canonicalize()? == *project && project.is_dir() {
            return Ok(());
        }
        Err(invalid("The reserved destination checkout has moved."))
    }
}

// Keep directory entries as well as file contents durable before replying.
// The checkout may contain symlinks, which belong to the directory entry.
fn sync_checkout(path: &Path) -> io::Result<()> {
    let mut directories = vec![path.to_path_buf()];
    let mut seen = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() {
                File::open(entry.path())?.sync_all()?;
            }
        }
        seen.push(directory);
    }
    for directory in seen.into_iter().rev() {
        File::open(directory)?.sync_all()?;
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn validate_ingested_portable_sidecar(
    portable: &PortableTaskBundle,
    plan: &Plan,
    authenticated_source: Uuid,
) -> io::Result<()> {
    if portable.schema_version != PORTABLE_TASK_SCHEMA_VERSION {
        return Err(invalid("Unsupported portable task sidecar schema version."));
    }
    if portable.source_host_id != authenticated_source.to_string() {
        return Err(invalid(
            "Portable task sidecar belongs to another source host.",
        ));
    }
    if portable.source_session != plan.source.native
        && portable.source_session != plan.session.to_string()
    {
        return Err(invalid(
            "Portable task sidecar belongs to another source session.",
        ));
    }
    if portable.context_chips.len() > 64
        || portable.queued_prompts.len() > 64
        || portable.queued_prompt_items.len() > 64
    {
        return Err(invalid(
            "Portable task sidecar exceeds composer or queue bounds.",
        ));
    }
    for prompt in &portable.queued_prompt_items {
        if !prompt.attachments.is_empty() || !prompt.valid() {
            return Err(invalid(
                "Portable task sidecar contains an invalid or non-transferable queued prompt.",
            ));
        }
    }
    for mem in &portable.memories {
        match Sensitivity::parse(&mem.sensitivity) {
            Ok(Sensitivity::LocalOnly) => {
                return Err(invalid(
                    "Refusing portable task sidecar containing LocalOnly memory.",
                ));
            }
            Ok(Sensitivity::Public | Sensitivity::Private) => {}
            Err(_) => {
                return Err(invalid(
                    "Portable task sidecar contains an invalid memory sensitivity.",
                ));
            }
        }
    }
    Ok(())
}
