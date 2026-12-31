//! Freeze a linked worker's result and import its exact commit into the parent.
//! Git objects and working files live in an isolated checkout until the operator merges.
use super::*;
use serde::{Deserialize, Serialize};

/// Captured by the receiving host after installation and before native code runs.
/// Paths use Unix bytes so a non-UTF-8 private input retains its identity.
#[derive(Serialize, Deserialize)]
pub struct Baseline {
    snapshot: String,
    repositories: Vec<PrivatePaths>,
}
#[derive(Serialize, Deserialize)]
struct PrivatePaths {
    directory: Vec<u8>,
    names: Vec<Vec<u8>>,
}

impl Baseline {
    pub fn read_checkout(root: &Path, snapshot: &str) -> io::Result<Self> {
        if object(root, "HEAD")? != oid(snapshot.as_bytes())? {
            return Err(io::Error::other(
                "Installed result base differs from its checkout receipt.",
            ));
        }
        let mut base = Self {
            snapshot: snapshot.to_owned(),
            repositories: Vec::new(),
        };
        base.record(root, Path::new(""), 0)?;
        Ok(base)
    }
    fn record(&mut self, root: &Path, relative: &Path, depth: usize) -> io::Result<()> {
        submodules::check_depth(depth)?;
        let dir = root.join(relative);
        let mut reader = io::BufReader::new(File::open(dir.join(files::BASELINE))?);
        let mut names = Vec::new();
        loop {
            let name = files::read_field(&mut reader)?;
            if name.is_empty() {
                break;
            }
            files::validate(Path::new(OsStr::from_bytes(&name)))?;
            let mut details = [0; 35];
            reader.read_exact(&mut details)?;
            names.push(name);
        }
        self.repositories.push(PrivatePaths {
            directory: relative.as_os_str().as_bytes().to_vec(),
            names,
        });
        for path in submodules::gitlinks(&mut git(&dir))?.into_keys() {
            if dir.join(&path).join(".git").is_dir() {
                self.record(root, &relative.join(path), depth + 1)?;
            }
        }
        Ok(())
    }
}
pub(super) struct Inputs<'a> {
    base: &'a Baseline,
    relative: PathBuf,
}
impl<'a> Inputs<'a> {
    pub(super) fn child(&self, path: &Path) -> Self {
        Self {
            base: self.base,
            relative: self.relative.join(path),
        }
    }
    pub(super) fn paths(&self) -> Vec<&'a Path> {
        self.base
            .repositories
            .iter()
            .find(|r| r.directory == self.relative.as_os_str().as_bytes())
            .into_iter()
            .flat_map(|r| r.names.iter().map(|v| Path::new(OsStr::from_bytes(v))))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    #[default]
    Branch,
    Ref,
    /// Sent directly between the hosts. Stored jobs may still say `tailnet`.
    // Sent as "tailnet" so a worker host of the previous release accepts it.
    #[serde(rename = "tailnet", alias = "direct")]
    Direct,
}
impl Destination {
    pub fn reference(self, job: u64) -> Option<String> {
        match self {
            Self::Branch => Some(format!("refs/heads/ox/{job}")),
            Self::Ref => Some(format!("refs/ox/jobs/{job}/result")),
            Self::Direct => None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSummary {
    pub snapshot: String,
    pub commit: String,
    pub diffstat: String,
    pub private_files: u64,
}

pub struct Frozen {
    pub packet: Snapshot,
    pub summary: ChangeSummary,
}
impl Frozen {
    pub fn capture(
        staging: &Path,
        checkout: &Path,
        base: &Baseline,
        known: &[String],
    ) -> io::Result<Self> {
        let packet = Snapshot::capture_inner(
            staging,
            checkout,
            known,
            0,
            Some(Inputs {
                base,
                relative: PathBuf::new(),
            }),
        )?;
        let repo = packet.result_objects.as_ref().unwrap().path().join("repo");
        ancestry(&repo, &base.snapshot, &packet.commit)?;
        let diff = run(git(&repo).env("LC_ALL", "C").args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--shortstat",
            &base.snapshot,
            &packet.commit,
            "--",
        ]))?;
        let summary = ChangeSummary {
            snapshot: base.snapshot.clone(),
            commit: packet.commit.clone(),
            diffstat: String::from_utf8_lossy(&diff).trim().to_owned(),
            private_files: packet.untracked.files,
        };
        Ok(Self { packet, summary })
    }
    /// Reuse the frozen private-file stream byte for byte. The parent's HEAD at
    /// launch is normally either the snapshot or its first parent when dirty.
    pub fn incremental_archive(&self, destination: &Path) -> io::Result<Option<String>> {
        use io::{Seek, SeekFrom};
        let repo = self
            .packet
            .result_objects
            .as_ref()
            .unwrap()
            .path()
            .join("repo");
        let base = object(&repo, &format!("{}^1", self.summary.snapshot))
            .unwrap_or_else(|_| self.summary.snapshot.clone());
        if base == self.summary.commit || self.packet.bundle_bytes < 128 * 1024 {
            return Ok(None);
        }
        let tmp = tempfile::tempdir_in(destination.parent().unwrap())?;
        let bundle = tmp.path().join("increment.bundle");
        run(git(&repo)
            .args(["bundle", "create"])
            .arg(&bundle)
            .arg(SNAPSHOT_REF)
            .arg(format!("^{base}")))?;
        let mut bundle = File::open(bundle)?;
        let size = bundle.metadata()?.len();
        if size >= self.packet.bundle_bytes {
            return Ok(None);
        }
        let mut frozen = self.packet.open()?;
        let mut output = io::BufWriter::new(File::create(destination)?);
        frozen.seek(SeekFrom::Start(MAGIC.len() as u64))?;
        output.write_all(MAGIC)?;
        for _ in 0..2 {
            files::write_field(&mut output, &files::read_field(&mut frozen)?)?;
        }
        frozen.seek(SeekFrom::Current(8))?;
        output.write_all(&size.to_be_bytes())?;
        loop {
            let boundary = files::read_field(&mut frozen)?;
            files::write_field(&mut output, &boundary)?;
            if boundary.is_empty() {
                break;
            }
        }
        frozen.seek(SeekFrom::Current(
            i64::try_from(self.packet.bundle_bytes).map_err(io::Error::other)?,
        ))?;
        io::copy(&mut bundle, &mut output)?;
        io::copy(&mut frozen, &mut output)?;
        output.flush()?;
        output.get_ref().sync_all()?;
        Ok(Some(base))
    }

    /// The private archive also carries submodule and LFS worktrees and remaining untracked inputs.
    pub fn archive(&self, destination: &Path) -> io::Result<()> {
        self.packet.retain_archive(destination)
    }
}

/// Use only the target's registered upstream and credentials. The result
/// checkout is unpacked from frozen bytes with host-generated Git metadata.
pub fn publish_checkout(
    repo: &Path,
    registered: &Path,
    base: &Baseline,
    job: u64,
    dest: Destination,
    summary: &ChangeSummary,
) -> io::Result<String> {
    ancestry(repo, &base.snapshot, &summary.commit)?;
    let reference = dest
        .reference(job)
        .ok_or_else(|| io::Error::other("Direct delivery was selected."))?;
    check_public_history(repo, base, &summary.commit)?;
    let remote = push_destination(registered)?;
    let fingerprint = destination_digest(&remote);
    let spec = format!("{}:{reference}", summary.commit);
    // A job owns a new remote ref. A retry may find the same commit there.
    let current = run(git(repo).args(["ls-remote", "--refs", "--"]).arg(&remote))?;
    let mut tips = std::collections::BTreeSet::new();
    for line in current.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
        let tab = line
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| io::Error::other("Invalid origin ref listing."))?;
        let id = oid(&line[..tab])?;
        if line[tab + 1..] == *reference.as_bytes() {
            if id == summary.commit {
                return Ok(fingerprint);
            }
            return Err(io::Error::other(
                "A different commit already owns the result ref.",
            ));
        }
        tips.insert(id.to_owned());
    }
    check_dependencies(
        repo,
        registered,
        &summary.commit,
        &tips.into_iter().collect::<Vec<_>>(),
    )?;
    run(git(repo)
        .args(["push", "--no-follow-tags", "--recurse-submodules=no"])
        .arg(format!("--force-with-lease={reference}:"))
        .arg("--")
        .arg(remote)
        .arg(spec))
    .map_err(|e| io::Error::other(format!("Origin refused the result push: {e}")))?;
    Ok(fingerprint)
}

fn push_destination(registered: &Path) -> io::Result<OsString> {
    let remote = line(run(
        git(registered).args(["remote", "get-url", "--push", "--all", "origin"])
    )?)?;
    if remote.as_bytes().contains(&b'\n') {
        return Err(io::Error::other(
            "The origin has several push destinations.",
        ));
    }
    Ok(mirror::local_origin(&remote, registered))
}

fn destination_digest(remote: &OsStr) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(remote.as_bytes()))
}

/// A changed URL or moved ref stays under its new owner's control. The private
/// result archive survives cleanup of its public Git ref.
pub fn retire(
    registered: &Path,
    repo: &Path,
    job: u64,
    dest: Destination,
    tip: &str,
    fingerprint: &str,
) -> io::Result<()> {
    oid(tip.as_bytes())?;
    let Some(reference) = dest.reference(job) else {
        return Ok(());
    };
    let remote = push_destination(registered)?;
    if destination_digest(&remote) != fingerprint {
        return Err(io::Error::other(
            "The result's original push destination is no longer configured.",
        ));
    }
    let current = run(git(repo)
        .args(["ls-remote", "--refs", "--"])
        .arg(&remote)
        .arg(&reference))?;
    let expected = format!("{tip}\t{reference}");
    if !current
        .split(|b| *b == b'\n')
        .any(|line| line == expected.as_bytes())
    {
        return Ok(());
    }
    run(git(repo)
        .args(["push", "--no-follow-tags", "--recurse-submodules=no"])
        .arg(format!("--force-with-lease={reference}:{tip}"))
        .arg("--")
        .arg(&remote)
        .arg(format!(":{reference}")))?;
    Ok(())
}

pub fn source_with_base(project: &Path, commit: &str) -> Option<PathBuf> {
    oid(commit.as_bytes()).ok()?;
    let root = git_path(project, &["rev-parse", "--show-toplevel"]).ok()?;
    run(git(&root).args(["cat-file", "-e", &format!("{commit}^{{commit}}")])).ok()?;
    Some(root)
}

pub fn source_branch(project: &Path) -> Option<String> {
    let branch = run(git(project).args(["symbolic-ref", "--quiet", "HEAD"])).ok()?;
    let branch = std::str::from_utf8(&branch).ok()?.trim_end();
    branch.starts_with("refs/heads/").then(|| branch.to_owned())
}

pub fn merged(project: &Path, branch: &str, commit: &str) -> io::Result<bool> {
    if !branch.starts_with("refs/heads/") {
        return Ok(false);
    }
    oid(commit.as_bytes())?;
    let output = git(project)
        .args(["merge-base", "--is-ancestor", commit, branch])
        .output()?;
    Ok(output.status.success())
}

// A normal Git push transfers neither nested repositories nor LFS objects.
fn check_dependencies(
    repo: &Path,
    registered: &Path,
    tip: &str,
    advertised: &[String],
) -> io::Result<()> {
    use std::io::Seek;
    let mut revs = tempfile::tempfile()?;
    writeln!(revs, "{tip}")?;
    for id in mirror::known_commits(repo, advertised)? {
        writeln!(revs, "^{id}")?;
    }
    revs.rewind()?;
    let changes = run(git(repo)
        .args([
            "log",
            "--stdin",
            "--format=",
            "--no-abbrev",
            "--raw",
            "--no-renames",
            "--root",
            "-m",
            "-r",
            "-z",
        ])
        .stdin(revs.try_clone()?))?;
    let mut records = changes.split(|b| *b == 0).filter(|s| !s.is_empty());
    while let Some(header) = records.next() {
        let name = records
            .next()
            .ok_or_else(|| io::Error::other("Missing Git change path."))?;
        let mut fields = header.trim_ascii().split(|b| *b == b' ');
        if fields.nth(1) == Some(&b"160000"[..]) {
            let path = Path::new(OsStr::from_bytes(name));
            files::validate(path)?;
            let commit = oid(fields.nth(1).unwrap_or_default())?;
            let module = registered.join(path);
            if !module.join(".git").exists()
                || run(git(&module).args([
                    "for-each-ref",
                    "--count=1",
                    "--format=%(refname)",
                    "--contains",
                    commit,
                    "refs/remotes/origin/",
                ]))
                .unwrap_or_default()
                .is_empty()
            {
                return Err(io::Error::other(
                    "The result references a submodule commit that the target cannot verify on its origin.",
                ));
            }
        }
    }
    revs.rewind()?;
    let new = run(git(repo)
        .args([
            "rev-list",
            "--objects",
            "--no-object-names",
            "--filter=object:type=blob",
            "--filter=blob:limit=1025",
            "--stdin",
        ])
        .stdin(revs))?;
    let mut ids = tempfile::tempfile()?;
    ids.write_all(&new)?;
    ids.rewind()?;
    let types = run(git(repo)
        .args([
            "cat-file",
            "--batch-check=%(objecttype) %(objectname) %(objectsize)",
        ])
        .stdin(ids))?;
    let mut blobs = Vec::new();
    for line in types.split(|b| *b == b'\n') {
        if let Some(fields) = line.strip_prefix(b"blob ") {
            let mut parts = fields.split(|b| *b == b' ');
            let id = oid(parts.next().unwrap_or_default())?;
            if parts
                .next()
                .and_then(|n| std::str::from_utf8(n).ok()?.parse::<u64>().ok())
                .is_some_and(|n| n <= 1024)
            {
                blobs.push(id);
            }
        }
    }
    for group in blobs.chunks(256) {
        let mut ids = tempfile::tempfile()?;
        for id in group {
            writeln!(ids, "{id}")?;
        }
        ids.rewind()?;
        let contents = run(git(repo).args(["cat-file", "--batch"]).stdin(ids))?;
        let mut bytes = &contents[..];
        while !bytes.is_empty() {
            let end = bytes
                .iter()
                .position(|b| *b == b'\n')
                .ok_or_else(|| io::Error::other("Incomplete Git blob header."))?;
            let size = std::str::from_utf8(&bytes[..end])
                .ok()
                .and_then(|s| s.split_whitespace().last()?.parse::<usize>().ok())
                .ok_or_else(|| io::Error::other("Invalid Git blob size."))?;
            bytes = &bytes[end + 1..];
            let (blob, rest) = bytes
                .split_at_checked(size)
                .ok_or_else(|| io::Error::other("Incomplete Git blob."))?;
            if super::lfs::is_pointer(blob) {
                return Err(io::Error::other(
                    "The result adds an LFS pointer whose content is not verified on the origin.",
                ));
            }
            bytes = rest
                .strip_prefix(b"\n")
                .ok_or_else(|| io::Error::other("Incomplete Git blob response."))?;
        }
    }
    Ok(())
}

fn ancestry(repo: &Path, snapshot: &str, tip: &str) -> io::Result<()> {
    oid(snapshot.as_bytes())?;
    oid(tip.as_bytes())?;
    if !git(repo)
        .args(["merge-base", "--is-ancestor", snapshot, tip])
        .output()?
        .status
        .success()
    {
        return Err(io::Error::other(
            "The result no longer descends from the installed snapshot. The worker checkout is retained for recovery.",
        ));
    }
    Ok(())
}
fn check_public_history(repo: &Path, base: &Baseline, tip: &str) -> io::Result<()> {
    // Check all new history, including changes later reverted or merged. Paths
    // transferred privately may only be returned over the host link.
    let inputs = Inputs {
        base,
        relative: PathBuf::new(),
    };
    for paths in inputs.paths().chunks(64) {
        let changes = run(git(repo)
            .args([
                "--literal-pathspecs",
                "rev-list",
                "--full-history",
                "-1",
                tip,
            ])
            .arg(format!("^{}", base.snapshot))
            .arg("--")
            .args(paths))?;
        if !changes.is_empty() {
            return Err(io::Error::other(
                "Worker history includes a transferred private input. Returning it over the link.",
            ));
        }
    }
    Ok(())
}

/// Only installs the named result ref. Receiving objects never writes FETCH_HEAD,
/// checks out a branch, stages a change, or replaces an existing different result.
pub fn import(
    parent: &Path,
    received: &Path,
    job: u64,
    summary: &ChangeSummary,
) -> io::Result<String> {
    let tip = object(received, "HEAD^{commit}")?;
    if tip != summary.commit {
        return Err(io::Error::other(
            "Received worker checkout does not match the result commit.",
        ));
    }
    ancestry(received, &summary.snapshot, &tip)?;
    let reference = format!("refs/ox/jobs/{job}/result");
    run(git(parent)
        .args([
            "-c",
            "fetch.writeCommitGraph=false",
            "fetch",
            "--no-auto-maintenance",
            "--no-write-fetch-head",
            "--no-tags",
            "--no-recurse-submodules",
            "--refmap=",
            "--",
        ])
        .arg(received)
        .arg(&tip))?;
    let existing = git(parent)
        .args(["rev-parse", "--verify", "--quiet", &reference])
        .output()?;
    if existing.status.success() && existing.stdout.trim_ascii_end() == tip.as_bytes() {
        return Ok(reference);
    }
    let zeros = "0".repeat(tip.len());
    run(git(parent).args(["update-ref", &reference, &tip, &zeros])).or_else(|e| {
        if object(parent, &reference).ok().as_ref() == Some(&tip) {
            Ok(Vec::new())
        } else {
            if object(parent, &reference).is_ok() {
                Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("The parent already has a different {reference}. The worker commit is {tip} and its checkout is at {}.", received.display())))
            } else { Err(e) }
        }
    })?;
    Ok(reference)
}

/// Bounded UTF-8 output captured from a sanitized `git diff` command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoundedPatch {
    pub patch: String,
    pub truncated: bool,
}

/// Resolved three-dot merge-base target (`base...HEAD`) and available candidate bases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedBranchBase {
    pub base_label: String,
    pub base_commit: String,
    pub merge_base: String,
    pub head_label: String,
    pub head_commit: String,
    pub candidates: Vec<String>,
}

/// Reject revision names that could be interpreted as Git flags, ranges, or control sequences.
pub fn valid_rev_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && !trimmed.starts_with('-')
        && !trimmed.contains("..")
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Resolve a revision name (branch, remote-tracking ref, tag, or commit) to its verified commit OID.
pub fn resolve_commit(repo: &Path, rev: &str) -> io::Result<String> {
    let trimmed = rev.trim();
    if !valid_rev_name(trimmed) {
        return Err(io::Error::other(
            "Enter a valid Git branch or commit name without leading dashes or '..'.",
        ));
    }
    let spec = format!("{trimmed}^{{commit}}");
    let out = git(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Git revision '{trimmed}' was not found in this repository."),
        ));
    }
    Ok(oid(line(out.stdout)?.as_bytes())?.to_owned())
}

/// Short branch name of `HEAD`, or `None` when detached or unborn.
pub fn head_short_branch(repo: &Path) -> Option<String> {
    let out = git(repo)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = std::str::from_utf8(&out.stdout).ok()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Verified `HEAD` commit OID, or `Ok(None)` in an unborn repository with no commits yet.
pub fn head_commit(repo: &Path) -> io::Result<Option<String>> {
    super::head(repo)
}

/// Compute `git merge-base` between two verified commit OIDs.
pub fn merge_base(repo: &Path, first: &str, second: &str) -> io::Result<String> {
    oid(first.as_bytes())?;
    oid(second.as_bytes())?;
    let out = git(repo).args(["merge-base", first, second]).output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            "The selected base branch shares no common commit history with HEAD.",
        ));
    }
    Ok(oid(line(out.stdout)?.as_bytes())?.to_owned())
}

/// Auto-detect or resolve `base` for a three-dot `base...HEAD` branch diff.
pub fn resolve_branch_base(repo: &Path, requested: Option<&str>) -> io::Result<ResolvedBranchBase> {
    let Some(head_commit) = super::head(repo)? else {
        return Err(io::Error::other(
            "This repository has no commits yet — use Uncommitted to inspect working tree files.",
        ));
    };
    let branch = head_short_branch(repo);
    let head_label = branch
        .clone()
        .unwrap_or_else(|| head_commit[..7.min(head_commit.len())].to_owned());

    let mut raw_candidates: Vec<String> = Vec::new();
    if let Ok(out) = git(repo)
        .args([
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])
        .output()
        && out.status.success()
        && let Ok(text) = std::str::from_utf8(&out.stdout)
    {
        let target = text.trim();
        if !target.is_empty() && target != "origin" {
            raw_candidates.push(target.to_owned());
        }
    }
    for standard in [
        "origin/main",
        "origin/master",
        "origin/trunk",
        "origin/develop",
        "main",
        "master",
        "trunk",
        "develop",
    ] {
        raw_candidates.push(standard.to_owned());
    }
    let mut upstream_candidate: Option<String> = None;
    if let Ok(out) = git(repo)
        .args([
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ])
        .output()
        && out.status.success()
        && let Ok(text) = std::str::from_utf8(&out.stdout)
    {
        let upstream = text.trim();
        if !upstream.is_empty() && valid_rev_name(upstream) {
            upstream_candidate = Some(upstream.to_owned());
            raw_candidates.push(upstream.to_owned());
        }
    }
    raw_candidates.push("HEAD~1".to_owned());

    let mut candidates: Vec<(String, String)> = Vec::new();
    for candidate in raw_candidates {
        if candidates.iter().any(|(name, _)| name == &candidate) {
            continue;
        }
        if let Ok(commit) = resolve_commit(repo, &candidate) {
            candidates.push((candidate, commit));
        }
    }

    let (base_label, base_commit) =
        if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            match resolve_commit(repo, req) {
                Ok(commit) => (req.to_owned(), commit),
                Err(primary_err) => {
                    let remote_try = format!("origin/{req}");
                    if !req.starts_with("origin/")
                        && let Ok(commit) = resolve_commit(repo, &remote_try)
                    {
                        (remote_try, commit)
                    } else {
                        return Err(primary_err);
                    }
                }
            }
        } else {
            let non_parent = candidates.iter().find(|(name, _)| name != "HEAD~1");
            let selected = match non_parent {
                Some((name, _)) if branch.as_deref() == Some(name.as_str()) => upstream_candidate
                    .as_deref()
                    .filter(|u| branch.as_deref() != Some(*u))
                    .and_then(|u| candidates.iter().find(|(cname, _)| cname == u))
                    .or(non_parent),
                Some(_) => non_parent,
                None => candidates.first(),
            };
            selected
                .cloned()
                .unwrap_or_else(|| (head_label.clone(), head_commit.clone()))
        };

    let candidate_names: Vec<String> = candidates.into_iter().map(|(name, _)| name).collect();
    let merge_base = merge_base(repo, &base_commit, &head_commit)?;
    Ok(ResolvedBranchBase {
        base_label,
        base_commit,
        merge_base,
        head_label,
        head_commit,
        candidates: candidate_names,
    })
}

const GIT_SUBPROCESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

struct ChildReaper {
    child: std::process::Child,
    reaped: bool,
}

impl ChildReaper {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn kill_group_and_wait(&mut self) -> io::Result<std::process::ExitStatus> {
        if !self.reaped {
            let pid = self.child.id() as libc::pid_t;
            if pid > 0 {
                unsafe {
                    let _ = libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
        }
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }

    fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }
}

impl Drop for ChildReaper {
    fn drop(&mut self) {
        if !self.reaped {
            let pid = self.child.id() as libc::pid_t;
            if pid > 0 {
                unsafe {
                    let _ = libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

fn child_exited_unreaped(pid: u32) -> bool {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    if rc != 0 {
        return false;
    }
    #[cfg(target_vendor = "apple")]
    let exited_pid = info.si_pid;
    #[cfg(not(target_vendor = "apple"))]
    let exited_pid = unsafe { info.si_pid() };
    exited_pid == pid as libc::pid_t
}

fn set_pipe_nonblocking(fd: std::os::fd::RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct BoundedGitOutput {
    stdout: Vec<u8>,
    truncated: bool,
}

/// Run Git with the same isolated environment and process group as review reads.
pub fn checkpoint_git(
    repo: &Path,
    index: &Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> io::Result<Vec<u8>> {
    let mut cmd = super::git(repo);
    // Status compares with the snapshot index, and restore uses it to
    // remove captured additions. A fork must initialize its own index.
    if matches!(
        args.first(),
        Some(&("read-tree" | "status" | "add" | "write-tree" | "restore"))
    ) {
        cmd.env("GIT_INDEX_FILE", index);
    } else {
        cmd.env_remove("GIT_INDEX_FILE");
    }
    cmd.args(["-c", "commit.gpgsign=false"])
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_AUTHOR_NAME", "OX")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@localhost")
        .env("GIT_COMMITTER_NAME", "OX")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@localhost")
        .args(args);
    let out = read_bounded_git_bytes(&mut cmd, 1024 * 1024, timeout)?;
    if out.truncated {
        return Err(io::Error::other("Checkpoint listing too large"));
    }
    Ok(out.stdout)
}

fn read_bounded_git_bytes(
    cmd: &mut Command,
    max_bytes: usize,
    timeout: std::time::Duration,
) -> io::Result<BoundedGitOutput> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;
    use std::time::Instant;

    let mut reaper = ChildReaper::new(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?,
    );
    let raw_pid = reaper.child.id();
    let stdout = reaper
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing Git stdout pipe"))?;
    let stderr = reaper
        .child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Missing Git stderr pipe"))?;
    set_pipe_nonblocking(stdout.as_raw_fd())?;
    set_pipe_nonblocking(stderr.as_raw_fd())?;

    let mut stdout_opt = Some(stdout);
    let mut stderr_opt = Some(stderr);
    let mut buf = Vec::new();
    let mut err_bytes = Vec::new();
    let mut scratch = [0u8; 8192];
    let deadline = Instant::now() + timeout;
    const DRAIN_TICK_BUDGET: usize = 64 * 1024;

    let drain_stdout = |pipe: &mut Option<std::process::ChildStdout>,
                        dest: &mut Vec<u8>,
                        chunk: &mut [u8; 8192]|
     -> io::Result<bool> {
        let Some(reader) = pipe.as_mut() else {
            return Ok(false);
        };
        let mut drained = 0usize;
        while drained < DRAIN_TICK_BUDGET {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            let to_read = chunk.len().min(DRAIN_TICK_BUDGET - drained);
            match reader.read(&mut chunk[..to_read]) {
                Ok(0) => {
                    *pipe = None;
                    return Ok(false);
                }
                Ok(n) => {
                    drained += n;
                    let remaining = (max_bytes + 1).saturating_sub(dest.len());
                    let take = n.min(remaining);
                    dest.extend_from_slice(&chunk[..take]);
                    if dest.len() > max_bytes {
                        *pipe = None;
                        return Ok(true);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => {
                    *pipe = None;
                    return Err(e);
                }
            }
        }
        Ok(false)
    };

    let drain_stderr = |pipe: &mut Option<std::process::ChildStderr>,
                        kept: &mut Vec<u8>,
                        chunk: &mut [u8; 8192]| {
        let Some(reader) = pipe.as_mut() else {
            return;
        };
        let mut drained = 0usize;
        while drained < DRAIN_TICK_BUDGET {
            if Instant::now() >= deadline {
                break;
            }
            let to_read = chunk.len().min(DRAIN_TICK_BUDGET - drained);
            match reader.read(&mut chunk[..to_read]) {
                Ok(0) => {
                    *pipe = None;
                    break;
                }
                Ok(n) => {
                    drained += n;
                    if kept.len() < 4096 {
                        let take = n.min(4096 - kept.len());
                        kept.extend_from_slice(&chunk[..take]);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    *pipe = None;
                    break;
                }
            }
        }
    };

    let mut leader_exited = false;
    let mut hit_cap = false;
    let mut timed_out = false;

    loop {
        if drain_stdout(&mut stdout_opt, &mut buf, &mut scratch)? {
            hit_cap = true;
            let _ = reaper.kill_group_and_wait();
            break;
        }
        drain_stderr(&mut stderr_opt, &mut err_bytes, &mut scratch);

        if Instant::now() >= deadline {
            timed_out = true;
            let _ = reaper.kill_group_and_wait();
            break;
        }

        if !leader_exited && child_exited_unreaped(raw_pid) {
            leader_exited = true;
            if drain_stdout(&mut stdout_opt, &mut buf, &mut scratch)? {
                hit_cap = true;
                let _ = reaper.kill_group_and_wait();
                break;
            }
            drain_stderr(&mut stderr_opt, &mut err_bytes, &mut scratch);
        }

        if leader_exited && stdout_opt.is_none() && stderr_opt.is_none() {
            break;
        }

        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            let _ = reaper.kill_group_and_wait();
            break;
        }

        let wait_for = deadline - now;
        let timeout_ms = (wait_for.as_millis() as libc::c_int).clamp(1, 10);
        let mut fds = [
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: -1,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut nfds = 0usize;
        if let Some(out) = stdout_opt.as_ref() {
            fds[nfds].fd = out.as_raw_fd();
            nfds += 1;
        }
        if let Some(err) = stderr_opt.as_ref() {
            fds[nfds].fd = err.as_raw_fd();
            nfds += 1;
        }
        if nfds > 0 {
            let _ = unsafe { libc::poll(fds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
        } else {
            std::thread::sleep(wait_for.min(std::time::Duration::from_millis(5)));
        }
    }

    // Close read ends immediately so no detached descendant holding pipes open can delay return.
    drop(stdout_opt);
    drop(stderr_opt);

    if timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Git diff subprocess timed out.",
        ));
    }

    let truncated = hit_cap || buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
        if !reaper.reaped {
            let _ = reaper.kill_group_and_wait();
        }
    } else {
        let status = reaper.wait()?;
        if !status.success() {
            let err_line = String::from_utf8_lossy(&err_bytes)
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_owned();
            let detail = if err_line.is_empty() {
                format!("Git diff failed ({status})")
            } else {
                format!("Git diff failed ({status}): {err_line}")
            };
            return Err(io::Error::other(detail));
        }
    }

    Ok(BoundedGitOutput {
        stdout: buf,
        truncated,
    })
}

fn read_bounded_git_stdout(cmd: &mut Command, max_bytes: usize) -> io::Result<BoundedPatch> {
    let raw = read_bounded_git_bytes(cmd, max_bytes, GIT_SUBPROCESS_TIMEOUT)?;
    let mut patch = String::from_utf8_lossy(&raw.stdout).into_owned();
    if raw.truncated
        && let Some(nl) = patch.rfind('\n')
    {
        patch.truncate(nl + 1);
    }
    Ok(BoundedPatch {
        patch,
        truncated: raw.truncated,
    })
}

const DIFF_FLAGS: &[&str] = &[
    "-c",
    "core.quotePath=false",
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

fn append_diff_scope_flags(cmd: &mut Command, subpath: Option<&Path>) {
    if let Some(sub) = subpath.filter(|p| !p.as_os_str().is_empty()) {
        // Disable cross-directory rename detection when scoped to a subfolder so
        // renaming a file from outside `sub/` never reads or diffs sibling content.
        cmd.arg("--no-renames").arg("--").arg(sub);
    } else {
        cmd.arg("--find-renames").arg("--");
    }
}

/// Bounded unified diff between two verified commit OIDs (`from_commit..to_commit`).
pub fn bounded_commit_diff(
    repo: &Path,
    from_commit: &str,
    to_commit: &str,
    max_bytes: usize,
) -> io::Result<BoundedPatch> {
    bounded_commit_diff_in(repo, from_commit, to_commit, None, max_bytes)
}

/// Bounded unified diff between two verified commit OIDs scoped to an optional repo-relative `subpath`.
pub fn bounded_commit_diff_in(
    repo: &Path,
    from_commit: &str,
    to_commit: &str,
    subpath: Option<&Path>,
    max_bytes: usize,
) -> io::Result<BoundedPatch> {
    oid(from_commit.as_bytes())?;
    oid(to_commit.as_bytes())?;
    if from_commit == to_commit {
        return Ok(BoundedPatch::default());
    }
    let mut cmd = git(repo);
    cmd.env("LC_ALL", "C")
        .args(DIFF_FLAGS)
        .args([from_commit, to_commit]);
    append_diff_scope_flags(&mut cmd, subpath);
    read_bounded_git_stdout(&mut cmd, max_bytes)
}

/// Bounded unified diff of working tree + index against `base_commit` (or staged + unstaged when `HEAD` is unborn).
pub fn bounded_worktree_diff(
    repo: &Path,
    base_commit: Option<&str>,
    max_bytes: usize,
) -> io::Result<BoundedPatch> {
    bounded_worktree_diff_in(repo, base_commit, None, max_bytes)
}

/// Bounded unified diff of working tree + index against `base_commit`, scoped to an optional repo-relative `subpath`.
pub fn bounded_worktree_diff_in(
    repo: &Path,
    base_commit: Option<&str>,
    subpath: Option<&Path>,
    max_bytes: usize,
) -> io::Result<BoundedPatch> {
    if let Some(base) = base_commit {
        oid(base.as_bytes())?;
        let mut cmd = git(repo);
        cmd.env("LC_ALL", "C").args(DIFF_FLAGS).arg(base);
        append_diff_scope_flags(&mut cmd, subpath);
        return read_bounded_git_stdout(&mut cmd, max_bytes);
    }
    let mut staged_cmd = git(repo);
    staged_cmd
        .env("LC_ALL", "C")
        .args(DIFF_FLAGS)
        .arg("--cached");
    append_diff_scope_flags(&mut staged_cmd, subpath);
    let mut staged = read_bounded_git_stdout(&mut staged_cmd, max_bytes)?;
    if staged.truncated || staged.patch.len() >= max_bytes {
        staged.truncated = true;
        return Ok(staged);
    }
    let remaining = max_bytes - staged.patch.len();
    let mut unstaged_cmd = git(repo);
    unstaged_cmd.env("LC_ALL", "C").args(DIFF_FLAGS);
    append_diff_scope_flags(&mut unstaged_cmd, subpath);
    let unstaged = read_bounded_git_stdout(&mut unstaged_cmd, remaining)?;
    if !unstaged.patch.is_empty() {
        if !staged.patch.is_empty() && !staged.patch.ends_with('\n') {
            staged.patch.push('\n');
        }
        staged.patch.push_str(&unstaged.patch);
    }
    staged.truncated |= unstaged.truncated;
    Ok(staged)
}

/// Bounded list of untracked relative file paths (`git ls-files --others --exclude-standard -z`).
pub fn list_untracked_files(repo: &Path, max_files: usize) -> io::Result<(Vec<PathBuf>, usize)> {
    let (files, omitted, _) = list_untracked_files_in(repo, None, max_files)?;
    Ok((files, omitted))
}

/// Bounded list of untracked repo-relative file paths (`git ls-files --others --exclude-standard -z`),
/// optionally restricted to `subpath`, preserving NUL boundaries and raw-byte truncation.
pub fn list_untracked_files_in(
    repo: &Path,
    subpath: Option<&Path>,
    max_files: usize,
) -> io::Result<(Vec<PathBuf>, usize, bool)> {
    let mut cmd = git(repo);
    cmd.args(["ls-files", "--others", "--exclude-standard", "-z"]);
    if let Some(sub) = subpath.filter(|p| !p.as_os_str().is_empty()) {
        cmd.arg("--").arg(sub);
    }
    parse_nul_untracked_output(read_bounded_git_bytes(
        &mut cmd,
        256 * 1024,
        GIT_SUBPROCESS_TIMEOUT,
    )?)
    .map(|(files, omitted, truncated)| {
        if max_files >= files.len() {
            (files, omitted, truncated)
        } else {
            let extra = files.len() - max_files;
            let mut kept = files;
            kept.truncate(max_files);
            (kept, omitted + extra, true)
        }
    })
}

fn parse_nul_untracked_output(raw: BoundedGitOutput) -> io::Result<(Vec<PathBuf>, usize, bool)> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let mut bytes = raw.stdout.as_slice();
    let mut raw_truncated = raw.truncated;
    if !bytes.is_empty() {
        match bytes.iter().rposition(|&b| b == 0) {
            Some(last_nul) => {
                if last_nul + 1 < bytes.len() {
                    // Drop trailing partial entry cut off mid-filename before its NUL terminator.
                    raw_truncated = true;
                }
                bytes = &bytes[..last_nul];
            }
            None => {
                // Entire buffer is a single unterminated partial path.
                return Ok((Vec::new(), usize::from(raw_truncated), true));
            }
        }
    }

    let mut files = Vec::new();
    for entry in bytes.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        files.push(PathBuf::from(OsStr::from_bytes(entry)));
    }
    let omitted = usize::from(raw_truncated);
    Ok((files, omitted, raw_truncated))
}

#[cfg(test)]
mod git_diff_tests {
    use super::*;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(git(p).args(["init", "-b", "main"])).unwrap();
        run(git(p).args(["config", "user.email", "ox@example.com"])).unwrap();
        run(git(p).args(["config", "user.name", "OX Test"])).unwrap();
        fs::write(
            p.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        )
        .unwrap();
        run(git(p).args(["add", "lib.rs"])).unwrap();
        run(git(p).args(["commit", "-m", "initial"])).unwrap();
        dir
    }

    #[test]
    fn resolves_default_base_and_three_dot_merge_base() {
        let dir = init_repo();
        let p = dir.path();
        let base_oid = head_commit(p).unwrap().unwrap();
        run(git(p).args(["checkout", "-b", "feat/review"])).unwrap();
        fs::write(
            p.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\npub fn sub(a: i32, b: i32) -> i32 {\n    a - b\n}\n",
        )
        .unwrap();
        run(git(p).args(["commit", "-am", "add sub"])).unwrap();

        // Advance `main` separately so three-dot merge-base differs from `main` tip!
        run(git(p).args(["checkout", "main"])).unwrap();
        fs::write(p.join("README.md"), "# Main\n").unwrap();
        run(git(p).args(["add", "README.md"])).unwrap();
        run(git(p).args(["commit", "-m", "main diverges"])).unwrap();
        run(git(p).args(["checkout", "feat/review"])).unwrap();

        let resolved = resolve_branch_base(p, None).unwrap();
        assert_eq!(resolved.base_label, "main");
        assert_eq!(resolved.head_label, "feat/review");
        assert_eq!(resolved.merge_base, base_oid);

        let diff =
            bounded_commit_diff(p, &resolved.merge_base, &resolved.head_commit, 64 * 1024).unwrap();
        assert!(diff.patch.contains("+pub fn sub"));
        assert!(
            !diff.patch.contains("README.md"),
            "three-dot diff excludes commits only on main"
        );
    }

    #[test]
    fn preserves_default_base_when_feature_or_main_equals_remote_head_even_if_local_main_is_behind()
    {
        let remote_dir = tempfile::tempdir().unwrap();
        let remote_path = remote_dir.path();
        run(git(remote_path).args(["init", "--bare", "-b", "main"])).unwrap();

        let dir = init_repo();
        let p = dir.path();
        let stale_main_oid = head_commit(p).unwrap().unwrap();
        run(git(p).args(["remote", "add", "origin", remote_path.to_str().unwrap()])).unwrap();
        run(git(p).args(["push", "-u", "origin", "main"])).unwrap();

        // Create an unrelated `origin/develop` branch at the old commit so skipping the default
        // base would also risk falling through to another remote branch.
        run(git(p).args(["push", "origin", "main:refs/heads/develop"])).unwrap();

        // Advance `origin/main` in a separate pusher clone while leaving `p`'s local `main` behind!
        let pusher_dir = tempfile::tempdir().unwrap();
        let pusher = pusher_dir.path();
        run(git(pusher).args(["clone", remote_path.to_str().unwrap(), "."])).unwrap();
        run(git(pusher).args(["config", "user.email", "ox@example.com"])).unwrap();
        run(git(pusher).args(["config", "user.name", "OX Test"])).unwrap();
        fs::write(
            pusher.join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\npub fn upstream_only() -> i32 {\n    42\n}\n",
        )
        .unwrap();
        run(git(pusher).args(["commit", "-am", "upstream commit on origin/main"])).unwrap();
        run(git(pusher).args(["push", "origin", "main"])).unwrap();

        // Fetch `origin` in `p` without fast-forwarding local `main`, and set `origin/HEAD -> origin/main`.
        run(git(p).args(["fetch", "origin"])).unwrap();
        run(git(p).args(["remote", "set-head", "origin", "main"])).unwrap();
        let origin_main_oid = resolve_commit(p, "origin/main").unwrap();
        assert_ne!(origin_main_oid, stale_main_oid);
        assert_eq!(resolve_commit(p, "main").unwrap(), stale_main_oid);

        // 1. Feature branch created at `origin/main` while local `main` is stale:
        // must select `origin/main` and produce an empty Branch diff!
        run(git(p).args(["checkout", "-b", "feat/at-origin-main", "origin/main"])).unwrap();
        let resolved_feat = resolve_branch_base(p, None).unwrap();
        assert_eq!(resolved_feat.base_label, "origin/main");
        assert_eq!(resolved_feat.base_commit, origin_main_oid);
        assert_eq!(resolved_feat.merge_base, origin_main_oid);
        assert_eq!(resolved_feat.head_label, "feat/at-origin-main");
        assert_eq!(resolved_feat.head_commit, origin_main_oid);
        let feat_diff = bounded_commit_diff(
            p,
            &resolved_feat.merge_base,
            &resolved_feat.head_commit,
            64 * 1024,
        )
        .unwrap();
        assert!(
            feat_diff.patch.is_empty(),
            "feature branch at origin/main must have empty branch diff, got:\n{}",
            feat_diff.patch
        );

        // 2. Working directly on local `main` when `origin/main` exists:
        // compares against `origin/main` (both when fast-forwarded equal and when ahead),
        // never skipping to `origin/develop`.
        run(git(p).args(["checkout", "main"])).unwrap();
        run(git(p).args(["merge", "--ff-only", "origin/main"])).unwrap();
        let resolved_on_main = resolve_branch_base(p, None).unwrap();
        assert_eq!(resolved_on_main.base_label, "origin/main");
        assert_eq!(resolved_on_main.merge_base, origin_main_oid);
        let on_main_equal_diff = bounded_commit_diff(
            p,
            &resolved_on_main.merge_base,
            &resolved_on_main.head_commit,
            64 * 1024,
        )
        .unwrap();
        assert!(on_main_equal_diff.patch.is_empty());

        fs::write(p.join("unpushed.txt"), "local main ahead\n").unwrap();
        run(git(p).args(["add", "unpushed.txt"])).unwrap();
        run(git(p).args(["commit", "-m", "unpushed on main"])).unwrap();
        let resolved_main_ahead = resolve_branch_base(p, None).unwrap();
        assert_eq!(resolved_main_ahead.base_label, "origin/main");
        let main_ahead_diff = bounded_commit_diff(
            p,
            &resolved_main_ahead.merge_base,
            &resolved_main_ahead.head_commit,
            64 * 1024,
        )
        .unwrap();
        assert!(main_ahead_diff.patch.contains("unpushed.txt"));

        // 2b. Advertised `origin/HEAD` pointing to a non-standard default branch (`origin/release`)
        // at the same commit as `feat/from-release` still wins over an older `origin/main`.
        let ahead_oid = head_commit(p).unwrap().unwrap();
        run(git(p).args(["push", "origin", "HEAD:refs/heads/release"])).unwrap();
        run(git(p).args(["fetch", "origin"])).unwrap();
        run(git(p).args(["remote", "set-head", "origin", "release"])).unwrap();
        run(git(p).args(["checkout", "-b", "feat/from-release", "origin/release"])).unwrap();
        let resolved_adv = resolve_branch_base(p, None).unwrap();
        assert_eq!(resolved_adv.base_label, "origin/release");
        assert_eq!(resolved_adv.merge_base, ahead_oid);
        assert_eq!(resolved_adv.head_commit, ahead_oid);

        // 3. Working directly on local `main` with NO remote (even when an unrelated stale
        // local `develop` branch and `HEAD~1` exist): returns clean empty diff against `main`.
        let local_only_dir = init_repo();
        let lp = local_only_dir.path();
        run(git(lp).args(["branch", "develop"])).unwrap();
        fs::write(lp.join("second.txt"), "on main\n").unwrap();
        run(git(lp).args(["add", "second.txt"])).unwrap();
        run(git(lp).args(["commit", "-m", "second commit on local main"])).unwrap();
        let resolved_local_main = resolve_branch_base(lp, None).unwrap();
        assert_eq!(resolved_local_main.base_label, "main");
        assert_eq!(
            resolved_local_main.merge_base,
            resolved_local_main.head_commit
        );
        let local_main_diff = bounded_commit_diff(
            lp,
            &resolved_local_main.merge_base,
            &resolved_local_main.head_commit,
            64 * 1024,
        )
        .unwrap();
        assert!(local_main_diff.patch.is_empty());
    }

    #[test]
    fn rejects_unsafe_revision_names() {
        assert!(!valid_rev_name("--output=/tmp/pwn"));
        assert!(!valid_rev_name("-n"));
        assert!(!valid_rev_name("main..HEAD"));
        assert!(!valid_rev_name("main\nother"));
        assert!(valid_rev_name("origin/main"));
        assert!(valid_rev_name("HEAD~1"));
    }

    #[test]
    fn forces_standard_ab_prefixes_when_mnemonic_or_noprefix_is_configured() {
        let dir = init_repo();
        let p = dir.path();
        run(git(p).args(["config", "diff.mnemonicPrefix", "true"])).unwrap();
        run(git(p).args(["config", "diff.noprefix", "true"])).unwrap();
        let head = head_commit(p).unwrap();
        fs::write(p.join("lib.rs"), "pub fn changed() {}\n").unwrap();
        let diff = bounded_worktree_diff(p, head.as_deref(), 64 * 1024).unwrap();
        assert!(diff.patch.contains("--- a/lib.rs"));
        assert!(diff.patch.contains("+++ b/lib.rs"));
    }

    #[test]
    fn warning_heavy_stderr_does_not_deadlock_and_timeout_reaps_process_group_and_pipe_holders() {
        // 1. Emit >350 KiB on stderr (exceeding both 64 KiB OS pipe buffers and a 256 KiB cap)
        // interleaved with stdout diff output so sequential reading or uncapped stderr
        // buffering would deadlock or fail.
        let mut noisy = Command::new("sh");
        noisy.args([
            "-c",
            "pad='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'; \
             printf 'diff --git a/a.txt b/a.txt\\n--- a/a.txt\\n+++ b/a.txt\\n'; \
             i=0; while [ $i -lt 3200 ]; do \
                printf 'warning: synthetic git diagnostic %04d %s\\n' $i \"$pad\" >&2; \
                i=$((i + 1)); \
             done; \
             printf '@@ -1 +1 @@\\n-old\\n+new\\n'",
        ]);
        // 3200 * ~118 bytes = ~377 KiB (> 300 KiB).
        let patch = read_bounded_git_stdout(&mut noisy, 64 * 1024).unwrap();
        assert!(!patch.truncated);
        assert!(patch.patch.contains("diff --git a/a.txt b/a.txt"));
        assert!(patch.patch.contains("+new"));

        // Non-zero exit after >350 KiB stderr still surfaces the first diagnostic line cleanly.
        let mut noisy_fail = Command::new("sh");
        noisy_fail.args([
            "-c",
            "pad='0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'; \
             printf 'fatal: first diagnostic line before flood\\n' >&2; \
             i=0; while [ $i -lt 3200 ]; do \
                printf 'warning: synthetic flood %04d %s\\n' $i \"$pad\" >&2; \
                i=$((i + 1)); \
             done; \
             exit 128",
        ]);
        let fail_err = read_bounded_git_stdout(&mut noisy_fail, 64 * 1024)
            .expect_err("non-zero exit must fail");
        assert!(
            fail_err
                .to_string()
                .contains("fatal: first diagnostic line before flood"),
            "unexpected error: {fail_err}"
        );

        // 2. Subprocess that forks a background child holding stdout/stderr open for 5s
        // (defeating any shell `exec` optimization) must time out promptly and kill the group.
        let tmp = tempfile::tempdir().unwrap();
        let bg_pid_file = tmp.path().join("bg.pid");
        let mut forked = Command::new("sh");
        forked.args([
            "-c",
            &format!(
                "printf 'partial diff\\n'; (sleep 5) & bg=$!; printf '%s\\n' \"$bg\" > '{}'.tmp && mv '{}'.tmp '{}'; wait",
                bg_pid_file.display(),
                bg_pid_file.display(),
                bg_pid_file.display()
            ),
        ]);
        let started = std::time::Instant::now();
        let err = read_bounded_git_bytes(
            &mut forked,
            64 * 1024,
            std::time::Duration::from_millis(200),
        )
        .err()
        .expect("forked background pipe holder must time out");
        let elapsed = started.elapsed();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "forked child holding stdout/stderr open delayed timeout: {elapsed:?}"
        );
        let bg_pid: libc::pid_t = fs::read_to_string(&bg_pid_file)
            .expect("background child PID recorded before timeout")
            .trim()
            .parse()
            .unwrap();
        // Give the kernel a brief moment if needed for process-group SIGKILL delivery.
        let reap_wait = std::time::Instant::now();
        while unsafe { libc::kill(bg_pid, 0) } == 0
            && reap_wait.elapsed() < std::time::Duration::from_millis(200)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_ne!(
            unsafe { libc::kill(bg_pid, 0) },
            0,
            "process-group killpg must terminate forked background child {bg_pid}"
        );

        // 3. Even if a descendant detaches with `setsid()` and holds stdout/stderr open for 5s,
        // `read_bounded_git_bytes` closes its read pipes and returns TimedOut within the deadline.
        let _ = Command::new("python3")
            .args(["-c", "import os, time"])
            .status();
        let detached_pid_file = tmp.path().join("detached.pid");
        struct DetachedPidGuard(PathBuf);
        impl Drop for DetachedPidGuard {
            fn drop(&mut self) {
                if let Ok(raw) = fs::read_to_string(&self.0)
                    && let Ok(pid) = raw.trim().parse::<libc::pid_t>()
                    && pid > 0
                {
                    unsafe {
                        let _ = libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
        let _cleanup = DetachedPidGuard(detached_pid_file.clone());
        let mut detached = Command::new("python3");
        detached.args([
            "-c",
            concat!(
                "import os, sys, time\n",
                "p = sys.argv[1]\n",
                "sys.stdout.write('before setsid\\n')\n",
                "sys.stdout.flush()\n",
                "pid = os.fork()\n",
                "if pid == 0:\n",
                "    os.setsid()\n",
                "    tmp = p + '.tmp'\n",
                "    with open(tmp, 'w') as f:\n",
                "        f.write(str(os.getpid()))\n",
                "    os.replace(tmp, p)\n",
                "    time.sleep(5)\n",
                "    os._exit(0)\n",
                "while not os.path.exists(p):\n",
                "    time.sleep(0.005)\n",
                "os._exit(0)\n",
            ),
            detached_pid_file.to_str().unwrap(),
        ]);
        let started_detached = std::time::Instant::now();
        let err_detached = read_bounded_git_bytes(
            &mut detached,
            64 * 1024,
            std::time::Duration::from_millis(200),
        )
        .err()
        .expect("detached setsid pipe holder must time out");
        let detached_elapsed = started_detached.elapsed();
        assert_eq!(err_detached.kind(), io::ErrorKind::TimedOut);
        assert!(
            detached_elapsed < std::time::Duration::from_millis(1500),
            "detached setsid descendant holding pipes open blocked timeout: {detached_elapsed:?}"
        );
        assert!(
            detached_pid_file.exists(),
            "detached child must have entered setsid before deadline"
        );
    }

    #[test]
    fn nul_untracked_parser_preserves_embedded_newlines_and_flags_partial_truncation() {
        let raw = BoundedGitOutput {
            stdout: b"dir/normal.rs\0dir/line1\nline2.txt\0another.md\0".to_vec(),
            truncated: false,
        };
        let (files, omitted, truncated) = parse_nul_untracked_output(raw).unwrap();
        assert!(!truncated);
        assert_eq!(omitted, 0);
        assert_eq!(
            files,
            vec![
                PathBuf::from("dir/normal.rs"),
                PathBuf::from("dir/line1\nline2.txt"),
                PathBuf::from("another.md"),
            ]
        );

        let cut = BoundedGitOutput {
            stdout: b"kept/one.rs\0kept/two.rs\0cut/mid-entry".to_vec(),
            truncated: true,
        };
        let (files, omitted, truncated) = parse_nul_untracked_output(cut).unwrap();
        assert!(truncated);
        assert_eq!(omitted, 1);
        assert_eq!(
            files,
            vec![PathBuf::from("kept/one.rs"), PathBuf::from("kept/two.rs")]
        );
    }

    #[test]
    fn continuous_stderr_flood_times_out_promptly_and_kills_process_group() {
        let mut flood = Command::new("sh");
        flood.args([
            "-c",
            "while :; do \
                printf 'warning: continuous stderr flood xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\n' >&2; \
             done",
        ]);
        let started = std::time::Instant::now();
        let err =
            read_bounded_git_bytes(&mut flood, 64 * 1024, std::time::Duration::from_millis(200))
                .err()
                .expect("continuous stderr flood must time out");
        let elapsed = started.elapsed();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "continuous stderr flood delayed 200ms timeout: {elapsed:?}"
        );
    }
}
