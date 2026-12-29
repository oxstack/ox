# Working on OX

Read this before changing anything. It is the same for every agent and every
person. `CLAUDE.md` only points here. Use the [documentation index](docs/README.md) to find the guide, implementation and verification entry point for your change.

## What OX is, and what follows from it

OX is a power tool for developers. The model is the user's advisor and the user
decides.

- **Defaults match stock Claude Code and Codex in a terminal.** OX adds no
  prompt, confirmation or restriction of its own by default.
- **Do not design against a misbehaving model.** We do not make the product
  worse to protect the user from the tool they chose to run.
- **A guardrail is a setting.** If something like YOLO mode deserves a guard,
  it is an option in Settings that the user controls. It is not hard-coded.
- **Before adding a block, confirmation or limit**, name the irreversible harm
  it prevents. If there is none, do not add it. If there is one, add the
  override with it. Example: a signed install refuses unsigned updates, and
  `OX_ALLOW_UNSIGNED=1` turns that off.

## Supported harnesses

Keep shared workflows as close as possible across Codex, Claude Code, OpenCode
and Antigravity. Use each harness's supported interfaces and stay within its
technical limits and terms of service. Never bypass a harness restriction to
match another harness. Antigravity can impose stricter limits. When a difference
is unavoidable, document which workflows are available in each harness and
cover the supported paths with harness-specific tests.

## Mixed OX releases

Desktop windows, mobile clients, paired hosts and running agents can update at
different times. Negotiate the capability an operation needs. Exercise an old
client with the new host and a new client with an old host, including releases
skipped by the updater. Keep existing message shapes readable, and preserve
unrecognised persisted fields when older components write shared state.

An update must preserve the owner of an in-flight operation. Route steering,
approvals and worker results to that owner until a durable handoff completes.
Give retried operations stable identities. After an interrupted external action
whose outcome is unknown, surface that uncertainty before any retry. For changes
to handoff or activation, test a crash during the switch and rollback using the
actual pair of storage and protocol versions involved.

## External tool versions

- Use the executable already installed on the host when it supports the
  requested operation. Check the capability or protocol the operation needs.
  Use version strings for diagnostics and report missing capabilities clearly.
- When OX manages a dependency download, default to the newest official stable
  release whose release and matching platform artifact have been available for
  at least 24 hours. Verify the published integrity metadata before using it.
  Keep a working installation until its replacement is verified.
- Keep exact tool versions out of runtime defaults and requirements. CI may use
  a fixed compatibility reference alongside a lane that tracks the latest
  stable release. Record the actual tool version in each lane.

## How a change reaches users

1. **Documentation-only PRs and queue candidates** check local links, heading anchors and the Rust shortcut reference. A nested README qualifies. The explicit `full-ci` PR override still runs its broad matrix. Other PR pushes run the scoped fast checks, about 5
   minutes. `app/ci/pr_scope.py` picks extra lanes from the files changed;
   changes to the desktop packaging workflow or package inputs add desktop packages, which take a
   quarter of an hour or more.
2. **The `full-ci` label** runs the legs `main` builds: four release binaries,
   three native test legs, four desktop packages, and unsigned mobile checks.
3. **The merge queue** tests the full unsigned matrix for code on top of current `main`, including the release asset list, and
   merges it. A branch does not have to be current with `main`, so do not
   update one just to catch up.
4. **On main**, each channel delivers outstanding changes to its inputs.
   The dev delivery position advances after a verified public installation.
   The TestFlight delivery position advances only after App Store Connect
   reports VALID. A CLI-only change creates no TestFlight obligation. Shared
   protocol changes count toward both. The hourly workflow rechecks pending
   uploads and reports outstanding relevant merges over two hours old.
   [Checking delivery](docs/verification.md#checking-delivery)
5. **A `vMAJOR.MINOR.PATCH` tag on a commit from `main`** publishes a stable release. Only the maintainer creates tags.

## Rules for agents

- **Push per finished step, not per edit.** Each push cancels the run before
  it and starts the review over. Fix everything one review found in one push,
  and wait for the review of that push before the next.
- **Request admission for the exact PR head.** See [Merging changes from multiple agents](#merging-changes-from-multiple-agents)
  for the command, preflight checks and queue recovery.
- **Do not merge, enqueue, tag or change repository settings** unless the
  maintainer asked for that action.
- **A red check is yours until you have shown otherwise.** Read the log. If the
  failure is in code you did not touch, say so on the pull request with the
  job, the test and the evidence.
- **Before you fix a red job, look for someone already on it.** Search open
  pull requests and issues for the job or test name
  (`gh pr list --search "<test name>"`, `gh issue list --search "<test name>"`).
  If one exists, add your evidence there and do not open a second fix. If
  none does, open the issue or the pull request first, with the failed job's
  link, and then investigate, so the next agent finds it. `main` only shows
  what has landed: on 2026-12-04 two agents fixed the same Intel test failure
  37 minutes apart (#453, #455), and one fix then had to be removed.
- **One re-run per job, at most.** "Flaky" is not a cause. A test that fails
  and then passes on the same code has a bug: find it and fix the test or the
  product. Reproduce by running the test a few hundred times on the platform
  that failed: a loop on Linux says nothing about a failure on macOS Intel.
  A throwaway branch with a workflow that runs on its own push can loop a
  small reproduction on any runner in minutes; delete the branch after.
- **Never skip, ignore or quarantine a test to get green.** Every test is there
  for a reason, or it is removed with that reason written down.
- **Say what you did not verify.** A workflow change is unverified until the
  path it changes has actually run.

## Waiting for CI and reviews

Watch the run through completion. A full matrix can take over 50 minutes.

Not this, repeated:

```sh
gh pr checks 40; sleep 120 && gh pr view 40 --json state,mergeStateStatus
```

This, once, in the background, and then start the next piece of work:

```sh
gh pr checks 40 --watch --fail-fast --interval 60
```

- **Wait with one blocking command.** It returns when the run ends and fails
  if the run failed. For a single run, use
  `gh run watch <run-id> --exit-status --interval 60`. Run the watcher in
  the background if your shell session has a shorter time limit.
- **If your harness delivers pull request events, end your turn.** A failed
  check, a review or a comment wakes you. Do not also poll.
- **While you wait, do not push to that branch.** Start the next task on its
  own branch, or stop. The command or the event tells you when to come back.
- **A red `OX merge check` on a commit that is no longer the head is the run
  your push or label cancelled.** Confirm with
  `gh run view <run-id> --json conclusion` (`cancelled`) and move on. Only a
  red check on the head commit is a failure to read.
- **Read a failure once, from the log of the failed job**
  (`gh run view <run-id> --log-failed`), not from the list of checks.
- **A requested pull request says where it stands.** The merge check keeps one
  comment on it, starting "In line to merge" or "Not in line to merge", with
  the reason and what to do. Read that comment, not the workflow's log. It
  also says when GitHub removed the pull request from the merge queue; then
  read the failed job of the queue's run, fix it and push.
- **Codex's code review takes one to two minutes** and edits its summary
  comment when it starts and when it ends. Read the summary once it says the
  review of the head commit is completed.

## While `main` moves under you

Branches are not kept current, and several agents work at once. The queue
builds and tests your change on top of whatever `main` is at that moment. That
catches a broken build or a failing test. It does not catch two changes that
each work and do not belong together, because git merges them cleanly:

- the same feature built twice, in two places;
- the same setting, flag, protocol field or file format added with two
  meanings, or one side changing what the other relies on;
- two changes to the same screen or the same flow that were each designed as
  if the other did not exist;
- a rule or a doc that now contradicts one that landed meanwhile.

So, before you call work finished:

- Fetch `main` and read what landed since you branched in the areas you
  touched: `git fetch origin main && git log --oneline HEAD..origin/main -- <paths>`.
- If something there overlaps, merge `main` into your branch and reconcile it
  on purpose. That, and a branch stacked on a pull request that was then
  squash-merged, are the reasons to bring `main` in by hand. For the stacked
  branch, first check that `main` holds exactly what you built on
  (`git diff <old base tip> origin/main` is empty); then every conflict is
  resolved with your side.
- Say in the description which commit of `main` you checked against.

## Merging changes from multiple agents

Open independent PRs against `main`. Each can enter the queue as soon as
the maintainer authorizes its merge. GitHub builds each candidate on the
current base and the PRs ahead of it. With A, B and C in line, CI can test
A, A+B and A+B+C concurrently. The reviewed branches keep their original
heads. Use a [stack](#stacked-pull-requests) when B needs code from A to work.

1. Open the PR ready for review and push its final changes. Ordinary code
   uses scoped PR checks. Documentation uses the link and shortcut checks.
   For CI, packaging, toolchain or shared cross-platform changes, consider
   adding `full-ci` early and waiting for its full unsigned matrix. Adding
   or removing a label starts a replacement PR run.
2. From the checked-out PR branch, use the maintainer account to post a
   single-line command. Automatic admission handles that account's PRs from
   branches in this repository. You can request several independent PRs
   while their scoped checks run. A Claude Code cloud session's comment
   carries a signature it cannot omit; the command counts with exactly that
   signature after it, and with no other text.

   ```sh
   head_sha=$(gh pr view --json headRefOid --jq .headRefOid) &&
     gh pr comment --body "/queue $head_sha"
   ```

3. Check the admission comment on each PR. The command preserves the
   running CI job. Admission waits for the exact head's code and security
   reviews, resolved blocking findings, and a passing `OX merge check` from
   the latest PR CI run. If you remove `full-ci`, admission waits for the
   replacement scoped run. Each integrated code candidate then runs the full
   unsigned matrix in the queue.
   GitHub can land multiple passing entries together. Build concurrency and
   the maximum entries per merge are separate settings. [Effective rules for main](https://api.github.com/repos/oxstack/ox/rules/branches/main)
4. If a candidate fails, open the failed job in its merge-group run.
   Compare the failure with the PR run to see whether it came from the PR
   itself or its interaction with earlier changes. GitHub rebuilds affected
   candidates on the surviving base. A new push or an explicit queue
   removal expires the old request. The merge gate's own removal of a
   pull request it is holding does not: it returns when the hold clears. After resolving the cause, post a fresh
   command for the current head. [Queue timing and verification](docs/verification.md#how-releases-are-published)

## Stacked pull requests

Splitting a large change into pull requests that build on each other is fine,
and each one gets its own review. Only the bottom one can merge.

- **Base each pull request on the one below it**, so its diff shows only its
  own change. Say in the description what it is stacked on.
- **Request admission only for the one targeting `main`.** A queue request based
  on another branch does nothing: automatic merging holds it, because that
  branch has no required checks.
- **When the one below has merged**, bring the next one down to `main`:
  1. Check that its base is now `main`. Head branches are deleted on merge,
     and GitHub then moves the pull requests that were based on one to
     `main`. If it did not, change it: `gh pr edit <number> --base main`.
  2. Merge `main` into its branch. The squash rewrote the commits it was
     built on, so git reports conflicts; check that `main` holds what you
     built on (`git diff <old base tip> origin/main -- <paths>`) and resolve
     with your side.
  3. Push, wait for the review of that commit, then comment `/queue <full-head-sha>`.
- **Before deleting a branch by hand**, check that no open pull request is
  based on it: `gh pr list --base <branch>`. If one is, change that pull
  request's base to `main` first.
- **One at a time.** Do not retarget the whole stack at once: every pull
  request above the bottom would show the changes below it as its own.

## What a pull request cannot test

These run for the first time on `main` or a tag. A green pull request says
nothing about them, so a change to any of them needs a run of that path before
you call it done.

| Path | Where it lives | How to exercise it before merge |
| --- | --- | --- |
| Developer ID signing and notarization | `sign-cli` in `ci.yml`, `sign-macos` in `desktop.yml`, `app/ci/macos-*.sh` | Manual OX Desktop run with `sign` on a ref the `apple-release` environment admits. Ask the maintainer to admit the branch for that run. |
| TestFlight | `upload` in `mobile.yml` | Pull requests build the unsigned app and run the simulator. Verify signing and upload in the first run on `main`. |
| The release asset list | `app/ci/release-assets.sh`, used by both publish jobs | `full-ci` runs it on the pull request's unsigned artifacts (job `release-assets`). Release signing runs on `main` and stable tags. |
| Publishing | `publish-dev` and `publish` in `ci.yml` | The upload and the swap cannot be rehearsed. Keep changes small and watch the first `main` run. The "is a newer commit already released" test is one API call you can run by hand: `gh api repos/oxstack/ox/compare/<this commit>...<dev tag commit> --jq .status`. |
| Tagged release | `publish` in `ci.yml` | Has never run. Rehearse before the first `v*` tag. |
| Intel desktop package | `intel-build` and `package (macos-26-intel)` in `desktop.yml`, `app/ci/built-tests.py`, `app/ci/await-artifact.sh` | `full-ci`, or a manual OX Desktop run with `intel`. Both jobs must run: the second only tests what the first built. |
| Google Play internal-track upload and nightly tester promotion | `app/ox-mobile/play_bundle.py`, `publish-android` in `mobile.yml`, the Play recheck in `delivery-watch.yml`, `android-testers.yml` | The unit tests and `check-android-play.sh` use fakes and need no credential. A real upload needs the `android-release` service account: watch the first `main` run, then `play_bundle.py verify` with that version code confirms the exact build without uploading it again. |
| Push worker deployment | `deploy` in `mobile-push-worker.yml`, `mobile-push-worker/deploy.sh` | Pull requests run the unit tests only. Ask the maintainer to admit the branch to the `push-relay` environment and add it to the workflow's push trigger for that run; the script ends by requiring Apple's `BadDeviceToken` from the deployed worker. |
| Automatic merging | `auto-queue.yml`, `app/ci/auto-queue.sh` | The triggers run `main`'s copy, never the pull request's. Before merge: `app/ci/test_auto_queue.py`, and the script against a real pull request with `AUTO_QUEUE_DRY_RUN=1`, which reads GitHub and changes nothing. After merge: watch the first requested pull request. |

## Traps we have already paid for

- **A called workflow gets no secrets by default.** `ci.yml` calls
  `desktop.yml`; without `secrets: inherit` the signing job received an empty
  certificate and failed after 36 minutes of green builds.
- **Starting a workflow directly is not the same as having it called.** A
  manual run of `desktop.yml` resolved the secrets that the called run did not.
  Test the path that production uses.
- **`actions/download-artifact` with a pattern** unpacks one match straight
  into the path and several matches into a directory each. Find files, do not
  assume the layout.
- **Linux runners deny unprivileged user namespaces.** Stock Codex needs them
  for its sandbox. Every Linux leg that runs Codex lifts the restriction
  first; the probe must unshare the network, as Codex does.
- **Cancelling `main`'s build for the next merge starves the release.** With
  merges coming faster than a build, five merges in two hours published
  nothing. `main`'s runs are not cancelled, and a build publishes even when
  `main` has moved, unless a newer commit is already released.
- **Automatic merging is for pull requests into `main`.** Another branch has
  no required checks: a stacked pull request with auto-merge on would merge
  into its base at once and reach nobody. See "Stacked pull requests".
- **A platform a pull request skips is a platform it can break.** Linux ARM
  and macOS Intel run on every integrated code candidate, full PR diagnostic and main release.
- **macOS Intel reports on a merge and decides a release.** Its hosted runner
  was lost mid-build 5 times in 240 queue and main runs, each one rebuilding
  every candidate behind it. On a pull request and a merge candidate a red
  Intel job leaves `OX merge check` green and the asset check leaves Intel
  out. `main` still requires it, so read a red Intel job before you merge.
  Intel no longer compiles (next entry), which is where those runners were lost.
  A runner that is lost ends as cancelled at the time limit, not failed;
  `app/ci/merge_check.py` accepts that when Intel is all that did not pass.
- **macOS Intel tests and packages; it does not compile. This is deliberate.**
  The same test build took 15-26 minutes on `macos-26-intel` and 6-8 on
  `macos-26`, the tests ran equally fast, and every Intel runner we lost was
  lost while compiling. `intel-build` in `desktop.yml` builds for
  `x86_64-apple-darwin` on Apple silicon; the Intel package leg unpacks that
  build at the same checkout path (tests hold compiled-in paths), runs it with
  `app/ci/built-tests.py` and assembles the package. Do not add a `cargo`
  call to a step the Intel leg runs: build it in `intel-build` and archive
  it. The Intel leg skips documentation tests, which the other legs run.
- **The first `/usr/bin/python3` on a macOS runner is slow.** It took up to
  8 s on Intel and 1 s on Apple silicon, then 0.1 s. A fixture written as a
  `#!/usr/bin/python3` script inherits that inside the test's own deadline:
  `simultaneous_desktops_start_one_daemon_that_survives_their_exit` failed on
  Intel when eight of them started cold against an 8 s wait. The package job
  starts that Python once before the tests.
- **So is the first `/usr/bin/git`.** It is a wrapper that starts xcodebuild to
  find git, for over 15 s on a runner. In the iPhone check it outlived the
  stopped host and read as a leak (#744). The fixture finds the real git
  before it starts the host.
- **An outside download in a merge candidate fails every candidate behind it.**
  On 2026-12-03 Ubuntu Snapshot and the npm registry failed 11 of 17 red
  queue runs, none caused by its pull request. Stock clients install through
  `app/ci/npm.sh`, which reads the downloads `main` saved today or
  yesterday before asking the registry. A job on `main` deletes older days.
- **Ubuntu Snapshot is a convenience, not a dependency.** On 2026-12-04
  snapshot.ubuntu.com served the ARM64 package index at 25 kB/s for nine
  minutes and then answered 500; ports.ubuntu.com served it in 3 seconds.
  `app/ci/apt-update.sh` uses the index `main` saved today or yesterday
  first (0.1 s, no network), then a snapshot for at most 120 seconds, then
  ports. Install ARM64 packages through it or `linux-deps.sh`, after
  `.github/actions/apt-index`.
- **A failed prerequisite of `publish-dev` holds every desktop platform.**
  TestFlight delivery is independent. Read the failed job before a manual retry.
- **A pinned download is fetched once, not on every run.** A required job
  failed on 2026-12-03 downloading a pinned Claude Code release; `curl
  --retry` does not repeat an HTTP/2 stream error. Fetch a file whose SHA-256
  you know with `app/ci/fetch-verified.sh`: it keeps a verified copy and
  tries each source with `--retry-all-errors`.
- **macOS provides a BSD `sha256sum`.** It lacks GNU long options. Read the
  digest from stdin and compare it as `app/ci/fetch-verified.sh` does.
- **`cargo test -p one-package` is not a slice of `--workspace`.** Cargo
  resolves features for the packages it is asked for, so the narrower build
  compiles the shared crates and the test again. The package job builds every
  test once; its scripts get executables from `app/ci/test-bin.sh`.
- **On macOS, a pseudo-terminal can drop what a program printed.** A test
  that closes its own copy of the terminal's writing end and then reads loses
  the whole output of a program that prints and exits at once: 1 run in 1500
  on macOS Intel, none on macOS ARM or Linux. Keep that end open until the
  program has exited and the output is drained
  (`tests/fixtures/setup_selector.py`).
- **An explicit model prewarms its HTTPS connection even with discovery disabled.** Keep external provider DNS out of terminal fixtures and allow their loopback servers. A slow lookup can hold the CLI open after the client exits.
- **Do not call Java from GPUI render, layout or paint on Android.** GPUI can run them on a heap stack segment, where ART answers every Java call with an exception. Defer the call with `cx.defer`, as `android_back.rs` does (#729).
- **Measure virtual transcript rows during prepaint.** At the tail, a bottom-aligned GPUI list can return no bounds for rows it just drew.
- **A test loop that reacts to every event must act once.** The desktop
  lists an approval until the host has taken the answer. A loop that answers
  "whenever an approval is listed" answers twice if any event arrives in
  between, and the host refuses the second as already resolved.
- If a fixture treats the appearance of a file as a ready signal, close a temporary file and rename it into place. The linked-worker test caught an empty result between file creation and the first write.
- **A fake of an outside service proves your reading of it, not the
  service.** The merge gate's tests passed while it required a field that
  Codex leaves empty; every labelled pull request would have been held. Read
  one real answer before you write the code that parses it.
- **Codex answers `@codex security review` with a review of the head
  commit**, posted as "Codex Review". The security row of its summary can
  stay at an earlier commit, and a finished security review with no findings
  leaves its findings fields empty, not false. Its security review starts
  when a pull request opens or a draft is marked ready, not on a push, so
  the merge gate makes a requested pull request a draft and ready again.
- **Tests that share a binary share a process.** A test that depends on a
  file descriptor being closed can be broken by a sibling test that spawns a
  child at the same moment. Explicitly unlock an installer guard on drop. A
  child between fork and exec can keep the lock alive through its inherited descriptor.
- **Host code takes the operator's directories from `RuntimeConfig`, not from
  `HOME` or XDG variables.** Engine tests passed in CI and failed on a
  developer machine whose real Desktop preferences and `codeox.toml` leaked in
  (#578). Give a `Store` the host's Desktop directory with `use_preferences_in`.
- **A test that writes a script and runs it can get "Text file busy".** The
  sibling's child holds the script's write descriptor until its exec. Write
  it with `executable::write` from `tests/common/executable.rs`.

- **OpenCode 2 is a different client behind the same command name.** Its
  commands share a background service that keeps the first launch's
  environment, it reads the config directory before the project config, and
  it ignores a provider whitelist. Its server has another session API under
  `/api`. Ask the installed client what it offers, and run every stock
  fixture against both generations.
- **The Workers runtime is not Node.** `fetch` with `redirect: 'error'`
  throws there and passed every Node test; only the deployed worker showed
  it. The Workers rate limit binding accepted 200 requests a minute against a
  limit of 60, so it is not a limit to rely on.
- **Keep simctl captures within the check's deadline.** In #688 two 45 s screenshots outlasted a 60 s pixel check while the final diagnostic showed the correct preview.
- **Choose the iOS simulator across all installed runtimes.** Xcode can list a Duo-only image last. Its shorter display left Home's final alignment row offscreen (#690).
- **On Android, do not call Java while GPUI draws.** It draws on a stack
  segment from the heap and every JNI call there throws, so #731's About
  screen said the version was unknown. Read before drawing or on a thread.
- **OX Mobile on Android draws with the fonts gpui-mobile loads** (Roboto,
  Noto Sans, Droid Sans) and the terminal fonts. None has `⇤`, `↵` or `⌫`,
  which iOS draws from its own fallback fonts. Use ASCII or a pixel glyph.

## Secrets

- The certificates and the App Store Connect key live only in the
  `apple-release` environment. The CLI, desktop, and mobile signing jobs enter it.
- The APNs key and the Cloudflare token live only in the `push-relay`
  environment. Only the push worker's deploy job enters it, and it installs
  nothing.
- Never reference a secret in a job that compiles third-party crates or
  installs third-party packages. That is why signing is a separate job.
- Which refs may enter the environment is a repository setting (`main` and
  `v*` tags), not something the workflow files enforce.

## Review guidelines

For anyone reviewing a pull request, human or automated. Security review has
its own rules in `SECURITY.md` and `docs/threat-model.md`.

Blocking:

- A test that is skipped, ignored, quarantined, retried or has a weakened
  assertion, without a root cause written down.
- A timeout made longer without a measurement showing the wait is slow.
- A secret referenced in a job that compiles or installs third-party code, or
  reachable from a pull request that does not come from this repository.
- A change to a path only `main` or a tag runs (signing, publishing, the
  release asset list) with no statement of how it was exercised.
- A new prompt, confirmation, block or limit on what the user or the agent may
  do, without a setting to turn it off and a named irreversible harm.
- A default that is stricter than stock Claude Code or Codex.
- A claim in the description that the diff or a run does not support.
- A change that duplicates or contradicts something on `main` today: the same
  feature built a second time, or a setting, flag, protocol field or format
  given a different meaning. Review against current `main`, not against the
  commit the branch started from; a clean merge does not show this.

Worth a comment, never blocking:

- A change to what Desktop or Mobile shows whose description does not show
  or describe how the screen looks afterwards. A missing screenshot is not a
  P0 or P1 finding.

Not worth a comment:

- Style the formatter and clippy already accept.
- A missing guard against the model or the user doing what they asked for.
- A request for more abstraction, more configuration or more comments.

Say plainly when a finding is a guess. Give the file, the line and the input
that goes wrong.

## Before asking for a merge

- Open a pull request ready for review. A draft holds queue admission.
- A pull request that changes what Desktop or Mobile shows makes the result
  visible in its description. Before and after screenshots are best when they
  are cheap to capture ([how](docs/verification.md#screenshots-for-ui-changes)).
  A mockup or a few lines saying what moved where is enough when they are
  not. No change needs a real capture to merge.
- Codex reviews a ready PR on open and after each push. Resolve findings on
  the current head. Posting `/queue <full-head-sha>` requests an exact-head
  security review if one is missing and waits for both reviews and scoped CI.
- Ask by hand (`@codex review`) in two cases only: no review of the head
  commit has appeared, or you resolved a P0 or P1 thread. Resolving alone
  does not put the pull request back in line.
- **Close every finding you act on.** Reply on its thread with the commit
  that fixes it, or with why it is wrong, and then resolve the thread. A fix
  that is pushed with the thread left open still counts as an open finding:
  an unresolved P0 or P1 thread holds the merge, and nobody reading the pull
  request can tell it was dealt with.
- Resolve a P0 or P1 thread only when it is fixed or shown to be wrong, never
  to get the pull request moving.
- Request admission with `/queue <full-head-sha>` when the change is ready.

## OX Arcade design system (Desktop & Mobile)

Every UI change in `app/ox-desktop` and `app/ox-mobile` follows
[docs/design-system.md](docs/design-system.md) (and mobile specifics in
`app/ox-mobile/DESIGN.md`):

- **Core principle:** *The cabinet is pixel, the screen is clean.* Build
  surfaces from `crate::kit` (Desktop) or `crate::arcade` (Mobile) using
  `Palette::get(cx)` — never raw theme boxes or hex literals.
- **Buttons:** At most one primary key-cap CTA (`accent_dim` bottom bevel) per
  view. Tabs, choices, and selectors always use uniform-height segmented/choice
  controls (never `primary = selected`). Confirmations apply only to
  irreversible harm and require a user setting to disable them.
- **Session lists:** Keep workers, native subagents and automated reviews under their recorded lead on every platform, including search and project views. Keep unresolved workers in a separate group. Verify every ordered pair of worker-capable harnesses for live and saved sessions against the [hierarchy requirements](docs/design-system.md#leads-and-workers-in-session-lists).
- **Settings:** Place every setting in one of the 4 canonical groups
  (`HOST & FLEET`, `ACCOUNTS & MODELS`, `WORKSPACE`, `ADVANCED`), with live
  Mobile disclosure summaries and non-blocking inline Desktop saves.
- **Mobile-first / headless-host parity:** Keep native iOS/Android and Desktop
  at full parity so a phone-only user with a headless `ox-host` can perform
  every workflow cleanly (`>= 44pt` touch targets, `48pt` primary/approval CTAs,
  wrapping button/chip rows at large text sizes, explicit sheet `Close`
  controls, and Reduce Motion honored).

## Local checks before you push

```sh
cargo fmt --all -- --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
cargo fmt --manifest-path app/Cargo.toml --all -- --check
sh -n install.sh && bash -n install.sh && shellcheck install.sh
python3 -m unittest discover -s app/ci -p 'test_*.py'
```

`app/ci/linux-deps.sh shellcheck` installs shellcheck on Ubuntu.

## Keeping this file true

When CI teaches you something that would have saved an hour, add one line here
with the reason. When a line stops being true, delete it. Keep the file short
enough to read in full.
