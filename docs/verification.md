# Verification and performance

[Quickstart](../README.md) · [Compatibility matrix](compatibility.md)

## Reproduce the checks

Run these from the repository root. The stock-client fixtures use disposable homes,
dummy credentials and loopback vendor and Brave servers. They do not need API keys.

```sh
cargo fetch --locked
cargo test --locked --offline
cargo build --release --locked --offline
python3 tests/fixtures/setup_selector.py

CODEOX_TEST_CODEX_BIN=/path/to/codex-0.171.0 \
  cargo test --locked --offline --features test-brave --test stock_codex_smoke -- \
    --ignored --test-threads=1

OX_TEST_CLAUDE_BIN=/path/to/claude-2.1.330 \
  cargo test --locked --offline --features test-brave --test stock_claude_smoke -- \
    --ignored --test-threads=1

CODEOX_TEST_CODEX_BIN=/path/to/codex-0.171.0 OX_TEST_CLAUDE_BIN=/path/to/claude-2.1.330 \
  cargo test --locked --offline --test shared_gateway -- --ignored --nocapture

CODEOX_TEST_CODEX_BIN=/path/to/codex-0.171.0 OX_TEST_CLAUDE_BIN=/path/to/claude-2.1.330 \
  cargo test --locked --offline --test shared_codex_home -- \
    --ignored --test-threads=1

CODEOX_TEST_CODEX_BIN=/path/to/codex-0.171.0 OX_TEST_CLAUDE_BIN=/path/to/claude-2.1.330 \
  python3 tests/fixtures/background_workers.py

CODEOX_TEST_CODEX_BIN=/path/to/codex-0.171.0 \
  cargo test --locked --offline --bin ox stock_codex_emits_web_run -- --ignored
```

The setup selector check uses a POSIX pseudoterminal and Python 3.
It runs the release binary and checks which stock client command each choice
would invoke, including reuse of existing native sign-ins. The Codex auth
fixture needs Python 3 and OpenSSL for a throwaway HTTPS server. It compares the
native profile before and after a relay turn, including logs and databases
whose paths are set in the native config. The stock Claude Code fixture
compares its native profile before and after account detection, a relay turn,
and a resume.

The stock Codex and Claude Code worker fixtures each make a real MCP call from
the stock client to an API provider fixture. They check that the worker receives
only the delegated task and its provider credential, and that the reply reaches
the main model over its original route. [API workers](configuration.md#subscription-main-session-with-api-workers)

The background worker fixture starts a stock Codex goal and a stock Claude
Code workflow through MCP, polls for results, exercises a workspace edit, and
cancels a running job. Set `OX_TEST_WORKER_HOLD_SECONDS=95` to check a goal
that takes longer than the short text tool's timeout.
The coding fixtures need working stock-client sandbox support and permission to bind
loopback sockets. See the [Codex fixtures](../tests/fixtures/stock_codex/README.md)
and [Claude Code fixtures](../tests/fixtures/stock_claude/README.md) for details.

`cargo test` also runs the installer against a local archive: a fresh install,
an upgrade, a wrong checksum, a missing build and an unknown option. It uses
`file://` URLs and needs no network. To lint the installer the way CI does:

```sh
sh -n install.sh && bash -n install.sh && shellcheck install.sh
```

GitHub Actions runs the offline checks and packages native binaries for both
architectures on Linux and macOS. Each platform runs the setup selector from the
packaged binary, tests updater downloads and atomic replacement over loopback,
and installs its own archive with `install.sh` twice (fresh, then upgrade). See
[install options](configuration.md#install-options).

### How releases are published

For maintainers. Both publishing jobs depend on the baseline stock-client checks, four platform builds, native and desktop checks and signed CLI verification. Latest-client results are advisory on release builds.

- **Dev.** A successful release build of `main` replaces the pre-release tagged `dev`. CI
  uploads the new files to a hidden draft, checks its source commit and asset
  count by the exact staging tag, and then swaps it in. The previous dev build
  stays downloadable until the new one is complete. The job
  then installs the published build with `sh install.sh --dev` and checks its
  version. If a dev publish fails, use **Run workflow** on `main` to publish
  again. A re-run of an older commit does not replace a newer dev build.
- **Stable.** Pushing a tag `vX.Y.Z` on a commit from `main` publishes that release and marks it as
  the latest. The tag sets the version the binaries report. `Cargo.toml` does
  not need to match it.
- **Version numbers.** A dev build is the highest stable version with the
  patch raised by one, then `-dev.` and the workflow run number. With no
  stable release it is `0.0.1-dev.N`. On main, CI records the visible version and
  Play version code together in the SHA’s `delivery/release-version` status
  using the original main push run number. Retries reuse both values.

Documentation-only PR and queue runs check local Markdown links, anchors and shortcut parity. Scoped code PRs build the Linux x86-64 CLI and run the additional lanes selected for the change. The optional `full-ci` label adds all release targets and unsigned package checks. To request a merge, the maintainer comments `/queue <full-head-sha>` on the PR. The existing scoped run and exact-head reviews must pass. Code merge candidates always run that matrix. Use `python3 app/ci/queue_timing.py RUN_ID` on a completed merge-group CI run to distinguish time waiting to start from execution and total queue residence. On main the rolling dev release and TestFlight each cover outstanding commits to their own inputs. Each main release run also reports, in the job `Could the merge candidate's build be released (observation)`, whether the merge queue's own build of the newest commit that changes what dev ships is present and passes the release asset list. It releases nothing from that build and is never red. Ordinary docs affect neither channel. A tag-protection rule or ruleset that covers

To assess a narrower queue gate without changing required CI, run `python3 app/ci/queue_timing.py --recent 100` from a checkout with authenticated `gh`. The same scope planner logs the PR-shaped alternative during the existing version job, with no extra runner. Older candidates can be compared when the exact logged base and candidate objects are available locally. The report groups observed plans by frequency and measured ready-time savings, separates queue admission, runner wait and execution, and lists cases where a successful scoped result would have missed a failing omitted job. Missing focused jobs, unavailable metadata and canceled runs are not green evidence. It also counts candidate runs per pull request and names each failed job with its first failed step: one failed candidate rebuilds every candidate behind it, so those failures set queue time more than the length of one run.

Before proposing a gate change, gather at least 50 comparable code candidates over at least one week with zero missed required-gate failures. Report unknowns and how the sample covers common change types; keep full CI for unclassified, packaging, toolchain and shared/native changes unless separately validated. If there are misses or the sample is too narrow, tighten the policy rather than enabling it by default. Timing saved is an estimate using jobs on current full runs, not a promise about future queue residence.
the `dev` tag, or immutable releases, would make the dev job fail at its swap
step.

## Checking delivery

The `commit` file on each `delivery-state/<channel>` branch records the exact main commit confirmed for that channel. The channels are `dev`, `testflight` and `android`. These branches contain delivery metadata only, so the repository workflow can record a verified build even when the verified commit is behind the workflow revision on main. CI still reads the old `delivered/<channel>` tags and uses the newer verified position during rollout. Keep the old tags until every populated channel has a branch record at least as recent as its old tag. Dev confirmation includes installing the public build. TestFlight confirmation requires Apple’s VALID processing state for the uploaded OX Mobile build number. FAILED and INVALID fail delivery. CI records the rejection against the exact receipt and a later main run can submit a replacement for the outstanding iOS change. Pending, unavailable and not-yet-visible results are checked again against the existing upload. With `TESTFLIGHT_EXTERNAL_GROUPS` set, a `VALID` build is also added to those external groups and submitted for Beta App Review. The release job and the hourly recheck report its external state, but that state never holds or fails the delivery position. [External TestFlight groups](../app/ox-mobile/README.md#external-testflight-groups)

Android confirmation requires the exact version code and shared release version to be on the Google Play `internal` track. The publisher reads the track in a fresh edit after committing and exits successfully only on an exact match; the Android delivery position advances after that check. The `ox-android-submission` artifact records the commit, version code, version name and upload time. The initial baseline is the main commit that introduced the Play publisher. Subsequent Android changes stay due across failed builds and documentation-only pushes. The hourly recheck and the publisher share a concurrency group because both open Play edits. A later main run sees that receipt and verifies the same build instead of uploading it again. A version code that is still absent after 30 minutes is marked rejected so a replacement can be submitted. A code from a newer build is never replaced by a late retry.

The **Check delivery age** workflow runs at minute 17 each hour and supports a manual run on main. It reports the oldest relevant merge more than two hours past landing, alongside the last delivered SHA. GitHub schedules can start late. To inspect the TestFlight range, use the last delivered SHA from the workflow report in `git log --first-parent SHA..origin/main`. See `app/ci/pr_scope.py` for the inputs to each channel.

**Nightly release recovery** checks at 00:17 and 03:17 UTC. It defers when it sees a queued or running main CI run. When main is idle, it dispatches the normal CI workflow for the exact main commit, which checks the dev and TestFlight delivery positions and, when Play delivery is enabled, the Android position. Verified positions and pending mobile receipts suppress repeat uploads. A stale request does no release work. Android APKs continue to build on relevant pushes.

To rehearse the dispatcher without starting production CI, run **Nightly release recovery** manually with **Dry run** enabled. After merge, verify a no-op when all enabled channels are current and inspect the first real recovery's main CI run, publication and delivery markers. Normal manual CI runs still allow an explicit rebuild.

## Screenshots for UI changes

A pull request that changes what OX Desktop or OX Mobile shows makes the result visible in its description. Screenshots of each changed screen are the best way: **before** from `main` and **after** from the pull request's head. When a capture is costly, for example a screen that needs a signed-in account or fixture data `main` does not have, a mockup or a short description of what moved where is enough. Screenshots are not required to merge. Say which screens and platforms were captured and which were not. None of these captures use your own screen.

### OX Mobile: from CI

The mobile lane runs on every pull request that changes the phone app or what it reads from the host ([`pr_scope.py`](../app/ci/pr_scope.py)). It photographs real screens on an iOS 27 simulator ([`check-ios-launch.sh`](../app/ox-mobile/check-ios-launch.sh)) and an Android emulator ([`check-android-relaunch.sh`](../app/ox-mobile/check-android-relaunch.sh)), and keeps them as the `mobile-ios-launch` and `mobile-android-debug` artifacts:

| Screen | iOS | Android |
| --- | --- | --- |
| Pairing, Settings, approval notice, Find and Project Hub, Sessions and transcript, list alignment (`home`, `saved-home`, `empty-home`, `activity`, `all-hosts`, `all-hosts-search`, `home-scene`, `host-workers`) and the Hosts tab's host order editor (`hosts-reorder`) | `launch`, `settings`, `approval-notice`, `find-navigation`, `sessions-scroll`, `transcript-reader`, `alignment-*` | not captured |
| Arcade gallery: projects, conversation, approval, permissions, dark, light, largest text ([`gallery.rs`](../app/ox-mobile/src/arcade/gallery.rs)) | `gallery-*` | not captured |
| Pairing in both orientations | not captured | `pair-portrait`, `pair-landscape` |
| Terminal grid | `terminal-grid` | `terminal-grid` |
| Paired host terminal and file preview ([`paired_terminal.py`](../app/ox-mobile/tests/fixtures/paired_terminal.py)) | `paired-terminal/ready`, `input-ok`, `compose`, `file-preview/*` | the same names |

Fetch both sides once the pull request's mobile jobs have finished:

```sh
python3 app/ci/pr_screenshots.py fetch "$(git rev-parse origin/main)" /tmp/shots/before
python3 app/ci/pr_screenshots.py fetch "$(gh pr view <pr> --json headRefOid --jq .headRefOid)" /tmp/shots/after
```

`main`'s push run builds only the iPhone app. Its merge queue run of the same commit also has Android, and `fetch` takes each platform from the newest run of the commit that kept it. Artifacts expire, so publish the images you use (below).

When a changed screen has no capture and you want one, add a launch mode with fixture data in the same pull request, as `--arcade-gallery=<scene>` does, or a step in `paired_terminal.py`, and capture it in the existing launch check. `main` has no such mode yet, so that screen has no before image: say so and show the nearest screen `main` does capture. On a machine with `/dev/kvm` and the Android SDK, `check-android-relaunch.sh` takes the same Android screenshots locally. Without KVM, use CI.

### OX Desktop: in a private compositor

[`desktop_screenshot.py`](../app/ci/desktop_screenshot.py) runs an `ox-desktop` build in its own headless sway ([`wayland-smoke.sh`](../app/ci/wayland-smoke.sh)), with a fresh HOME, and saves PNGs with `grim`. It needs Linux with `sway`, `grim`, `wtype` and `swaymsg`; `app/ci/linux-deps.sh sway grim wtype` installs them on Ubuntu. Steps click controls by id or label through the desktop's probe socket (`--desk-stats`), click a point, type, and save the output or a single window:

```sh
python3 app/ci/desktop_screenshot.py <build>/ox-desktop /tmp/shots/desk-before \
  press:Hosts "press:Pair a host" shot:/tmp/shots/before-pair-host.png
```

Run `controls` as a step to list the ids the window reports. A window the probe does not report, such as the remote folder picker, takes `click:X,Y` on the 1280x900 output. `--remote-host` starts a disposable host from the `ox-host` beside the desktop, names it "Remote host" and replaces `{PAIRING}` in the steps with its invitation link and `{REMOTE_HOME}` with its home folder. Pairing reaches it by its key, so the machine needs network access.

Build `main` and the pull request's head in two `git worktree` checkouts. A tree from `git archive` keeps commit-time file dates, and with a shared `CARGO_TARGET_DIR` cargo then treats the other checkout's crates as up to date and links them in. Run `touch` on its files first if you use one.

### Put the images in the description

GitHub uploads images only from its web editor. `pr_screenshots.py publish` commits PNGs to the `pr-screenshots` branch under `<pr>/` through the GitHub API, without a checkout, and prints a Markdown table. Name the files `before-<screen>.png` and `after-<screen>.png` to pair them. No workflow runs on a push to that branch.

```sh
python3 app/ci/pr_screenshots.py publish <pr> /tmp/shots/before-*.png /tmp/shots/after-*.png > /tmp/shots/table.md
gh pr view <pr> --json body --jq .body > /tmp/shots/body.md
# Add a "## Screenshots" section with the table and the list of screens not captured.
gh pr edit <pr> --body-file /tmp/shots/body.md
```

The images load from `https://github.com/oxstack/ox/blob/pr-screenshots/<pr>/<file>.png?raw=true`.

## Live smoke checks

The Linux ARM64 build returned a short, exact reply through both gateway
frontends with OpenAI Responses, Anthropic Messages (`2026-10-21`), OpenRouter
Responses, OpenCode Go Chat Completions and Alibaba Cloud Token Plan Chat
Completions. See [provider setup](configuration.md#add-a-provider) for endpoint
details.

A separate tmux walkthrough ran the installed Codex CLI 0.171.0 and Claude Code
2.1.330 through `ox codex` and `ox claude`. Both clients completed live turns
with Alibaba Token Plan, Anthropic, OpenCode Go, and OpenRouter. Claude Code
also completed a turn with OpenAI. The same OpenAI key received an organization
access error from the OpenAI API when used through Codex.

Both interactive clients replied with the selected Alibaba alias. Codex's
`/model` picker listed all five configured models. Claude Code showed a subset
in its stock picker, and a qualified `--model` alias selected the other routes.
A separate turn in each client read a disposable README through its file tools,
returned the marker text, and left the file intact.

Both clients used live Brave search and returned the official Rust Book link.
Codex used the Alibaba route and Claude Code used the Anthropic route. These
checks ran with disposable client homes and private local credentials. CI
uses loopback vendors and Brave fixtures.

### Antigravity ACP

The official Linux x86_64 Antigravity CLI 1.5.19 advertised its stdio server with `agy acp --help` and accepted ACP `initialize` using OX’s client identity. The signed-out probe used an isolated temporary profile. Session creation, listing, loading and resume returned `Authentication required`. Authenticated requests require a Google sign-in on the host. [Google's ACP documentation](https://antigravity.google/docs/cli/acp/)

The host fixture exercises a Claude Code plan handoff (with slash-command quoting in carried context), mode selection including `auto`, thinking-level (`thought_level`) selection, advertised slash commands (`available_commands_update`), native `session/fork`, `_meta.antigravity.systemPrompt.append` and `ox://turn-context` fallback, pinned-model Antigravity goal workers, permission replies, cancellation, and history replay over ACP. Pass the Linux Antigravity CLI as the third argument to exercise the real signed-out launch through `ox-host` as well.

```sh
python3 app/tests/host_antigravity_session.py /path/to/ox-host /path/to/ox /path/to/agy
```

### Antigravity review tool

From the repository root, run the launch-scoped MCP fixture:

```sh
cargo test --locked --test launcher_search a_subscription_session_can_consult_the_hosts_named_antigravity_model -- --exact
```

Executable fixtures exercise Codex and Claude subscription launches without an API provider, catalog filtering, a multiline brief, strict and host permissions, the answer and an unavailable-model error. To check live Google-account access, follow the [design review walkthrough](configuration.md#ask-antigravity-for-a-design-review) with a model listed by the host’s own `agy models`.

### Corrections in agent prompts

The host changes a word in an agent's prompt only for clients that pass this
fixture. It runs each stock client in OX's terminal with a temporary home and a
loopback model, and compares every draft with the prompt the model received.

```sh
cargo build --locked --manifest-path app/Cargo.toml -p ox-pty --example terminal_drive
python3 app/tests/stock_terminal_replace.py app/target/debug/examples/terminal_drive \
  --claude "$(command -v claude)" --codex "$(command -v codex)" --opencode "$(command -v opencode)"
```

A slow machine may refuse a correction. The text then has to stay exactly as it
was typed, and at least three quarters of the corrections have to be applied.

CI runs each client in its own `Corrections in agent prompts` job, on the
baseline and the latest version: for changes to the terminal, this fixture or
the workflow, for every merge candidate, and nightly on the latest version.

[`agent_terminal.py`](../app/ox-mobile/tests/fixtures/agent_terminal.py) checks
the phone's side on an Android emulator. It installs nothing: first install a
debug app built with `OX_PAIRED_TERMINAL_SMOKE=1`. The emulator's own spell
checker offers the fix, and the script taps it, undoes it and compares the
prompt with what the model received. No CI job runs it, and there is no such
check on iPhone.

On a busy machine Android's "System UI isn't responding" dialog can cover the
app and take the tap. Turn such dialogs off on the emulator first:
`adb shell settings put global hide_error_dialogs 1`.

```sh
PYTHONPATH=app/tests:app/ox-host-web/tests python3 app/ox-mobile/tests/fixtures/agent_terminal.py \
  app/target/debug/ox-host target/debug/ox "$(command -v claude)" /path/to/artifacts
```

### Standalone OpenCode

Run the local provider fixture against the candidate OX binary and the installed
OpenCode executable.

```sh
cargo build --locked --bin ox
python3 tests/fixtures/stock_opencode.py target/debug/ox "$(command -v opencode)"
```

The fixture checks model listing, streamed Messages, Responses and Chat
Completions, a stock read tool call, resume, and interrupt. It uses a temporary
project and separate XDG roots. No live vendor account is required.

The fixture asks the supplied client what it offers and holds the launch to
that. It was run against OpenCode 1.19.5 and 2.4.4, which differ in four ways
that matter to the launcher:

- **Server.** OpenCode 2 commands share a background service that outlives
  them. OX reads the help of the user's own command and adds `--standalone`
  when that command offers it, so each launch has a private server with its
  own relay address. A launch that already names `--standalone` or `--server`
  is left alone. The fixture fails if a launch leaves the service's
  `service.json` in the OX profile.
- **Configuration order.** OpenCode 1 reads `OPENCODE_CONFIG_DIR` after the
  project config and OpenCode 2 reads it before. Both read
  `OPENCODE_CONFIG_CONTENT` last, so OX sends its route there as well. A
  catalog above 96 KiB stays on disk and only the provider, credential
  reference and default model go inline.
- **Model list.** OpenCode 2 ignores a provider `whitelist`, so it also lists
  a model that the project declares under the `ox` provider. The OX gateway
  refuses such a model, and the fixture checks that it reaches no provider.
  `ox opencode models` remains the list of models OX serves.
- **Arguments.** `opencode models` takes a provider argument only in
  OpenCode 1, and the stock read tool names its path `filePath` in OpenCode 1
  and `path` in OpenCode 2. These are stock arguments that OX passes through.

The hosted route works with both generations through the session
contract the installed server offers.
[Hosted route verification](design/desktop/opencode-host-runtime.md#verification)

## Client updates

ox launches `codex`, `claude`, or `opencode` from `PATH` with launch-scoped
provider settings and a relay credential. Client updates take effect on the
next launch.

The [CI workflow](https://github.com/oxstack/ox/actions/workflows/ci.yml)
runs the same coding, tool, search, resume and auth scenarios against two inputs:

- **Baseline** verifies Codex 0.171.0, Claude Code 2.1.330, and OpenCode 1.19.5
  against published checksums on PRs and pushes to `main`. It keeps a repeatable
  compatibility reference.
- **Latest** tracks the official release channels of Codex, Claude Code, and
  OpenCode. The OpenCode job follows its official GitHub `latest` release
  alias. This track runs on PRs, pushes to `main`, and daily on the default
  branch. Both tracks record the installed versions in the job summary.
  Use **Run workflow** to check for a new upstream release on demand.

Latest-client failures block the scheduled run. On PRs and release builds, the latest track is advisory and the baseline is required. Check the Actions
logs for the failing scenario and client version. To reproduce with your installed
client, pass the installed executable to the corresponding fixture. The tests
exercise the behavior of the supplied binary.

Enable **Actions → Only notify for failed workflows** in your GitHub notification
settings for failure alerts. GitHub sends scheduled-run notifications to the account
associated with the schedule. [GitHub Actions notifications](https://docs.github.com/en/actions/concepts/workflows-and-actions/notifications-for-workflow-runs)

## How ox stays fast

ox is on the path of every token, so the design goal is to add nothing you can
notice.

- **One process, one thread.** A single-threaded async runtime. There is no
  channel hop between reading a token from the provider and writing it to the
  client, and no polling loop while idle.
- **Three system calls per token.** Wait, read, write. Tokens are never
  batched or held for a timer.
- **Pass-through where the formats match.** Codex on a Responses API and
  Claude Code on a Messages API have their streams forwarded as they arrive.
- **Event-by-event translation elsewhere.** A translated stream is reframed
  one event at a time and never buffered end to end.
- **No Nagle delay.** Client sockets use `TCP_NODELAY`. Without it, a client
  that is busy rendering holds back the tokens behind it for up to 40 ms.
- **Connections are reused.** One pooled HTTPS client per process. After a
  translated stream ends, ox reads the short rest of the provider's HTTP body
  in the background so the connection returns to the pool and the next request
  skips the TCP and TLS handshake.
- **Connections survive a pause.** An unused provider connection is kept for
  five minutes, with TCP keep-alive every 30 seconds so a NAT gateway does not
  drop it while you read or type.
- **HTTP/2 where the provider offers it.** Parallel requests, such as a
  background worker, a classifier and the main conversation, share one
  connection. A provider that only speaks HTTP/1.1 is used as before. Set
  `OX_HTTP1=1` to force HTTP/1.1 for a provider or proxy with a broken HTTP/2
  implementation.
- **The first prompt does not wait for a handshake.** Once the launch model
  is known, ox opens the connection to its provider while the client starts.
  Model discovery already does this for providers that list their models; for
  a provider with `discovery = false`, ox sends one request without
  credentials to open the connection.
- **Provider prompt caches are used.** Both clients replay the whole
  conversation on every turn, so a cache miss costs seconds and the full
  input price. What ox does on each route:

  | Client | Provider API | Caching |
  | --- | --- | --- |
  | Codex | Responses | Passed through unchanged, with Codex's `prompt_cache_key`. |
  | Codex | Messages | ox marks the system prompt and the end of the conversation as cache breakpoints. Without them the Messages API caches nothing. |
  | Codex | Chat Completions | The provider's automatic prefix cache. `prompt_cache_key` is not sent, because some providers reject it. |
  | Claude Code | Messages | Passed through with Claude Code's own cache markers. |
  | Claude Code | Responses | The provider's automatic prefix cache, with the session ID as `prompt_cache_key`. |
  | Claude Code | Chat Completions | The provider's automatic prefix cache. |

  On every translated route the request for a later turn starts with exactly
  what the earlier turn sent, which is what a prefix cache needs. Claude
  Code's billing line, whose fingerprint changes with each conversation, is
  left out of translated requests so sessions, subagents and workers share
  one cached system prompt and tool list. On OpenRouter, which caches Claude
  models only on request, ox adds the top-level `cache_control` field to
  Responses and Chat Completions requests.
- **Parallel startup.** `ox codex` loads Codex's bundled model catalog while
  provider model lists are fetched, so a launch waits for the slower of the
  two and not their sum.
- **Small release build.** Whole-program optimisation and no symbol table.
  This makes the download and memory use smaller. It did not measurably change
  speed. Panics still unwind, so one failed connection cannot take the relay
  down.
- **Nothing extra on the request path.** No request logging and no disk
  writes while relaying.

Translation copies the request body: a 1 MB conversation adds about 3 to 5 ms
before its first byte in the measurement below. HTTP/2, the connection warm-up
and the cache markers are covered by unit tests but have not been measured
against a live provider, because CI makes no public inference requests.

These tests fail if a change holds tokens back or stops reusing connections.
They need no timing thresholds and run in the normal test suite:

```sh
cargo test --locked --bin ox -- \
  a_translated_token_is_forwarded_without_waiting_for_the_next_chunk \
  a_responses_token_is_forwarded_without_waiting_for_the_next_chunk \
  a_finished_translated_stream_keeps_its_upstream_connection \
  accepted_relay_connections_disable_nagle \
  the_bundled_catalog_loads_while_providers_are_discovered
```

## Benchmark a release on Linux

```sh
cargo fetch --locked
cargo build --release --locked --offline
ox_release_copy=$(mktemp -d)
cp target/release/ox "$ox_release_copy/ox"

CODEOX_BENCH_BIN="$ox_release_copy/ox" \
  cargo test --release --locked --offline --test relay_benchmark -- --ignored --nocapture

OX_BENCH_CLIENT=claude CODEOX_BENCH_BIN="$ox_release_copy/ox" \
  cargo test --release --locked --offline --test relay_benchmark -- --ignored --nocapture
```

The two runs take about six minutes in total. For each API the harness samples
60 seconds of warmed idle memory and CPU, 40 paired first-event times against the same
loopback mock, and peak memory with eight concurrent streams. It measures the relay
process alone and excludes real model and network latency.

For a quicker pass of about one minute per client, shorten the idle window and
the stream hold. Use the full run for numbers you intend to publish:

```sh
CODEOX_BENCH_BIN="$ox_release_copy/ox" CODEOX_BENCH_IDLE_SECS=10 CODEOX_BENCH_STREAM_HOLD_MS=500 \
  cargo test --release --locked --offline --test relay_benchmark -- --ignored --nocapture
```

Each run ends with `RESULT: PASS (16 checks)` when every target is met.

### Current measurement

Measured on 2026-11-23 on a release build of this branch, after the latency
changes described above. The host was a 4-vCPU Intel Xeon 2.1 GHz Firecracker
virtual machine running Linux 6.18 and Ubuntu 24.04. Everything ran on
loopback against a mock provider. System calls are slow on this kind of
virtual machine, so the CPU figures are pessimistic for a laptop.

The first four rows come from the quick form of the benchmark above, for all
six client and API combinations. Both clients ended with
`RESULT: PASS (16 checks)`.

| Measure | Result |
| --- | --- |
| Added time to first event, p95 | 0.32 to 0.58 ms |
| Added time to first event, p50 | 0.10 to 0.30 ms |
| Warm idle memory (RSS) | 5.8 to 6.3 MiB |
| Idle CPU | 0.0000% of one core over 10 seconds |
| Release executable | about 5.6 MB (8.4 MB before the release profile) |

The rows below come from a separate loopback stream harness that is not part
of this repository. It streamed tokens through ox and directly, and compared
the two. They cannot be reproduced with the commands on this page. The
regression tests in [How ox stays fast](#how-ox-stays-fast) guard the same
behaviour.

| Measure | Before | After |
| --- | ---: | ---: |
| Delay added per token at 200 tokens/s, p50 | 0.06 to 0.12 ms | 0.06 to 0.12 ms |
| Delay added per token at 200 tokens/s, p95 | | at most 0.15 ms |
| Total stream time | | +0.0% |
| Delay added per token with a client busy 3 ms per read (Codex on Chat Completions), p95 | 38.7 ms | under 0.1 ms |
| New provider connections in 20 requests, each of the four translated paths | 20 | 0 |
| New provider connections in 20 requests, each of the two pass-through paths | 0 | 0 |
| Launch with a 150 ms catalog command and a 300 ms model list | 461 ms | 309 ms |
| CPU per token | | 63 to 101 µs, or 1.3 to 2.0% of one core at 200 tokens/s |
| Added time to first byte for a 1 MB request | | 2.7 to 4.6 ms |

“Before” is commit `fcf77de`. An empty cell was not measured separately.

### Earlier full run

A release build of commit `22dfc62`, from before the latency changes above, met
its memory, CPU, and added-latency targets for all six client and protocol combinations. The test ran on a Qualcomm
Oryon host with 12 logical CPUs running Linux 7.3.0-77-omarchy (aarch64) on 2026-11-23.
SHA-256 of the local executable used in the test
`ee83bf98511205f872191c2c0a5084d042eb2c883a24e610e1ca3f051dfa00eb`.

| Client | Upstream API | Added p95 first event | Warm idle RSS | Peak RSS, eight streams |
| --- | --- | ---: | ---: | ---: |
| Codex | Responses | 0.749 ms | 5.586 MiB | 5.875 MiB |
| Codex | Chat Completions | 0.765 ms | 5.672 MiB | 5.961 MiB |
| Codex | Anthropic Messages | 1.181 ms | 5.680 MiB | 5.996 MiB |
| Claude Code | Responses | 0.554 ms | 5.625 MiB | 7.750 MiB |
| Claude Code | Chat Completions | 1.478 ms | 5.664 MiB | 8.074 MiB |
| Claude Code | Anthropic Messages | 0.768 ms | 5.613 MiB | 5.926 MiB |

Idle CPU recorded zero ticks in every 60-second window. The Codex and Claude Code
request fixtures were 2,248 B and 2,469 B. Direct Chat Completions and Anthropic Messages
requests were 1,974 B and 1,692 B. The Responses, Chat Completions and Anthropic SSE
fixtures were 3,184 B, 1,695 B and 1,433 B. The mock held the eight streams for 1,500 ms.
[Benchmark fixtures](../tests/fixtures/benchmark)
