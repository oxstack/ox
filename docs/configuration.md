# Install and configure ox

[Quickstart](../README.md) · [Compatibility](compatibility.md) · [Verification](verification.md)

## Install options

```sh
curl -fsSL https://raw.githubusercontent.com/oxstack/ox/main/install.sh | sh
```

The installer works on macOS and Linux. It picks the build for your machine,
downloads it with its `.sha256` file, verifies the checksum, and installs
`~/.local/bin/ox` with an atomic rename. A running ox keeps its old file until
it exits, so the same command also upgrades. If the checksum does not match,
nothing is installed. When it finishes it prints the installed version, the
line to add to your shell profile if the directory is not on `PATH`, and the
next step, `ox setup`. Install the stock `codex` or `claude` CLI separately.

| Machine | Platform name (`<target>`) | Requirements |
| --- | --- | --- |
| macOS Apple silicon (`Darwin arm64`) | `aarch64-apple-darwin` | macOS 11 or newer |
| macOS Intel (`Darwin x86_64`) | `x86_64-apple-darwin` | macOS 11 or newer |
| Linux x86-64 (`Linux x86_64`) | `x86_64-unknown-linux-gnu` | glibc 2.39 or newer |
| Linux ARM64 (`Linux aarch64`) | `aarch64-unknown-linux-gnu` | glibc 2.39 or newer |

The installer needs `curl` or `wget`, `tar`, and `sha256sum` or `shasum`. On
Linux it checks the glibc version first. With an older glibc or musl it stops
and prints the [source build](#build-from-source) command.

| Installer option | Effect |
| --- | --- |
| `--allow-unsigned` | On macOS, allow a build without the OX release identity to replace a signed installation. `OX_ALLOW_UNSIGNED=1` has the same effect. |
| `--desktop` | Install the native workbench with its matching host and CLI. |
| `--host` | Install the headless session host and CLI with idle updates. |
| `--stable` | Install the latest stable release. This is the default. |
| `--dev` | Install the dev pre-release. Pass it as `… \| sh -s -- --dev`. |
| `OX_CHANNEL=stable` or `OX_CHANNEL=dev` | Same as the flags. A flag wins over the variable. |
| `OX_INSTALL_DIR=/absolute/path` | Install directory. The default is `$HOME/.local/bin`. |
| `OX_INSTALL_BASE_URL=URL` | Download `ox-<target>.tar.gz` and its `.sha256` from this URL instead of GitHub, for a mirror or an offline copy. |
| `OX_INSTALL_SKIP_GLIBC_CHECK=1` | Skip the Linux glibc check. |

### Release channels

| Channel | Source | Version | Fixed download URL |
| --- | --- | --- | --- |
| stable | A pushed tag `vX.Y.Z` on a commit from `main` | `X.Y.Z` | `https://github.com/oxstack/ox/releases/latest/download/ox-<target>.tar.gz` |
| dev | Release builds of `main` | `X.Y.(Z+1)-dev.N` | `https://github.com/oxstack/ox/releases/download/dev/ox-<target>.tar.gz` |

Before the first stable release, running the installer without a channel prints
`No stable ox release is published yet. Installing the dev build instead.` and
continues. With an explicit `--stable` it stops and asks you to run it again
with `--dev`.

The dev channel is a single GitHub pre-release tagged `dev`. CI replaces it
after a successful release build of `main`. CI skips a dev release when it confirms only documentation under the paths in its docs-only check changed since the published build. [Release workflow](../.github/workflows/ci.yml) Its
version is the highest stable version with the patch number raised by one,
then `-dev.` and the CI run number. With no stable release that is
`0.0.1-dev.N`. A dev version always sorts below the stable release it leads
up to: `0.0.1-dev.2` < `0.0.1-dev.10` < `0.0.1`.

`ox --version` prints the version built into the binary. A release binary
reports the version CI resolved. A source build reports the version in
`Cargo.toml` and counts as a stable build.

### Update an existing installation

```sh
ox update --check
ox update
```

A build follows its own channel. A stable build looks at the latest stable
release, and a dev build looks at the dev pre-release.

| Command | Effect |
| --- | --- |
| `ox update --check` | Report whether a newer release exists. Installs nothing. |
| `ox update` | Install the newer release on this build's channel. |
| `ox update --dev` | Switch to the dev pre-release. |
| `ox update --stable` | Switch back to the latest stable release. |

`--check` combines with either channel flag. A channel switch installs the
other channel's current build even when its version number is lower, which is
how `ox update --stable` returns a dev build to stable. From a stable or source
build before the first stable release, `ox update` reports
`no stable ox release has been published yet` and points to `ox update --dev`.

A managed installation created with `install.sh --desktop` or `install.sh --host` defaults to **Automatic when idle**. In its paired web UI, open **Settings → Host updates** to select the release channel and update mode, schedule an update, or cancel a scheduled installation. OX Desktop has the same controls under **Settings → Updates & about**, and for a paired host under **Settings → Hosts**. On the server, `ox host update status` shows the current settings. For example, `ox host update dev` selects Dev and `ox host update manual` switches to manual updates. The host waits for active turns, approvals and remote terminal sessions before it switches its own process to the new release. New conversations do not wait: see [New conversations during an update](#new-conversations-during-an-update).

In Automatic mode, Desktop saves its text drafts and relaunches in the background after you switch away. An open local terminal, a pending send, or an unsent image delays the relaunch. Choosing Download only or Manual preserves that preference.

In Automatic mode a verified package starts a seven-day retirement deadline for the installed generation. The host reports the deadline in its update status. Later downloads can replace the staged package and inherit its deadline. After sleep or a reboot, the updater reads the same deadline from disk. At expiry it checks that the replacement can read the host's session ledger before starting a bounded restart. A failed check leaves the running host available and is reported in update status. Download only and Manual leave the timing to the operator. The explicit `ox host update now` action starts the bounded restart immediately. A turn still active after the 30-second grace period can be interrupted.

#### New conversations during an update

On a managed installation, a verified release does not wait for running work. When the host is busy, it starts the new release as a second session engine beside the running one, with the same host identity, settings, projects and paired devices:

- New conversations, and the first worker an outside agent such as `ox claude` starts, run on the new release at once. OpenCode projects stay on the running release until it retires, because OpenCode keeps one server per project and route. OpenCode workers and handoffs start there too. A conversation already on the new release that starts one gets an error asking to try again once the update completes.
- Running turns, their approvals, workers and terminals stay with the release that started them until they finish. OX records the owner of each conversation in the host's state, so a reconnecting client, a retried request, an answered approval, a handoff or a session move reaches that owner. A request whose outcome is unknown after a crash is reported as such, not sent again.
- Desktop and Mobile show the conversations of both releases in one list and keep their connection when either engine restarts. A client that only one release can talk to, such as a Desktop that has already updated, works with that release alone until the other retires.
- Once the previous release is idle, the host switches its own process to the new one in place. From then on the host serves new conversations itself, and the second engine only finishes its work. When both are idle, the second engine stops and the host restarts once more on its release, taking that engine's conversations into its own ledger, with their Oxa session files. Clients reconnect, as after any update, and one engine serves the host again. The second engine keeps serving instead while a worker it started runs on a linked host or while it keeps routines of its own. `ox host doctor` lists the reason.
- If an even newer release arrives meanwhile, an idle second engine moves to it. A busy one, with a running turn or an approval waiting for you, keeps new conversations on its release until it finishes, its deadline passes, or you choose **Install now** (`ox host update now`).
- Routines keep one schedule. The engine that runs the host's routine schedule starts each run, and agents on the second engine save and run routines in that schedule.

The seven-day deadline and the grace period above still apply, but only to work that is still running on a release that should retire. Past the deadline, or after **Install now**, the second engine's running turns get the same bound `ox host restart` gives (ten minutes) and are then reported as interrupted. `ox host update status` and **Settings → Host updates** say which release new conversations use and what the previous one is finishing. Download only and Manual still leave the timing to you. `ox host restart` lets the turns of both engines finish within its bound.

A release that changes the client protocol (`ox-host protocol-range`) cannot run beside the current one. The host then waits for idle as before. If the host has to switch to such a release, or back to one from before these updates, it first waits for the second engine to finish, then stops it. The release the host switches to takes that engine's conversations over when it starts. A release from before these updates leaves them on disk until a later release does.

If the host process stops unexpectedly, its second engine and their stock clients stop with it. Turns that were running show as interrupted. A Claude Code conversation stopped in its first turn, before Claude Code saved the prompt, cannot be resumed: it says its first turn was cut off, and your next message to it starts a new conversation, which Desktop and Mobile open. Its Claude Code journal, if it wrote one, is left as it is. When the restarted host runs the second engine's release or a newer one, it takes that engine's conversations over before it serves; otherwise it starts the second engine again. A second engine that stops on its own is started again, and connected clients see its conversations return.

On a desktop installation, both OX Desktop and the headless session host can download the full package in the background. They share a cache and check GitHub at most every six hours after an up-to-date response. Failed background checks retry after one hour. A manual check bypasses that delay. Choose **Settings → Updates & about → Manual** (**Check manually** for a DMG install), or set `OX_NO_BACKGROUND_UPDATE=1` in the process environment, to turn off automatic checks. Manual checks still work. To enable background downloads on a pre-updater installation, rerun the installer once. Use `--desktop` for the full suite or omit it for a standalone CLI.

OX checks the release archive against GitHub's SHA-256 digest, verifies the macOS signature where applicable, and checks the versions reported by all three executables. Choose **Restart to update** in Desktop, or run `ox update` in a terminal to apply a staged update even offline. A single package switch updates the CLI, desktop, host and phone interface. With **Restart to update**, a running host drains for up to ten minutes. For an update that waits as long as necessary, choose **Restart when idle** and keep Desktop open. You can keep starting work or cancel the scheduled restart while OX waits. Once every host-managed agent has finished its turn and pending sends, approvals and handoffs have cleared, OX reserves the idle host and restarts. Check its version with `ox host doctor`. If the package has already switched and the host restart fails, Desktop keeps **Retry restart** available until recovery finishes. Desktop resumes checking for subsequent releases after that restart.

Use `ox update --stage` to download without installing, `ox update --status --json` to inspect what is staged locally, and `ox update --apply` to apply it offline. An interactive `ox codex` or `ox claude` launch from an installer-managed CLI also checks in the background and announces a staged release on the next launch.

On a standalone CLI installation, `ox update` replaces the executable after verifying its size and SHA-256 digest. Restart existing `ox serve` processes or ox-launched sessions to use the new executable.

### Manual download

Every release on the [Releases page](https://github.com/oxstack/ox/releases)
carries these files for each platform, each with a matching `.sha256` file:

| File | Contents |
| --- | --- |
| `ox-<target>.tar.gz` | The `ox` binary. The name is the same in every release, which gives the fixed URLs above. |
| `ox-<version>-<target>.tar.gz` | The same archive under a versioned name. |
| `ox-<version>-<target>` | The bare binary that `ox update` downloads. |

To install without the script, set `target` from the table above and `base`
to the channel you want:

```sh
target='x86_64-unknown-linux-gnu'
base='https://github.com/oxstack/ox/releases/download/dev'
# For stable: base='https://github.com/oxstack/ox/releases/latest/download'
curl -fsSLO "$base/ox-$target.tar.gz"
curl -fsSLO "$base/ox-$target.tar.gz.sha256"
sha256sum -c "ox-$target.tar.gz.sha256" &&
  tar -xzf "ox-$target.tar.gz" &&
  mkdir -p "$HOME/.local/bin" &&
  install -m 755 ox "$HOME/.local/bin/ox"
```

On macOS, use `shasum -a 256 -c` in place of `sha256sum -c`. If `ox` is
missing on PATH, run `export PATH="$HOME/.local/bin:$PATH"` in Bash or Zsh and
add the same line to `~/.bashrc` or `~/.zshrc` for future terminals. Run
`ox --version`, then `ox setup`.

A scoped pull-request run keeps the Linux x86-64 CLI build as a workflow artifact. A pull request labelled `full-ci` builds all four targets. Sign in to GitHub to download one from the run page.
[GitHub Actions builds](https://github.com/oxstack/ox/actions/workflows/ci.yml)

### Build from source

Build from source if your Linux has an older glibc or uses musl, or if macOS
Gatekeeper blocks a downloaded binary. CI uses Rust 1.100.0.
[Apple’s Gatekeeper guidance](https://support.apple.com/en-us/102445)

```sh
cargo install --locked --git https://github.com/oxstack/ox
ox --version
```

From a checkout, run `cargo install --locked --path .` in its root. Cargo
installs into `${CARGO_HOME:-$HOME/.cargo}/bin` by default. Add that directory
to `PATH` if the shell cannot find `ox`. Install the stock `codex` or `claude`
CLI separately.

## Add a provider

The first time you run `ox`, `ox codex` or `ox claude` in a terminal with no
provider and no saved sign-in, ox opens this setup for you. As soon as an API
provider has a usable key it prints `Setup is complete. Starting Codex.` (or
`Starting Claude Code.`) and opens the client in the same command. If that
client is not installed yet, ox prints its install command and the command to
run afterwards. Choosing **Done** leaves without launching. A launch with extra
arguments, or one that is not on a terminal, never opens setup. It reports that
no provider is configured.

Run `ox setup` in a terminal, choose **Add an API key**, and pick the service that
issued it. For OpenCode Go, OpenRouter, Anthropic and OpenAI, ox fills in the URL
and API format. For Alibaba Cloud, paste the endpoint shown in your Model Studio
account or the one already working in Oxa. Paste your key at the hidden prompt.
If you already exported the provider’s variable, ox uses that value. The menu
returns so you can add more providers or enable Brave.

For **Other or self-hosted**, paste the API URL. A plain `/v1` URL defaults to
OpenAI Responses, and ox looks up `/v1/models` when you launch. Pasting a full
`/chat/completions`, `/messages`, or `/responses` URL selects its format and
removes the endpoint suffix before discovery. If the service cannot list models,
add a [static model entry](#model-names-and-discovery) with the exact model ID.

### Scripted or advanced setup

Choose the API format your **provider** expects, regardless of which CLI you use.
Use a model that supports streaming and tool calls for the coding workflows in the
[compatibility matrix](compatibility.md#verified-client-and-api-combinations).

| Provider API | `--wire` | ox adds this path to the base URL | Example base URL |
| --- | --- | --- | --- |
| OpenAI-compatible Responses | `responses` (default) | `/responses` | `https://openrouter.ai/api/v1` or `https://api.openai.com/v1` |
| Anthropic-compatible Messages | `anthropic_messages` | `/messages` | `https://api.anthropic.com/v1` |
| OpenAI-compatible Chat Completions | `chat_completions` | `/chat/completions` | `http://127.0.0.1:11434/v1` for a local OpenAI-compatible server |

Use the provider's base URL ending at the API prefix, commonly `/v1`. Export the key under
the variable name you pass to `--env-key`. For a loopback server that ignores bearer auth,
point `--env-key` to a variable holding a dummy value such as `local-only`. ox currently
requires a value to enable a route.

On the direct OpenAI endpoint, a key that passes `ox doctor --live` can still receive an
organization access error in Codex. If OpenAI says Codex API access is disabled for the
organization, ask the OpenAI API organization owner to check the setting for that key.
[Codex authentication](https://developers.openai.com/codex/auth)

The API credits benefit for eligible ChatGPT plans covers standard Responses API usage
in the linked API organization. It excludes Codex usage authenticated with API keys.
Use `ox login chatgpt` and `ox codex --chatgpt` to use your ChatGPT plan in Codex.
[OpenAI's API credit terms](https://developers.openai.com/api/docs/guides/chatgpt-api-credits#what-the-credits-cover)

For example, add Anthropic Messages using a current API version verified with Anthropic:

```sh
# Load ANTHROPIC_API_KEY in this shell first.
ox provider add anthropic \
  --base-url https://api.anthropic.com/v1 \
  --wire anthropic_messages \
  --anthropic-version 2026-10-21 \
  --env-key ANTHROPIC_API_KEY \
  --no-discovery --model claude-haiku-5-5
ox doctor
ox claude --model anthropic/claude-haiku-5-5
```

Use `--anthropic-version 2023-06-01` for an endpoint using the legacy Anthropic API. You can
give it a separate provider name such as `anthropic-legacy` to keep both routes. See the
[example with both API versions](../examples/claude-providers.toml).

`ox setup --help` lists all flags. `ox provider add` accepts the same prompts and flags
for adding more providers. Supplying a provider name and `--base-url` uses the flags
and defaults without prompting. Setup creates `codeox.toml` or appends a provider,
preserving existing settings. To change an existing entry, edit the file and relaunch.
For static models, setup prints their aliases and launch commands. `ox doctor --strict`
also treats warnings as errors.

### OpenCode Go and Alibaba Cloud

For OpenCode Go, load your Console API key as `OPENCODE_API_KEY`, then add a
model from your Go plan. This Chat Completions route works with both ox clients.
[OpenCode Go endpoints and session routing](https://opencode.ai/docs/console/harnesses/#base-urls)

```sh
ox provider add opencode-go \
  --base-url https://opencode.ai/inference/go/openai/v1 \
  --wire chat_completions --env-key OPENCODE_API_KEY \
  --no-discovery --model glm-5.3-flash
ox doctor --live --provider opencode-go
ox codex --model opencode-go/glm-5.3-flash
```

ox derives a stable OpenCode session identifier from the client session header
when one is available. Clients without a session header get a fresh identifier
per request.

Alibaba Cloud Model Studio uses region-, plan- and sometimes workspace-specific
URLs. Choose **Alibaba Cloud** in `ox setup` and paste the URL that matches
your API key. ox defaults to Chat Completions for an OpenAI-compatible base URL
and recognizes the Anthropic-compatible URL by its path. [Alibaba Cloud endpoints by region and plan](https://www.alibabacloud.com/help/en/model-studio/base-url)

For example, the Singapore **Token Plan** base URL worked with `qwen3.8-flash`
through both ox frontends. For scripted setup, load your OpenAI-compatible
base URL as `ALIBABA_BASE_URL` and its key as `ALIBABA_API_KEY`.

```sh
ox provider add alibaba \
  --base-url "$ALIBABA_BASE_URL" \
  --wire chat_completions --env-key ALIBABA_API_KEY \
  --no-discovery --model qwen3.8-flash
ox doctor --live --provider alibaba
ox claude --model alibaba/qwen3.8-flash
```

The international **Coding Plan** URL is a separate endpoint. It returned
HTTP 405 with a coding-agent restriction in a live relay check. If you see
this error, confirm the URL against the plan attached to your key.
[Alibaba Cloud Token Plan troubleshooting](https://www.alibabacloud.com/help/en/model-studio/token-plan-faq)

### Choose a Messages route for Claude Code

Choose a Messages endpoint to avoid translating Claude Code requests inside ox.
The provider determines which models, tools, and counting endpoints work on that route.
Keep the two protocols under separate provider names when you want both.

| Setup preset | Messages option |
| --- | --- |
| Anthropic | Already uses `https://api.anthropic.com/v1`. [Anthropic Messages](https://platform.claude.com/docs/en/api/messages) |
| OpenRouter | `https://openrouter.ai/api/v1`, with `wire_api = "anthropic_messages"`. ox uses bearer auth. [OpenRouter's Claude Code guide](https://openrouter.ai/docs/guides/coding-agents/claude-code-integration) |
| OpenCode Go | `https://opencode.ai/inference/go/anthropic/v1`, with `wire_api = "anthropic_messages"`. ox uses bearer auth and keeps its Go session routing. OpenCode may translate internally for some models. [Go endpoints](https://opencode.ai/docs/console/harnesses/#base-urls) |
| Alibaba Cloud | Paste your account's URL ending in `/apps/anthropic`. ox adds the API version path and discovers models through the OpenAI-compatible catalog on the same host. The model still has to be available on the Messages route. [Model Studio Messages](https://www.alibabacloud.com/help/en/model-studio/anthropic-api-messages) |
| OpenAI | Use Responses. ox translates the request and uses `/responses/input_tokens` for a provider-backed count. [OpenAI token counting](https://developers.openai.com/api/docs/guides/token-counting) |

For Alibaba, select **Alibaba Cloud** again and paste the second URL. When you
already use the Chat Completions route, setup adds `alibaba-messages` alongside
it. Paste your key for the Messages route. A previously configured Messages
route with `discovery = false` can use the companion catalog by turning discovery on.

For a custom provider, choose **Other or self-hosted**. A single endpoint works
with both clients through ox translation. To add another API format, answer yes
at **Add another API endpoint for this provider** and paste its full inference URL
ending in `/messages`, `/responses` or `/chat/completions`. Each route gets a model
alias prefix you can select in either client. If you add routes manually and
both use the same vendor key, give each route a distinct `env_key` reference.
This lets ox keep any saved key scoped to that route's base URL. For example,
with `OPENCODE_MESSAGES_API_KEY` available in your shell:

```sh
ox provider add opencode-go-messages \
  --base-url https://opencode.ai/inference/go/anthropic/v1 \
  --models-url https://opencode.ai/inference/go/v1/models \
  --wire anthropic_messages --env-key OPENCODE_MESSAGES_API_KEY
```

### Check the live connection

```sh
ox doctor --live --provider openrouter
```

This sends one small prompt to the first static model and checks for streamed text.
It can incur API charges. With discovery-only providers or to test another model,
add `--model <upstream-model-id>` using the provider's model ID. The probe uses the
provider's endpoint and credentials. Tool calling, Brave search and a Desktop
client session are separate checks. Plain `ox doctor` stays offline.

### Check and repair a setup

```sh
ox doctor
ox doctor --fix
```

`ox doctor` reads your setup offline and prints one line per fact, grouped
under `setup`, `clients`, `saved keys`, one `provider <name>` heading per
provider, and `config.toml`. Each line starts with a mark:

| Mark | Meaning |
| --- | --- |
| `✓` | Checked and fine |
| `·` | Information |
| `!` | Warning. `ox doctor --strict` exits non-zero for these too. |
| `✗` | Error. The launch would fail. |

The report ends with a `summary:` line and a `next:` line. `next:` is the one
command to run: the fix for the first error, or the launch command when
everything is fine. The exit status is 0 when healthy, 1 when problems were
found, and 2 for a usage error. Colour is used only on a terminal, and
`NO_COLOR` and `TERM=dumb` turn it off. Key values are never printed.

The `clients` group shows where `codex` and `claude` were found on `PATH`. A
missing client is information, with the install command for your platform,
because a host that only runs `ox serve` needs neither.

A plain `ox doctor` never changes a file. `ox doctor --fix` first repairs what
ox can safely repair, lists each repair under `repairs`, then runs the check:

| Situation | What `ox doctor --fix` does |
| --- | --- |
| `codeox.toml` is not valid TOML, or has no provider | Moves it to `codeox.toml.broken-<time>`. Saved keys are kept. Run `ox setup` to add your providers again. |
| `ox-api-keys.json` cannot be parsed | Moves it to `ox-api-keys.json.broken-<time>`. Paste your keys again in `ox setup`. |
| `ox-favorites.json` cannot be parsed | Moves it to `ox-favorites.json.broken-<time>`. Star your models again in the picker. |
| Temporary files left by an interrupted save | Removes them once they are at least 10 minutes old. |

`<time>` is the Unix time of the repair. Unreadable files are renamed, never
deleted, so every repair can be undone by renaming the file back. Running
`--fix` again prints `nothing needed repair`. A provider entry that parses but
is wrong, such as an invalid `wire_api` or URL, is reported and left alone, and
so is a `codeox.toml` that is a symbolic link.

Two situations are handled at launch, without the doctor:

- **A provider is configured but no key is usable.** A plain `ox codex` or
  `ox claude` on a terminal, with no saved sign-in for that client, says
  `<Provider> has no API key yet.` and asks for the key at the hidden prompt.
  It saves the key and continues the launch. Press Enter to skip.
- **The saved-key file became readable by other users.** See
  [where settings and keys live](#where-settings-and-keys-live).

Errors from ox share one shape: the problem on the first line, then optional
`why:` and `file:` lines, then a `fix:` line with a command you can copy.

```text
ox: could not find `codex` on PATH
  why: ox starts the stock Codex CLI and does not bundle it
  fix: npm install -g @openai/codex
```

On macOS the `fix:` line is `brew install --cask codex`. A mistyped ox command,
help topic, `--provider` name or `--model` provider prefix gets the corrected
command on its `fix:` line. Stock Codex subcommands such as `ox exec` and
`ox resume`, options, and prompts of more than one word still go to Codex
unchanged. A single word that is close to an ox command is treated as a typo.
To send it to Codex, run `ox codex <word>`.

### Where settings and keys live

Both clients read `codeox.toml` under `$CODEX_HOME`, which defaults to `~/.codex`. For
Claude Code, that is still the provider registry location. Claude Code's own settings and
session storage use its normal directory. `ox doctor` prints the registry directory.

In `codeox.toml`, `env_key` is the **name** of an environment variable. A key
pasted at the hidden prompt lives in `$CODEX_HOME/ox-api-keys.json` as plaintext
with owner-only permissions (mode 0600). ox uses it only for the configured
destination and keeps it out of the launched client environment. Protect this
file like other credentials and keep it out of version control.
If the file's permissions are loosened, for example by a restored backup or
synced dotfiles, ox sets them back to 0600 the next time it reads the file and
prints one line saying so. A key file owned by another user is refused.

An exported variable takes priority over a saved key. To rotate a saved key,
choose its provider again in `ox setup`, paste the replacement, and restart ox.
If the variable is exported, unset it in that shell before choosing the provider
again. To rotate an environment-managed key, load the new value and restart ox.

Use HTTPS for remote providers and HTTP only for loopback. URLs cannot contain embedded
credentials. `base_url` accepts neither a query string nor a fragment. `models_url` must
share the base URL's origin. `CODEOX_TOKEN` is reserved for the relay's local token.

### Model names and discovery

A model alias defaults to `<provider>/<upstream-model-id>`. For example, provider
`openrouter` with upstream model ID `openai/gpt-5.4-mini` uses
`openrouter/openai/gpt-5.4-mini` in either client.

By default, ox requests `<base_url>/models` once at launch. If that provider does not list
models in the expected shape, the picker may omit them. Set `discovery = false` and add
static entries to make launch independent of that endpoint. Static entries also override
catalog metadata when discovery is enabled.

```toml
[providers.openrouter]
base_url = "https://openrouter.ai/api/v1"
wire_api = "responses"
env_key = "OPENROUTER_API_KEY"
discovery = false

[[providers.openrouter.models]]
id = "openai/gpt-5.4-mini"
# name = "GPT-5.4 mini"                  # optional display label
# alias = "openrouter/mini"              # optional stable alias
# context_window = 200000                # set to the provider model's actual limit
# input_modalities = ["text"]            # declare supported modalities
# reasoning_efforts = ["low", "medium"]  # declare supported effort values
# default_reasoning_effort = "medium"    # effort Codex starts from
# reasoning_mandatory = true             # never send effort "none"
```

### OpenRouter

OpenRouter discovers models from `<base_url>/models/user` with your key. Unlike the
public `/models` list, that endpoint applies workspace, member and API-key guardrails
(model and provider allowlists, privacy settings, Managed Machines model lists) and,
for a regional host, in-region eligibility. OX asks for `output_modalities=text` and
the harness matching the client being launched (`client=codex` or `client=claude_code`),
so Codex and Claude Code are each offered only the models they may call. `ox serve`,
the OX Desktop model list and ox workers serve both clients, so they omit `client` and
list every model the key may use; OpenRouter still enforces harness rules on each
request. A 401 means
the key is unusable; a 403 means a guardrail or data-region policy rejected the host.

`eu.openrouter.ai` and `us.openrouter.ai` keep prompts and completions in-region.
They require a Business or Enterprise plan, routing is chosen per request by
hostname, and it fails closed: if no in-region endpoint can serve a model, the
request errors instead of leaving the region. Set the regional host as `base_url`
to use it. The model picker labels the route (`global`, `EU in-region`,
`US in-region`) and appends `· EU` or `· US` to regional model names.

OX reads OpenRouter's per-model metadata: reasoning efforts and default, input
modalities, output ceiling, tool support, and the API paths a model serves. Models
that cannot call tools, or that do not serve the configured API (for example the
`:batch` variants on `/responses`), are not offered. A model marked
`reasoning.mandatory` never receives `effort: "none"`; OX uses its default effort
or omits the reasoning block.

Request extensions are available per provider:

```toml
[providers.openrouter.provider]
sort = "throughput"      # price, throughput or latency
allow_fallbacks = true
data_collection = "deny" # allow or deny
zdr = true
require_parameters = true
only = ["anthropic"]
# order = ["anthropic", "openai"]
# ignore = ["some-provider"]
# max_price = { prompt = 1.5, completion = 8 }
```

These are the documented OpenRouter routing preferences; an unknown key or a wrong
type stops the launch instead of being ignored. When the relay works around a provider
quirk (for example removing a field the provider rejects), it prints one line that
says what it changed and the configuration that makes it unnecessary. OX never edits
`codeox.toml` or your keys on its own. A 403 from the global host prints how to point
the provider at `eu.openrouter.ai` or `us.openrouter.ai` if the key is limited to a
data region; OX does not try other hosts with your key. On the Responses and Chat wires OX
also adds a top-level `cache_control` hint, a hashed `session_id` from the client
session (openrouter sticky routing keeps each conversation on one backend), and the
optional `HTTP-Referer`/`X-OpenRouter-Title` attribution headers. The Responses API
is stateless, so OX sends `store: false` and drops a null `previous_response_id`. A
non-null `previous_response_id` is kept: it is the only link to earlier turns, so
OpenRouter's rejection reaches the client, which then resends the full history,
instead of OX answering from incomplete context.

Use lowercase ASCII letters, digits, `_`, and `-` for provider names, starting with a
letter or digit. Keep aliases unique. A provider-qualified alias cannot use another
configured provider's prefix. Keep your alias stable for resume. A known provider prefix
can route to an upstream model ID even when discovery omits it, but the model must exist
for that provider. A bare model ID is accepted only if routing can resolve it unambiguously.

`--model` is checked before the client starts. A provider prefix that matches
no configured provider stops the launch, with the closest provider name on the
error's `fix:` line. A model ID that is missing from a known provider's list
only prints a note with the closest match, and the launch continues as
requested. A value without a `/` is passed on unchecked.

If Codex shows a stale picker, check for `model_catalog_json` in
`$CODEX_HOME/ox-clients/codex/config.toml`. It takes precedence over the live
catalog and may have been copied from your native settings on first launch.
Pass an explicit alias if the relay profile already has a different default model.

Run `ox codex` or `ox claude` with no client arguments from a terminal to choose
from the same list of configured and discovered aliases with usable keys.
Type a model or provider name to filter immediately. Use the arrow keys to move,
**Tab** to toggle a star and move to the next match, and **Enter** to launch.
Use **Alt+↑/↓** on a star to reorder it, **Ctrl+F** to show only stars, and
**Ctrl+U** to clear the search. **Esc** closes the picker and keeps your changes.

Stars are saved in order by model alias in `$CODEX_HOME/ox-favorites.json`.
In API-backed launches, Codex sorts its `/model` catalog with stars first.
Claude Code shows the ordered lineup from ox in `/model` with the Default and
current model entries supplied by Claude Code. Managed settings or a
`modelPicker` explicitly passed to `ox claude --settings` can supply a different
lineup. The ox launch picker still shows the full available catalog by default.
Pass `--model <alias>` to launch directly.
[Claude Code model picker settings](https://code.claude.com/docs/en/settings-reference#modelpicker)

With no starred lineup, `ox claude` enables gateway model discovery for its
Claude Code process. Open `/model` to see eligible Claude aliases from the
configured providers. To opt out of discovery for a launch, run:

```sh
CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=0 ox claude
```

If you launch `claude` directly against a shared `ox serve` daemon, set
`CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` in the client's environment.

ox lists configured aliases in `GET /v1/models`. Claude Code adds discovered aliases
whose IDs contain `claude` or `anthropic`. Managed picker settings can further limit
the list. For any configured alias, including a GPT or DeepSeek alias, launch with
`ox claude --model <provider/model-id>`. Use qualified aliases because the client
expands built-in names like `sonnet`. [Claude Code model discovery](https://code.claude.com/docs/en/llm-gateway-protocol#model-discovery)

#### Context limits

ox reads advertised context limits from model discovery and uses a static
`context_window` entry when you provide one. Codex receives the limit in its
model catalog. For a custom model ID in `ox claude`, ox gives Claude Code the
starting model’s limit through `CLAUDE_CODE_MAX_CONTEXT_TOKENS`. A value you set
in your shell or Claude settings can override that. If discovery omits the limit,
set `context_window` on the model entry. For Alibaba Cloud's
`deepseek-v4.1-flash-1017`, ox uses the published 1,000,000-token limit when
the catalog omits it.
[Alibaba Cloud model announcement](https://www.alibabacloud.com/notice/detail?_p_lc=1&id=2225)

Claude Code reads the limit for the whole process. Relaunch through ox when
changing to a custom model with a different limit. Claude Code can keep its
built-in limit for IDs it recognizes as Claude models. Clients that connect
directly to `ox serve` can read known limits as `max_input_tokens` from
`/v1/models`. Claude Code's gateway discovery currently reads the names and
descriptions from that list, so direct connections need their own context setting.
[Claude Code context settings](https://code.claude.com/docs/en/model-config#correct-the-window-for-a-gateway-or-custom-model-id)

When multiple providers serve the same model, choose the provider-qualified alias
to control which provider receives the request. ox routes each alias to a single
upstream. Price-based routing and cross-provider failover are currently unavailable.

### Protocol-specific options

For Codex on an Anthropic route, `anthropic_thinking` defaults to `off`. For a model that
supports it, select `adaptive` or set `manual` with an `anthropic_thinking_budget_tokens` lower
than `max_output_tokens`. The default output limit for a translated Anthropic request is 8192.
`output_config_effort = true` enables explicit effort forwarding where the provider accepts it.
Both clients omit sampling parameters on Anthropic API `2026-10-21` and later. Codex's
Anthropic adapter also omits them when thinking is enabled. [Anthropic API migration guide](https://platform.claude.com/docs/en/api/migration-2026-10-21)

For Chat Completions, try `max_tokens_field = "max_completion_tokens"` if the provider
expects that field. The default is `max_tokens`. `chat_reasoning_effort = "forward"`
opts in to forwarding effort. `developer_role` defaults to `system` and can be set to
`developer`. Set `include_stream_usage = false` if the provider rejects that stream option.
Check the provider documentation before changing these settings.

## Web search with Brave

After adding an API provider, choose **Enable Brave web search** in `ox setup`,
then choose **Done**. Load `BRAVE_SEARCH_API_KEY` into your shell and restart ox.
The equivalent manual configuration is a top-level table in the same `codeox.toml`.
Remove the table or set `enabled = false` to stop using Brave.

```toml
[search]
env_key = "BRAVE_SEARCH_API_KEY"
max_results = 8
timeout_seconds = 30
```

Ask for a web search and source links. ox sends the query and applicable filters to Brave.
Citations returned to the model become part of that provider's conversation. The Brave key
stays in ox. LLM Context is used when the plan supports it. An entitlement error switches
that client to Brave Web Search for the rest of the launch and prints a notice to stderr.

- **Codex** uses the live standalone search tool. An explicit `disabled`, `cached`, or
  `indexed` policy in a launch flag, the selected profile, or the top level of
  `config.toml` takes precedence. `ox doctor` checks the configured default profile and
  top-level settings. For live search on one launch, use
  `ox codex -c 'web_search="live"' --model <alias>`. Without Brave, hosted search
  is vendor-dependent on Responses-only setups. With any translated vendor and no explicit
  search policy, ox disables hosted search for the launch.
- **Claude Code** uses its existing `WebSearch` tool and permission rules. Its separate
  `WebFetch` tool fetches URLs under Claude Code's network and permission settings. Without
  Brave, Anthropic can still run provider-side search when its endpoint supports it. For a
  translated route without Brave, add `"WebSearch"` to Claude Code's
  `permissions.deny` list to hide the unsupported tool:

```json
{
  "permissions": { "deny": ["WebSearch"] }
}
```

See [search limits](compatibility.md#search-and-fetch) for filters and supported operations.

## Claude Code Auto mode

Add Anthropic in `ox setup`, then run `ox doctor` to check that your key is
available. Start a session on a model your Anthropic account can use:

```sh
ox claude --model anthropic/claude-sonnet-5 --permission-mode auto
```

On eligible native Anthropic routes, ox forwards the beta header, `safeguards`,
streamed `safeguard_results`, and tool-use IDs. Check the **Auto mode server** row
in Claude Code's `/status` to see whether server review is active.
[Claude Code classifier billing](https://code.claude.com/docs/en/auto-mode-classifier-billing#make-the-session-eligible)

When a session starts outside the direct Anthropic API, ox defaults
`CLAUDE_CODE_AUTO_MODE_SERVER` to `0`. Claude Code handles the review through
separate classifier requests, which can count toward API usage. To use a configured
Anthropic model for those requests, add `--client-classifier auto`:

```sh
ox claude --model openrouter/openai/gpt-5.4-mini --permission-mode auto \
  --client-classifier auto
```

ox looks for Sonnet 5, then Sonnet 4.6, in the catalog of configured direct
Anthropic routes with credentials. If neither is available, Claude Code chooses
its own classifier. You can also select a specific Anthropic Messages alias, such
as `--client-classifier anthropic/claude-sonnet-4-6`. That route receives the
action context needed for review. Model selection for classifier requests
requires Claude Code 2.1.302 or later. Claude Code can deny checked actions if
the classifier is unavailable. The server setting applies for the launch.
Start a new session on an eligible direct Anthropic route to use its server checks.
If another endpoint supports Anthropic server checks, set
`CLAUDE_CODE_AUTO_MODE_SERVER` to `1` for that launch.
[Claude Code classifier model selection](https://code.claude.com/docs/en/permission-modes#choose-the-classifier-model)

The [CLI settings example](../examples/claude-code-auto.settings.json) keeps
Claude Code's default classifier and asks before `WebFetch`.

### Fine-grained tool streaming

For a native Anthropic endpoint that supports fine-grained tool streaming, opt in
when starting Claude Code through ox:

```sh
CLAUDE_CODE_ENABLE_FINE_GRAINED_TOOL_STREAMING=1 \
  ox claude --model anthropic/claude-sonnet-5
```

Claude Code leaves this off by default on custom gateways. Enabling it lets a
compatible provider send tool arguments as they are generated. It applies to
tool arguments and leaves answer text generation and Auto mode review timing
to their respective upstream requests. To time provider inference on its own,
run `ox doctor --live --provider anthropic --model claude-sonnet-5`. It reports
time to the first stream event and first visible text.
[Claude Code feature pass-through](https://code.claude.com/docs/en/llm-gateway-protocol#feature-pass-through)

For Desktop, configure a stable [ox gateway](shared-gateway.md#claude-desktop-on-3p)
and adapt the [Desktop web-tools overlay](../examples/claude-desktop-web-tools.json).

## Sessions and sign-in

Use `ox setup` to add API providers, enable Brave or open either stock client's
sign-in. The menu returns after each action. Select **Done** when finished. Plain `ox codex`
and `ox claude` show that client's subscription at the top of the picker
when signed in, alongside the API models. Choosing the subscription opens a native session
with its own `/model` list. With no API providers, ox can start the signed-in
stock client directly. Bare `ox` defaults to Codex. Choose Claude Code in
setup or run `ox claude` to open a Claude session. With no API provider, `ox doctor` checks for
saved accounts without launching either client. Each client validates its own
credentials when you open a subscription session. If Codex uses its keyring,
ox reports the configured store and leaves the account check to Codex.
New sessions in OX Desktop and on the phone start the way the stock client
starts in your terminal: Claude Code in its own default mode (Auto when your
account uses it) and Codex with the access settings in your Codex
configuration. To start every new session in a fixed mode instead, choose one
under Settings › Accounts › Agents › **New Claude sessions** or **New Codex
sessions**. A mode you pick in the composer still applies to that session.
A session started with **Continue in…** and no chosen mode uses the same setting.
`ox help subscriptions` lists the sign-in commands. `ox help settings` maps
providers, accounts and remote access to their labels in OX Desktop and on the
phone, and names the files and checks behind them.

| Launch | Where the client saves its settings and history |
| --- | --- |
| `codex`, `claude`, or a subscription selected in ox | Your usual client profile |
| `ox codex` with an API model | `$CODEX_HOME/ox-clients/codex` |
| `ox claude` with an API model | `$CODEX_HOME/ox-clients/claude` |

`$CODEX_HOME` defaults to `~/.codex`. The first API-backed launch seeds the
new profile with user settings. Login files and old sessions stay with your
usual client. Change API-session defaults, including `/model` preferences and
user-level MCP registrations, in the relay profile. ox keeps Codex’s SQLite
state and logs in that profile by default. Project and managed settings still apply.
Signing in or changing preferences after choosing a **subscription** in ox uses
the same profile as the plain command.

Claude subscription launches preserve an unset `CLAUDE_CONFIG_DIR`, so stock
Claude uses its default account and credential store on macOS and Linux. If you
explicitly set `CLAUDE_CONFIG_DIR`, OX uses that custom profile for both sign-in
and subscription sessions. Setting it to `~/.claude` is not equivalent to leaving
it unset: stock Claude can select different account state and credentials.

If an older ox launch left its alias selected as the native default, open plain
`codex` or `claude`, use `/model` to choose a model from that client's subscription,
and start a new session.

- **ChatGPT plan in Codex.** Run `ox login chatgpt` if you need to sign in.
  Codex manages its normal credentials. `ox login chatgpt status` reports a
  saved sign-in or configured keyring. Native Codex sign-in works without registering
  ox as a third-party integration. Use `ox codex --chatgpt` for that account or
  `ox codex` for API-backed sessions. In the project, use `ox codex resume` to pick
  a thread from the relay profile. Use a fresh thread and a reviewed summary to move between
  native ChatGPT and API-backed sessions. [Codex authentication](https://developers.openai.com/codex/auth)
- **Codex vendor switches** use the full alias in `/model` between completed turns.
  The new provider receives the portable conversation and tool history. ox keeps opaque
  provider continuation data scoped to its original route. Switch only when you intend
  to send the thread context to the new provider.
- **Claude subscription in Claude Code.** Run `ox login claude` to open Claude Code's
  sign-in, then `ox claude --native` to launch with its own settings. With a saved Claude sign-in and no OX API provider, stock arguments also work directly, for example `ox claude --model sonnet -p "Review this plan"`. Use a Claude
  environment free of gateway and API overrides for subscription sessions.
  [Claude Code authentication](https://code.claude.com/docs/en/authentication)
- **Claude Code relay sessions** use the relay profile's project history. From the same project use
  `ox claude --resume <session-id> --model <original-alias>`. Start a fresh session
  when changing model or vendor so signed thinking stays with its original route.

The shared gateway authenticates upstream with provider API keys. To spend
included API credits through it, claim them and configure an API key from the
linked OpenAI organization or Claude Console organization. Native subscription
sign-ins stay with Codex and Claude Code. Running an agent runtime on the server
would run the agent and its tools on that host, while the ox gateway serves
model calls for clients that keep their own tools and sessions.
[ChatGPT API credits](https://developers.openai.com/api/docs/guides/chatgpt-api-credits) ·
[Claude Platform credits](https://platform.claude.com/docs/en/about-claude/api-credits-for-subscribers)

OpenAI provides a separate OAuth flow for eligible ChatGPT plan requests from
open-source and locally hosted apps. ox has no integration with that flow today.
Anthropic permits users to sign in to hosted stock Claude Code for their own
sessions and restricts third-party services that route requests through those
subscription credentials, including services built with the Agent SDK.
[Sign in with ChatGPT for open-source apps](https://developers.openai.com/siwc/token-sharing-open-source) ·
[Claude credential rules](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)

### Subscription main session with API workers

1. Add an API provider in `ox setup` and check it with `ox doctor`.
2. Run `ox codex` or `ox claude` and choose the subscription row. You can
   also run `ox codex --chatgpt` or `ox claude --native`.
3. Ask **“List my API models and subscription routes.”** ox lists API models
   with their provider and your stars first. It includes the saved ChatGPT and
   Claude subscription routes it detects. Use the full alias in a request such as **“Start a
   Codex goal worker on `opencode-go/glm-5.3` to fix the failing tests in this
   project. Let it edit files. Give me the job ID.”** Substitute your chosen alias.

The `ox_workers` MCP server is available only for that launch. It uses an authenticated loopback
connection and needs no `ox serve` process or saved MCP entry. Plain `codex`
and `claude` keep their existing MCP setup. If the tools are missing, check
`/mcp` in the subscription session and check any managed MCP policy.
Approve the tool call when your client prompts.

| Ask for | What starts |
| --- | --- |
| Codex session on an API model | Stock Codex in the project with the selected ox alias |
| Codex session or goal on your ChatGPT subscription | Stock Codex using the selected host’s ChatGPT sign-in. Omit the API alias. |
| Codex goal on an API model | A stock Codex app-server thread with Goal mode |
| Claude Code session or workflow on an API model | Stock Claude Code in the project with the selected ox alias |
| Claude Code session or workflow on your subscription | Stock Claude Code on the host's saved Claude account. Ask for a subscription worker and omit the API alias. |
| Antigravity session or goal on your Google account | Stock `agy acp` on the host's signed-in Google account, optionally pinned to an account model via `subscription_model`. |

The main agent treats these as choices, not commands. A review it suggests is
an offer. A question about how to get one asks for an explanation. A second
opinion starts one read-only review on your established reviewer or
subscription preference and says which it used; if the billing route is
ambiguous and changes who pays, it asks one short billing question first.

| You say | What the agent does |
| --- | --- |
| “What do you think?” or “Review your plan.” | Answers with its own assessment; starts nothing. |
| “I'm worried we missed something.” | Addresses the concern and may offer one concrete review, naming the model and who pays. |
| “Get a second opinion.” | Starts one read-only independent review on your established reviewer or subscription route. |
| “Have Fable 5.2 check this on my subscription.” | Starts a review on your Claude subscription and reports the model the runtime confirms. If the build cannot pin that exact model, it says so before starting. |
| “How would I get another model to review this?” | Explains the route; starts nothing. |

`start_ox_worker` returns a job ID. Ask for status or the result with
`ox_worker_status`, or ask to stop it with `cancel_ox_worker`. Jobs run between
tool calls. Workers have no time or count limit by default; set `OX_WORKER_MAX_MINUTES` or
`OX_WORKER_MAX_PER_PARENT` (positive; unset or 0 means no limit) to add one, or a project's
worker rules (see [Set worker rules for a project](#set-worker-rules-for-a-project)). Without a running OX session host
they stop when the parent ox launch exits. When the session host is running
(OX Desktop or `ox host install`), it owns the worker as an ordinary session:
the worker keeps running after you close the terminal, its approvals reach
your desktop and paired phone, and a resumed parent can still read its status.
The parent agent can answer its workers' questions with `answer_ox_worker`. It
can also approve their actions when its own mode runs without asking you (Auto,
Auto-review or YOLO). Read-worker approvals go to you by default. A project can
opt in to letting a local YOLO parent answer a read worker's native one-time
command requests. Explicit YOLO requests use a stored grant or go to the operator. A parent in a mode
that asks you before acting can answer questions but not approvals, so those
come to you. The host sends open requests and worker results to the parent,
including when the worker runs on another host. Codex, Claude Code, Antigravity
and Oxa can receive these updates during a turn. Stock OpenCode receives them
when idle. If the parent is idle, the message starts a turn once the composer
is free. OX skips queued questions the worker has stopped asking.
For a request the parent may answer, your alert waits 90 seconds and is
dropped if the parent answers first. To answer every worker request yourself, choose **I answer**
under Worker requests: in OX Desktop at Settings › Accounts › Agents, on the
phone at Settings › Agents & sessions › Per agent. The setting belongs to
the host and a project's `approvals` rule overrides it. A read-only Claude worker
that finishes its plan reports back without waiting for anyone.
The status includes the stock client's session ID when available.
Work already written to the project stays there if you cancel.
To keep a finished worker's status and final answer available after its
process has been reaped or the host restarts, the session host keeps a small
copy of that final answer (at most 24 KiB, never the transcript) in its
ledger under the host state directory. The full history stays in the stock
client's own session files.

`ox claude` gives each new session an ID before the first turn by passing
`--session-id` to Claude Code, unless you chose a session yourself with
`--resume`, `--continue`, `--session-id`, `--fork-session` or `--from-pr`,
turned off saving with `--no-session-persistence`, or ran a subcommand such
as `mcp` or `update`. After you close the terminal, `ox claude --resume <that
id>` lets the main agent read and steer the workers it started. The ID is the
one Claude Code shows for the session. `ox codex resume <id>` does the same
for Codex. Only the launch that started a worker, or a later resume of its
session, controls it; another `ox` in the same project does not. Otherwise
use OX Desktop or a paired phone.

For a host-owned worker, `ox_worker_status` lists pending requests, where to answer and whether the parent may answer each one. Secret questions, lasting permission grants and YOLO acceptance go to the operator. To keep terminal workers
inside the launch, with approvals denied as before, add this to `codeox.toml`:

```toml
[workers]
host = "never"   # default "auto": use the session host when one is running
```

When you switch a session to YOLO in OX Desktop or on the phone, you can
also allow YOLO for its workers and handoffs. That grant covers the session's
descendants until you revoke it; running children keep their mode. To turn
the grant on by default for every session of a project, list the project:

```toml
[workers]
yolo_grant_projects = ["/home/me/src/app"]   # absolute project directories
```

There is no global switch. Only list projects whose agents you would let run
without permission prompts. Their YOLO workers and handoffs then start without
asking, and the session ledger records the project grant as what allowed them.

For a hosted parent session, agent-launched workers inherit the parent’s verified
permission mode, mapped to the worker's runtime (Codex Read only ↔ Claude Plan ↔
Antigravity Plan, Workspace ↔ Accept edits, Auto-review ↔ Auto, YOLO ↔ bypass permissions).
The main agent can lower it with `start_ox_worker`'s `permission_mode`
(`read`, `write`, `classifier` or `yolo`) and can never raise it. A worker that inherits an active YOLO or bypass parent starts without a second confirmation. Explicit YOLO requests use a stored grant or ask on OX Desktop or a paired phone. Without a host, workers start with read access, and write access
when you tell the main agent a worker may edit files. Claude read workers use
Plan mode with the host and `dontAsk` with only read tools in a standalone
launch. Classifier and YOLO require the session host. A terminal parent using a running host defaults to read and may request up to the **Terminal worker permission ceiling** in Desktop settings (write by default).

Write workers can edit files and run shell commands. Codex uses its Workspace
sandbox. For Claude Code, OX pre-approves Bash and enables Claude Code’s own
sandbox. The sandbox can restrict filesystem and network access. It is built
in on macOS and needs `bwrap` and `socat` on Linux. If those dependencies are
missing, OX shows a warning and Claude Code can run Bash unsandboxed with the
worker’s OS permissions. Codex read workers use the Read only sandbox.

Give concurrent writers separate working directories. Pass `checkout` to `start_ox_worker` for an existing directory. With a bounded parent, the resolved path must be inside its workspace. The main session and its built-in subagents use your subscription.
A worker can use a configured API model or the target host’s subscription.
Choose **ChatGPT subscription** for Codex, **Claude subscription** for Claude Code, or **Antigravity** for the host’s Google account.

For a quick one-turn review from the host’s Google account, follow the [Antigravity design review guide](#ask-antigravity-for-a-design-review). For multi-step coding, tests, or goal work on your Google account, start an Antigravity worker with `start_ox_worker` (`runtime: "antigravity"`, `mode: "session"` or `"goal"`, and optional `subscription_model` from `antigravity_models`).

For a second opinion on a piece of text using an API alias, ask for `delegate_to_ox_model`.
That tool makes one model request with a 90-second timeout. For development,
tests, and other multi-step tasks, ask for a background worker.

In the client, `/model` shows the subscription's account-specific model choices.
The worker catalog reports the detected subscription routes alongside the API
models. In the worker sheet, a subscription route shows the host’s last reported
limits and reset times when its native client has supplied them.
[Codex subagent settings](https://learn.chatgpt.com/docs/agent-configuration/subagents) ·
[Claude Code subagent model selection](https://code.claude.com/docs/en/sub-agents#choose-a-model)

Goal and Workflow modes need support from the installed client and selected
model. If a mode fails, check the job status. You can also run it directly in
`ox codex --model <alias>` or `ox claude --model <alias>`.
[Codex Goal mode](https://learn.chatgpt.com/docs/long-running-work) ·
[Claude Code workflows](https://code.claude.com/docs/en/workflows)

### Remember project preferences

Open **Settings → Memory** or search for **Open OX Memory** in the desktop command palette.
Save a project preference, find a saved note, or edit, pin, and forget existing entries.
Pinning makes an entry eligible for the budgeted memory brief on a new session.
In Codex, Claude Code and hosted Antigravity sessions, OX asks the agent to recall relevant context and save durable things it learns during work. A preference you use across projects belongs in global memory, a repository convention in project memory, and a machine-specific fact in host memory. Checkouts with the same Git origin share their project identity. Outside a Git repository, the session directory identifies the project. When a thread uses a different checkout, its agent can pass the checkout path as `project_dir` to save or recall repository memory.

Learning starts with new work. OX does not import old chats or the clients' own memory files. To have agents save only on request, set `OX_MEMORY_AUTO_LEARN=0` in the environment of the OX launcher or host and start a new session. Existing entries remain available for recall.

In a paired phone conversation, open the session menu and choose **OX Memory**.
It shows shareable memories for that project and host, and can save a project preference.
Local-only entries can be managed on the host desktop.
A worker's launch brief and the separate host memory sync grant are independent.

A new phone conversation started without choosing a project uses a scratch directory under `~/ox-threads`. Its first-turn brief uses that directory's project scope. To use an existing repository's project memories, start the conversation in that project. For a fact that should follow new conversations on the same host, save it as a pinned host memory. For example, run `ox memory add "Use build-mac for iOS builds" --scope host --kind fact --pin` on the conversation's host. Use `--scope global` for preferences that apply across projects and hosts.

### Message another hosted session

Use `list_ox_sessions` from a Codex or Claude Code session hosted by OX to find
live peers, including workers, on the same host. The list shows the runtime,
model, checkout, title, and whether each session is busy. Send with
`message_ox_session`, using a full thread ID or a unique prefix. The message
names the sender's thread so the recipient can reply with the same tool.

During a rolling update these tools reach sessions on both releases when both
engines support cross-release messaging. A prefix must identify one live
session across the two engines. With an older engine the tools see only
sessions on their own release. You can still use `ox send` from a terminal
to reach the other release.

The host queues messages until the recipient can start a turn and wakes an
idle recipient. Messages carry peer information and the recipient continues
with its own permission mode. Desktop and phone views show the delivered
message under its sender's label and keep recent outgoing messages visible in
the sender's conversation.

From a local terminal, use the thread IDs shown by `ox ps`:

```sh
ox send <thread-id-or-prefix> "Can you confirm the checkout is ready?"
```

The host defaults to 8 KiB per message, four messages per pair per minute
counting both directions, and 64 messages across the host per minute. These
defaults limit the charges a looping pair can incur through paid API requests.
The host also queues up to eight pending messages per receiver and 256 across the
host to preserve disk space for session recovery records.

Set these variables in the environment that starts the host. For a managed
service, set them when running `ox host install` to persist them in the service
environment.

- `OX_SESSION_MESSAGE_MAX_BYTES` sets the message size in bytes.
- `OX_ALLOW_UNLIMITED_SESSION_MESSAGE_RATE=1` disables both rate limits.
- `OX_ALLOW_UNLIMITED_SESSION_MESSAGE_QUEUE=1` disables both queue limits.

The CLI identifies its messages as coming from OX CLI.

### Bootstrap and pair a remote host over SSH

Use `ox host ssh <user@host>` to install (when missing), start, and pair a remote machine over OpenSSH in one command:

```sh
ox host ssh ubuntu@build.example --worker-host --commands --name "Build box"
```

| Flag | Effect |
| --- | --- |
| `-p <N>`, `--port <N>` | Connect on SSH port `<N>` (`1`–`65535`). |
| `--name <label>` | Set the remote host's display name via `ox host name`. |
| `--worker-host` | Include worker launch permissions in the invitation and link this computer's session host. |
| `--commands` | Include unattended linked-host shell command permissions and link this computer's session host. |
| `--terminal` | Include terminal access for the paired device registration. |
| `--dev`, `--stable` | Choose the release channel passed to `install.sh --host` if OX must be installed on the remote. |
| `--install-url <url>` | Override the `install.sh` URL (`https://`, `http://`, or `file:///`). Also forwards local `OX_INSTALL_BASE_URL` and `OX_ALLOW_UNSIGNED=1`. |
| `--no-install` | Refuse to install if `ox` and `ox-host` are not already present on the remote host. |
| `--dry-run` | Print the planned SSH probe, install, pairing, and local redemption steps without connecting. |

`ox host ssh` checks that the local `ox-host` companion is present before connecting, rejects leading-`-` users or hosts (preventing SSH option injection), normalizes bracketed numeric IPv6 targets such as `user@[::1]` for OpenSSH, passes `--` before `<target>`, and quotes remote parameters as single-quoted POSIX `sh` literals. When `ox` or `ox-host` is missing on the remote machine, it fetches `install.sh` from the configured HTTPS or mirror URL (the script itself is fetched directly from that URL without a separate script digest check, and `install.sh --host` verifies the downloaded release archive against its `.sha256` checksum and macOS Developer ID signature where applicable before installing). When OX is already installed, `ox host pair` starts the remote host daemon on demand without changing login-service preferences, streams the one-time invitation over the SSH stdout pipe without writing secrets to remote `/tmp` files or command arguments, redacts any pairing secrets from error diagnostics, and pipes the invitation over `stdin` to local `ox-host redeem --stdin --json`. If only part of a requested redemption succeeds (for example, the session-host link succeeds while desktop device pairing fails), `ox host ssh` preserves what succeeded, reports confirmed roles versus unestablished invitation grants, and exits with status `3`. Once redeemed, Desktop, Mobile and worker traffic flows directly over OX's end-to-end encrypted Iroh QUIC transport.

### Choose a worker host

Open **Start worker** on desktop or in the web UI. **Same as parent** is the default. Choose a linked host by name, or choose **Auto** and optionally enter minimum memory in GB, CPU count, GPU and OS. The model picker includes API routes configured on the target. Pair worker hosts with `ox host ssh <user@host> --worker-host` or under **Settings → Hosts → Worker links**, and register the repository on the receiver with `ox host project add DIR`.

To keep initial model context lean without breaking harnesses that snapshot MCP catalogs per turn, `ox_workers` adapts tool exposure by client capability:

- **Deferred tool search (Claude Code, Antigravity, OpenCode, and generic MCP clients):** `tools/list` advertises the compact core (`start_ox_worker`, `ox_worker_status`, `list_ox_workers`, `answer_ox_worker`, `recall_ox_memory`, `save_ox_memory`, `list_ox_hosts`, `list_ox_models`, and `search_ox_tools`, plus `delegate_to_ox_model` when an API provider is configured and hosted peer/handoff tools in hosted sessions), prunes linked-host shell and maintenance schemas unless a paired host grants them (`may_run_commands`, `may_clean_disk`, or `approved_project_check`), and defers secondary toolkits (routines, worker steering and cancellation, Antigravity consultations, and standalone peer/handoff tools) behind `search_ox_tools`. Over Streamable HTTP, `initialize` issues an `Mcp-Session-Id` header so `search_ox_tools` unlocks matching schemas in that session's `tools/list` (emitting `notifications/tools/list_changed`); HTTP requests that omit `Mcp-Session-Id` receive matching schemas in the search response without mutating any session's catalog, and every authorized tool remains directly callable by exact name in `tools/call`.
- **Eager with capability pruning (stock Codex):** because stock Codex 0.180 snapshots a server's `tools/list` for the turn and cannot invoke a newly unlocked MCP tool mid-turn, `ox_workers` advertises all non-pruned authorized tools (including routines and worker steering/cancellation) eagerly for Codex while still dynamically pruning linked-host shell and maintenance tools when no paired host holds those grants (and emitting `notifications/tools/list_changed` whenever grants are added or removed).
- **Full eager override:** set `OX_MCP_ALL_TOOLS=1` in the launcher or host environment to advertise every allowed schema eagerly without deferral or capability pruning.

A new worker link starts with launches, memory sync and session moves on. The receiving host turns any of them off per link under **Worker links**, or with `ox host memory-sync <device> off` and `ox host moves <device> off`. `ox host memory-sync` exchanges non-`local_only` memories with links that allow it. Links paired before these grants defaulted to on keep their saved setting, and a re-paired link keeps what the receiver turned off.

### Set host use and agent guidance

On the receiving machine, open **Settings → Host & Fleet → Worker links** and find the sending host under the links that can use this host. Under **When its agents use this host**, choose **Whenever it fits** to let eligible jobs find this machine through Auto or a label, or **Only when named** to reserve it for direct choices. A project placement rule naming this machine is a direct choice. Both hosts need a release with this setting for the preference to affect Auto placement.

Use **Edit note for agents** to give that linked host guidance such as “Use for iOS simulator tests when I ask.” The next `list_ox_hosts` call from a session on that host shows the note and placement preference alongside the link’s grants. A remote worker discovers links from the machine running that worker. The note can enter the agent’s model context. Actual launch and command access come from the link’s separate grants.

Use **Pause worker launches** on the incoming link to keep it paired while it stops accepting new jobs. Choose an hour, a day, or until you resume it. The receiver owns the countdown and restores the previous launch setting when it expires. Running workers keep their current owner and can finish. Disk cleanup and full shells have their own controls.

### Reclaim unused OX packages on a linked host

For an installer-managed package host, the incoming link’s **Automatic disk cleanup** switch lets that linked host estimate and reclaim unused OX packages through `maintain_ox_host`. Keep it off on links that should leave disk maintenance to you. The action does not require a shell. It keeps current, rollback, staged and leased releases and only scans the OX package store.

Set the switch on the receiving machine under **Worker links** from Desktop or Mobile. A linked agent can find the target by its stable host ID in `list_ox_hosts`. A reclaim requires a write-capable caller and a stable operation ID. After a connection or host interruption, reuse that ID to see the result or to learn that the outcome is unknown. The estimate describes storage represented by eligible packages. Filesystem sharing and other disk activity can change how much free space increases.

### Offer an isolated project check

On a Linux host with a supported Bubblewrap installation and system Python, choose **Isolated project check** under the incoming worker link. Choose a Git project to let the sender run Python tests from its committed snapshot. OX disables ordinary workers, full shell access, session moves, linked routines, and memory sync for that link. Clearing the check leaves those grants off until you enable them yourself. Jobs already running keep their original ownership.

The sending agent discovers the project label with `list_ox_hosts` and calls `check_ox_host_project` using the host ID and a request UUID. The check returns a status and the commit checked. It receives no repository metadata, home directory, or network, and does not return test output or changes. Bubblewrap support is checked on the receiving host. An interrupted check can be queried again with the same UUID. The check uses [Bubblewrap’s namespace and mount options](https://github.com/containers/bubblewrap/blob/main/bwrap.xml) to limit what the process sees.

### Let a linked host run commands

A host link can also let the linking host's agents run commands on the receiving machine, without that machine being a worker host. Use it, for example, to let agents on a home server work on your laptop. The grant is separate from worker launches: a link can have workers, commands or both, and neither implies the other.

On the machine that will run the commands, make the invitation with `ox host pair --commands`, adding `--worker-host` to allow workers too. In Desktop or on the phone, choose **Another OX host** under **Remote access** or **Paired devices** and turn on **Run commands**. On the other host, paste the invitation under **Hosts → Pair a host** or **Worker links**. Its desktop pairs as a device, as with any host invitation. A device can make this invitation, or turn the grant on later, only while it has terminal access on the receiving host.

Once granted, it works like a saved SSH key. Agents on the linking host call `open_ox_shell`, `send_ox_shell`, `read_ox_shell`, `close_ox_shell` and `list_ox_shells`. `list_ox_hosts` shows `grant.may_run_commands` for each link. Each shell is an interactive login shell running as the receiving host's user, with no further prompt there. **Confirm before starting remote terminals** applies to people's devices, not to this grant. Because the commands run outside the calling session's permission mode, the sending host decides per session:

- A session in YOLO runs them without asking.
- Otherwise, the operator can allow them for the session: **Allow commands on linked hosts** in the session's permissions menu on Desktop or its permission sheet on OX Mobile (**Ask before commands on linked hosts** turns it off). It lasts until it is turned off, the session ends, or 12 hours pass, and covers the workers the session starts, like the session's YOLO grant for workers.
- Without that, each call asks the operator on the session, in OX Desktop and on paired phones: **Run commands on *host*?** with **Allow once** (the one call the request shows, and the shell it opens until that shell closes; a different call made meanwhile raises its own request). The request shows the whole call, with control characters written out, so the answer covers exactly what is typed; a `send` over 4096 bytes cannot be shown whole and is refused with a message to send it in parts or to allow commands for the session, **Allow for this session** (turns the switch on) or **Decline** (the call fails with an error saying the operator declined). The call waits up to 40 seconds; after that the agent is told the request is still open and calls again once the operator answers, and an Allow once given then lets the next call through.
- A session in an auto or classifier mode asks like any mode below YOLO: the harness's classifier reviews the tool call, but not the commands the shell then runs on the other host.
- A terminal agent (`ox claude`, `ox codex`) has no session on the host to ask on. It may use the tools only when **Settings → Sessions → Terminal worker permission ceiling** is YOLO.

The receiving host's grant is separate and unchanged: once it allows commands for the link, it asks nothing.

Limits on the receiving host:

- 4 shells per link and 16 per host, so a runaway agent cannot fill the host with shells. Set `OX_HOST_SHELLS_PER_LINK` or `OX_HOST_SHELLS_PER_HOST` in the host's environment to change a cap; `0` removes it and an unreadable value keeps the default. `open` and `list` report the caps in force (`null` when uncapped).
- A shell closes after 30 minutes with no call and no output, so a forgotten shell does not hold one of the link's four places. Set `OX_HOST_SHELL_IDLE_MINUTES` in the host's environment to change it; `0` never closes an idle shell.
- Each send takes up to 32 KiB of input, and a call waits up to 20 seconds for output.
- Each shell buffers up to 1 MiB of output, with escape sequences removed. A read returns up to 64 KiB. When the buffer overflows, the oldest output is dropped and the dropped byte count is reported. `screen` returns the visible 40×160 screen for full-screen programs.

The receiving host keeps control. **Allow commands** on each incoming link, or `ox host commands <device> on|off`, turns the grant on or off. Turning it off, or revoking the link, ends the link's open shells at once. The host records each shell open, each input (its first 4 KiB) and each close in `host-commands.log` in its state directory (mode 0600, rotated at 4 MiB), and runs nothing it cannot record. Output is not recorded. `ox host devices` and `ox host doctor` show the grant per link. A host from before this grant refuses an invitation or toggle that carries it, and Desktop and the phone say to update it. [Pairing and devices](threat-model.md#pairing-and-devices)

For a new lead conversation, **YOLO asks every time** proposes YOLO and waits
for you to approve before sending the first message. You can choose the offered
lower mode at the prompt, or set a lower mode in the draft before sending.

**Maximum worker mode** on the incoming link caps the parent’s permission. With **Use per-agent defaults** (`follow-interface`), a link that allows YOLO lets a YOLO parent start a remote YOLO worker directly. **YOLO asks every time** requires approval on the receiving host. The other host starting modes set the worker’s starting mode within its allowed permission. A lower request from the parent still applies.

A hosted parent can answer eligible remote worker requests with `answer_ox_worker`. Its current permission, the receiving link’s ceiling and the worker’s permission govern approvals. Either host can leave requests to the operator, and the sending project’s worker approval rules still apply.

Agents can use `list_ox_hosts` to inspect the links available to their parent. Pass `host: "build"`, a stable host ID or `host: "label:big"` to `start_ox_worker`. For automatic selection, pass `host: "auto"` or a requirement such as `needs: {"memory_gb":64,"cpus":8,"os":"linux","gpu":true}`. On desktop, `/worker @build claude --mode read review the parser` also selects a destination.

Auto filters by repository, runtime, billing route, permissions and requested hardware. It ranks eligible hosts by CPU load and available memory, measured against each machine’s capacity. A busy host can still win. Memory requirements use the host’s reported total RAM in decimal GB.

Set project defaults in the parent project’s `codeox.toml`. Sessions opened in a Git subdirectory use the nearest configuration up to the worktree root.

```toml
[workers.placement]
default = "parent"
heavy = "label:big"
os = "linux"
```

Select **heavy** under **Run on** in the Desktop worker sheet or on mobile under **Start worker → Choose host or rule**. In the terminal run `ox worker hosts` to see the choices, `ox worker start --placement heavy codex 'Run the tests'` to start, and `ox worker status JOB` or `ox worker cancel JOB` from the same checkout to manage the job. Desktop also accepts `/worker codex --placement heavy run the tests`. An agent can pass `placement: "heavy"` to `start_ox_worker`. A launch without an explicit host or hardware request uses the default rule, then falls back to the parent when the project has no rule. An OS-only rule prefers the parent if eligible. The sheet shows **Project rule** alongside the explicit choices when the project sets a default host or OS. A rule naming a remote host authorizes sending the tracked snapshot and non-ignored, untracked inputs to that paired host. An unmet choice reports why it failed. A writable remote job needs a target that supports write results. Its existing link grant and host policy determine the effective permission.

To keep portable jobs off the session host, label the home server with
`ox host labels set background` (include any other labels you want to keep).
Add `background = "label:background"` under `[workers.placement]` on the
parent project and leave `default = "parent"`. Select **background** to run
the job on a matching host. If no matching host is online and eligible, OX
reports the reason. The parent remains available as a separate choice.

To have the agent choose this rule for long, portable worker tasks, enter its
name under **Worker rules → Background preference** on Desktop or mobile.
In the CLI, use `ox host project workers OX set background_placement background`
or set `background_placement = "background"` under `[workers]` in `codeox.toml`.
Set the preference to `off` to disable inherited advice. This is advice
for agent-initiated workers and keeps the regular default available for
interactive or host-dependent work. Explicit placement still takes precedence.

Set the result destination in the project’s `codeox.toml`. Values you omit inherit your `$CODEX_HOME/codeox.toml` settings.

```toml
[workers]
results = "branch"
result_max_age_days = 30
```

* **branch** creates `ox/<job>` on the target checkout’s origin, so branch CI can run. This is the default.
* **ref** creates `refs/ox/jobs/<job>/result` on that origin.
* **direct** keeps the entire exchange on your two hosts, over their paired link. The old name `tailnet` still works.

Branch and ref publication include the tracked snapshot you launched from, including local commits and uncommitted tracked edits. Stage or commit a new file in the worker to publish it. Other new, non-ignored files and transferred private inputs come back in an isolated checkout on the parent host. A refused push, a conflicting ref, or an unverified LFS or submodule dependency returns the result over the paired link. The job status gives the reason.

When the parent reconnects, its job status shows the local result ref, commit, diff stat and private checkout path. Inspect the ref with `git show refs/ox/jobs/<job>/result`, then merge or cherry-pick when ready. OX retires its origin ref after a merge into the original source branch, archival of the worker on the target, or the configured age. A ref someone has moved remains theirs. Failed, interrupted and cancelled jobs return partial work privately. The published ref records the original job. If you continue its session on the target, those later edits stay in its checkout.

### Set worker rules for a project

A project defined on the session host (`ox host project create`, or the
projects list in OX Desktop and on a paired phone) can carry worker rules.
They apply to the OX workers started from any session whose working directory
is in one of the project's folders, subdirectories and every Git repository
inside included. The parent session's folder decides, not the worker's
checkout. The host reads the rules at each launch, so an edit applies to the
next worker.

`ox host project list`, `add DIR` and `remove DIR` print every project folder,
one absolute path per line, as they always have. `ox host project show
[PROJECT]` or `list --long` shows names, ids, repositories and, for one
project, its worker rules. `list --json` prints the projects as JSON.

```sh
ox host project workers OX                        # show the rules
ox host project workers OX set placement.default label:big
ox host project workers OX set allowed_routes codex,claude:sonnet
ox host project workers OX unset allowed_routes
ox host project workers OX --json
```

| Key | Value | Effect |
| --- | --- | --- |
| `placement.default`, `placement.os`, `placement.NAME` | host name, stable ID or `label:...`; OS | Same as `[workers.placement]`, key by key. |
| `background_placement` | a named rule or `off` | Suggested placement for long, portable worker jobs. |
| `results` | `branch`, `ref` or `direct` | Where a remote worker's result is kept. |
| `result_max_age_days` | 1 or more | When OX retires a result ref. |
| `default_route` | `codex`, `claude`, `antigravity`, `codex:ALIAS`, `claude:ALIAS` | Advice for the agent, reported by `list_ox_hosts`. Never enforced. |
| `default_max_minutes` | 1 to 10080 | Time limit for a worker whose request sets none, remote workers included. |
| `approvals` | `parent` or `operator` | Who answers worker approvals and questions. Replaces the **Settings** choice for this project. |
| `parent_read_commands` | `true` or `false` | Lets a hosted YOLO parent approve or reject individual native command requests from read workers on the same host. |
| `allowed_routes` | comma-separated routes | Guardrail: the only routes an agent may start workers on. |
| `max_permission` | `read`, `write`, `classifier` or `yolo` | Guardrail: the highest mode an agent's worker gets. A worker that inherits is lowered to it; a request above it is refused. |
| `max_per_parent` | 1 or more | Guardrail: workers one session may run at once. Replaces `OX_WORKER_MAX_PER_PARENT`. |
| `yolo_grant` | `true` or `false` | Grants YOLO to workers and handoffs of every session in the project. |

Set **One-time commands from read workers on this host** under the project's
worker rules, or run `ox host project workers OX set parent_read_commands true`.
A command may execute with the permissions allowed by the harness for that
specific approval. The worker remains in its read mode. The host needs an
explicit one-time decision from the harness. Codex, Claude Code, Antigravity,
and OpenCode can provide one when they present a native command approval.
Linked workers, any project with `approvals = "operator"` or
`max_permission` below YOLO, and requests for lasting permissions go to you.

A missing key changes nothing. For each setting, a value in the worker
request wins, then the project rule, then the repository's `codeox.toml`, then
`$CODEX_HOME/codeox.toml` or the environment variable, then the default.
Naming a host in the request bypasses every placement rule.

Projects can be nested, for example `/w/ox` and a separate project for
`/w/ox/docs`. A session belongs to the innermost one, which is where it is
listed. For worker rules, each setting comes from the innermost project that
sets it, then from the next project out. Placement goes key by key, and each
named rule separately. So a docs project that sets only `placement.default`
keeps the outer project's `max_permission` and `allowed_routes`. A
`yolo_grant = true` on any enclosing project grants, whatever a nested project
says. `list_ox_hosts` names the project each setting came from under
`project_rules.set_by`.

The guardrails (`allowed_routes`, `max_permission`, `max_per_parent`) bind
workers an agent starts: a hosted session, a terminal
`ox` launch, or `ox codex`/`ox claude` through the session host. A worker you
start yourself from OX Desktop or a phone is not limited by them, and the worker
sheet lists every route. `OX_WORKER_MAX_PER_PARENT` still applies to every
start. An agent sees only the allowed routes in `list_ox_hosts`, together with
the project's rules under `project_rules`. A refusal names the project, the setting and the
command that changes it. With `max_permission = "write"`, a worker of a YOLO
session starts in write mode, without a YOLO request.

`yolo_grant = true` is wider than `yolo_grant_projects`: it covers every
folder of the project and all their subdirectories, not one exact directory.
Only set it for projects whose agents you would let run without permission
prompts. Their YOLO workers and handoffs then start without asking, and the
session ledger records the project grant as what allowed them. `false`, or no
value, leaves `yolo_grant_projects` to decide; it never removes a grant from
that list. The projects list reports which `yolo_grant_projects` entries lie
inside each project as `yolo_grant_folders`. A repository's own `codeox.toml`
cannot grant YOLO; only the host's projects file and your `$CODEX_HOME`
settings can. The host's mode policy (**Always YOLO** or **Ask every time**)
still decides first, and linked and terminal launches still cannot start YOLO
workers.

If the projects file cannot be read, the host refuses worker launches with
the reason rather than start them without the rules you set, and refuses
project edits. Choose **Repair** in Projects on OX Desktop or a paired phone,
or run `ox host project repair`. The repair keeps the unreadable file as
`projects.json.broken-<unix ms>` in the host's state directory, never deletes
it, and saves every project and rule it can read. It lists what it dropped,
project by project, so a guardrail that could not be read is never removed
silently. A readable file is left as it is. A file that can be read but breaks
a project rule, such as a folder listed in two projects, counts as unreadable
and the repair fixes it the same way.

When the rules cannot be read, worker requests wait for a person, as with
`approvals = "operator"`. A worker forwarded to another host keeps its
approvals and questions on that host. The parent agent cannot answer them
through the link, whatever either host's `approvals` setting says.

The projects file carries a `revision` that goes up with every saved edit. OX
Desktop and the phone send the revision they last saw. If the projects changed
on the host since then, the edit is refused with "Projects changed on the host.
Refresh and try again." and nothing changes.

Hosts from before named projects saved `projects.json` as a list of folder
paths. OX reads that list as one project per folder. The first edit, including
from `ox host project add`, rewrites the file in version 2. An older OX host
cannot read version 2 and then lists no registered folders. Keep a copy of the
file if you may go back to an older OX.

Project rules govern OX workers only. The built-in subagents of Codex and
Claude Code are shown, not configured. A standalone `ox` launch with no
session host running does not read host projects, so their rules do not
apply; it uses `codeox.toml` and the environment as before. With the session
host running, the `ox` helper still checks an API model alias or a
`subscription_model` on its own host when neither the request nor
`codeox.toml` names a remote host, before the session host applies a project
placement rule. If that model exists only on the remote host, name the host in
the request or repeat the placement in `codeox.toml`.

### Start each session in its own worktree

By default a project's sessions all run in the project's own checkout, like
stock Codex and Claude Code. A project can instead start each **new session**
in its own Git worktree, so parallel sessions never touch each other's files:

```sh
ox host project new-session OX worktree   # new sessions in a worktree
ox host project new-session OX checkout   # the project's own checkout (default)
```

The same choice is **New sessions start in** in the project editor on OX
Desktop and on a paired phone. The `+` on the project starts a session there,
and the route picker applies as usual.

A worktree is `<repository>/.worktrees/<name>` on branch `ox/<name>`, started
from the source checkout's committed `HEAD`. The project's folder must be the
repository's top folder; a project for a subfolder keeps starting in its
checkout, and the host says so when asked for a worktree. Uncommitted changes
in the source are never copied. `.worktrees/` is added to the repository's
`info/exclude`, never to `.gitignore`, so it stays out of `git status` and
file search. Worktrees are ordinary checkouts from then on: they appear in the
Projects page, a session can join an existing one, and workers started from
such a session run there.

Cleanup is explicit, never automatic when a thread is archived. Committed work
is never at risk, because the branch always stays; uncommitted work and
ignored files are. Remove a worktree from the project editor's **Worktrees**
list, from the project screen on a phone, or from a terminal:

```sh
ox worktree list                 # every worktree and what it holds
ox worktree list --json
ox worktree new [NAME]           # make one from HEAD
ox worktree rm PATH              # clean ones only
ox worktree rm PATH --force      # also discards uncommitted and ignored files
```

A worktree with tracked changes, untracked files, ignored files (build output,
a local `.env`, a database) or entries Git status does not check
(`assume-unchanged`, `skip-worktree`) is only removed with the confirmation in
the apps or `--force`. A detached worktree has no branch, so removing it keeps
its commit under `refs/ox/worktrees/<name>`. `git worktree prune` is not a substitute: it deletes
administrative records, not checkouts. Resuming a thread whose worktree was
removed needs the checkout back; recreate it with `git worktree add PATH
BRANCH`, because the branch holds every commit.

#### Repository actions and worktree hooks

A repository's `codeox.toml` can declare 1-click project actions and automatic
worktree lifecycle hooks:

```toml
[actions.test]
label = "Run quick checks"
command = ["cargo", "test", "--lib"]
cwd = "."
description = "Fast library unit tests"
timeout_seconds = 180

[actions.lint-gpu]
label = "GPU lint"
command = "./scripts/gpu-lint.sh"
host = "label:gpu"

[worktrees]
setup = ["./scripts/setup-worktree.sh"]
cleanup = ["rm -rf .cache/tmp"]
timeout_seconds = 300
```

- `[actions.<name>]` supports `command` (shell string or argv array), optional
  `label`, optional workspace-contained relative `cwd`, optional `host`
  selector (`"local"`, host name/ID, or `"label:<tag>"`), optional
  `description`, and optional `timeout_seconds` (`60` by default; `0` disables
  the deadline while still cancelling cleanly when the host stops). Actions
  appear in the OX Desktop workspace header (**Actions** menu) and Command
  Cabinet (`Cmd/Ctrl+K`), and in the OX Mobile Project Hub.
- `[worktrees]` `setup` and `cleanup` commands run in isolated process groups
  with `OX_WORKTREE_PATH` and `OX_REPO_ROOT` set in their environment. Set
  `timeout_seconds` under `[worktrees]` (or `hook_timeout_seconds` under
  `[host]` in the host's `codeox.toml`, or `OX_HOOK_TIMEOUT_SECONDS` in the
  host environment; `0` disables the deadline) when hooks run longer builds or
  dependency steps than the 60-second default.
- **SHA-256 content approval:** Before running any `[worktrees]` hook or
  `[actions.<name>]` command, `ox-host` hashes the command and any referenced
  workspace script file with SHA-256 and requires explicit per-repository,
  per-kind, per-digest operator approval (stored in `approved-hooks-v1.json`).
  Editing a script changes its SHA-256 digest and invalidates the prior
  approval automatically. To trust repository hooks and actions on a machine
  without per-digest prompts, enable **Settings → HOST & FLEET → Hosts →
  Repository hooks** (`trust_repo_worktree_hooks = true` under `[host]` in the
  host's `codeox.toml`, or `OX_TRUST_REPO_WORKTREE_HOOKS=1`).

### Watch a pull request from a session

Hosted sessions can ask `ox-host` to poll a GitHub pull request locally through
`gh pr view` and `gh api` (working behind NAT without webhook ingress) using
the `watch_ox_pr`, `unwatch_ox_pr`, and `list_ox_pr_watches` MCP tools:

- Polls every 60–300 seconds (default 90 seconds) in isolated process groups
  with bounded timeouts and output caps.
- Wakes the owning session with a concise update when a CI check fails (naming
  the failed checks and URLs), when a new or completed review or review comment
  arrives, or when the pull request hits a merge conflict (`CONFLICTING`) or
  leaves the merge queue without merging.
- Deduplicates reported events and enforces a bounded wake cap (default 10
  wakes, resettable from the UI or via `reset_wakes: true`) so repeated checks
  never spam-wake a session. Watching a pull request never grants push or merge
  permission.
- Active watches persist across host restarts in `pr-watches-v1.json` and
  render a compact status strip/card (`#812 · 12/14 checks · Watching`) with
  **Investigate** and **Stop watching** controls in OX Desktop and OX Mobile.

### Search session transcripts

On hosts advertising `transcript_search`, `ox-host` maintains a derived
pure-Rust Trigram + BM25 full-text index in its cache directory
(`transcript-index-v2.json`). Native `~/.codex`, `~/.claude`, Antigravity, and
Oxa session files plus hosted OpenCode session snapshots (`ox-transcripts`) and
live session overlays remain authoritative (standalone OpenCode CLI SQLite
sessions created outside `ox-host` become searchable once opened on the host):
deleting, corrupting, or exceeding the cache size cap rebuilds the index
incrementally using file `mtime` and byte size checks. Queries enforce strict
workspace, symlink, and known-project containment and surface matching thread
titles (preserving lead/worker hierarchy), runtime badges, and highlighted
snippets in OX Desktop's Command Cabinet (`Cmd/Ctrl+K`) and OX Mobile's
**Activity** search.

### Quota-reset auto-resume and prompt-cache idle compaction

- **Quota-reset auto-resume:** When a turn stops on a subscription rate-limit
  or quota window with a known reset timestamp, OX Desktop and OX Mobile offer a
  1-tap **Resume when limit resets** action showing the reset countdown. Armed
  auto-resumes persist in `quota-resumes-v1.json`, cancel automatically if you
  send a message manually, end the session, or tap **Cancel auto-resume**, and
  dispatch a clean continue prompt once the reset window passes.
- **Prompt-cache TTL compaction:** When an idle thread exceeds 150k prompt
  tokens and approaches prompt-cache TTL expiry, OX Desktop and OX Mobile show
  an opt-in **Compact before cache expires** chip that runs native compaction
  (or a summary handoff). Compaction never runs silently in the background; turn
  the suggestion chip on or off under **Settings → ACCOUNTS & MODELS →
  Prompt-cache TTL compaction**.

### Start a thread without a project

**New thread** on OX Desktop or a paired phone asks the host for a new empty
folder and opens a session there. The folder is
`~/ox-threads/<YYYY-MM-DD>-<8 hex digits>`. Set `OX_SCRATCH_DIR` to an absolute
path in the host's environment to use another parent folder. The folder is
listed as an unassigned folder; add it to a project to keep it with one. OX
never deletes these folders.

A new thread starts on the host's default route for new threads when one is
set and the host offers it, otherwise on the route that device used last, and
otherwise it asks. Nothing is set by default. **New thread with…** always asks
first, and before the first message the thread can move to another harness
and provider in the same folder. A host default the host no longer offers (its
runtime was uninstalled or its alias removed) is kept and shown as
unavailable, and new threads ask until it is changed. Set it from **Settings →
New threads** on a paired phone or OX Desktop, from the route picker's **Use as
default**, or on the host:

```sh
ox host project new-thread-route                  # show it
ox host project new-thread-route set claude:sonnet
ox host project new-thread-route set antigravity
ox host project new-thread-route unset
```

A route is `codex`, `claude`, `antigravity`, `codex:ALIAS`, `claude:ALIAS` or
`opencode:ALIAS`. The host refuses a runtime it does not have installed.
OpenCode runs on OX API models only, so it always names an alias. The
default is saved in the host's projects file, so it shares the projects'
revision check and **Repair**, which keeps it when it is a route OX can open
and otherwise drops it with a note.

### Choose the model before the first message

The composer of a new conversation shows the model its first turn will run on,
on OX Desktop and on a paired phone. Open it to pick another model before you
send; the first turn starts on that model. With nothing chosen, the session
starts the way its stock client starts in a terminal, without a model
argument. For Claude Code the row reads **Default** before a session has run on
the host, and **Default · <model>** once Claude Code has reported what its
`default` resolves to. Stock Claude Code resolves `default` itself, and a
headless (`-p`) process can resolve it to a different model than an
interactive terminal does. Pick a named model to run that model instead.

The model you pick for a new conversation, in the picker or with
`/model <id>` from the composer or the command palette, is remembered for that
harness on the host and preselected for the next new conversation. Pick
**Default** (Claude Code and Antigravity), the model Codex marks as its
default, or type `/model default` to clear it; new conversations then start as
the stock client does again. Nothing is
remembered by default. The host keeps the choices in
`start_models.json` in the OX Desktop state directory.

| Harness | Before the first message | Remembered default |
| --- | --- | --- |
| Claude Code | `default`, `opus`, `sonnet`, `haiku` before a session has run; the list Claude Code reported after. Passed as `--model`. | Yes |
| Codex | The models Codex lists. Passed to `thread/start`. | Yes, while Codex still lists the model |
| Antigravity | **Default**, then the models the newest open Antigravity session reported. Antigravity lists models only inside a session, so before one has run only **Default** and `/model <id>` are available. Applied when the session starts, before the first prompt. | Yes |
| OpenCode | The model is the route (`opencode:ALIAS`): choose another OpenCode route before the first message. | The host's default route for new threads, above |

The remembered model is only for the new conversations you start. A model a
worker or routine was asked to use is never remembered, and workers, handoffs
and routines started without a model never take the remembered one. They keep
their own model rules: Claude Code and Antigravity run the stock default, and a
Codex worker follows a model chosen in the open new-conversation draft, else
Codex's own default.

### Continue a session in another runtime, route or model

In OX Desktop, use **Continue in…** in the command palette or type one of these commands in the source session.

```text
/handoff codex:<alias> <request>
/handoff claude[:<alias>] <request>
/handoff antigravity <request>
/handoff opencode:<alias> <request>
```

On the phone, use **Continue in…** in the session menu. The new session receives a budgeted selection of the source's messages and most recent visible plan, followed by your request. Codex, Claude Code, hosted Antigravity and OpenCode can use `read_ox_thread` for remaining source context. Unless you choose a mode with `--mode` or in the sheet, the target starts in the mode saved for new sessions of its runtime (Settings › Accounts › Agents), YOLO included, on the host it starts on. With none saved, it inherits a supported permission mode from its source. An OpenCode session on **OpenCode default** follows its project's own rules, which OX cannot verify, so it passes on no mode: choose a preset for that session, or save one under **New OpenCode sessions**. The source must be idle with no pending requests. OX identifies the receiving provider before sending a conversation to it.

#### Antigravity

Install the official Antigravity CLI on the OX host and check that `agy acp --help` lists the ACP server options. Run `agy acp --login` on that host to sign in with Google. Choose **Antigravity** when starting a session, worker, routine or handoff. For example, `/handoff antigravity --mode plan Review this approach` opens the new session in Plan mode, and `/worker antigravity --goal Fix the failing parser tests` launches an Antigravity goal worker.

OX launches the unmodified `agy acp` binary over standard input and output on your Google account (permitted under [Google’s Antigravity terms, §6](https://antigravity.google/terms)). Antigravity handles sign-in, model availability and conversation history. OX indexes sessions it starts so you can reopen them from the sidebar, reads their conversation through ACP, and surfaces ACP capabilities advertised by the installed `agy` build:

- **Permission modes.** Default, **Auto** (classifier review), **Accept edits**, **Plan**, and **YOLO** (`--dangerously-skip-permissions`, which auto-approves tool permission requests for that process; implementation-plan review still applies in Plan mode). [Antigravity ACP flags](https://antigravity.google/docs/ide/extensions/acp/#flags)
- **Models and thinking level.** Model selection and the `thought_level` config option appear in the composer when advertised. Routines and workers can pin an account model listed by `agy models`.
- **Slash commands and native fork.** Slash commands advertised by `available_commands_update` (such as `/goal`, `/compact`, `/plan`, `/swarm`, `/boost`) appear in the composer, and **Fork** uses ACP `session/fork` when advertised. `/terminal` resumes the session with `agy --resume <session-id>`.
- **Background workers.** Antigravity runs as both parent and worker (session or `/goal` mode) on the host or standalone CLI via `start_ox_worker` and `/worker antigravity[:<model>]`, obeying project worker rules and permission ceilings.
- **MCP tools and OX Memory.** New, reopened and forked Antigravity sessions on an OX host receive `ox_workers` over ACP (`list_ox_hosts`, `start_ox_worker`, `ox_worker_status`, `list_ox_workers`, `answer_ox_worker`, `list_ox_models`, `recall_ox_memory`, `save_ox_memory`, `search_ox_tools`, hosted session/handoff tools `read_ox_thread`, `list_ox_sessions`, `message_ox_session`, and—when granted by a linked host or unlocked via `search_ox_tools`—routines, host maintenance, and the linked-host shell tools `open_ox_shell`, `send_ox_shell`, `read_ox_shell`, `close_ox_shell`, `list_ox_shells`; set `OX_MCP_ALL_TOOLS=1` to advertise all schemas eagerly). When `agy` advertises `_meta.antigravity.systemPrompt.append`, OX appends session instructions and the budgeted Tier-1 pinned OX memory brief via ACP `_meta` on session creation, load and fork, keeping only per-turn sender context in `ox://turn-context`. Older builds fall back to `ox://turn-context` on the first turn. Antigravity’s Google account route can receive at most `private` memory.
- **Handoffs.** Carried `<ox-handoff>` history escapes slash commands inside quoted source turns so Antigravity does not execute old slash commands from the source transcript while still honoring any slash command in your new request. [Antigravity CLI and ACP setup](https://antigravity.google/docs/cli/acp/) · [ACP prompt content](https://agentclientprotocol.com/protocol/prompt-turn)

### Ask Antigravity for a design review

In an OX Codex or Claude session, ask **“Have Antigravity review this design.”** You can name a model available to your Google account. The agent sends your question and selected excerpts to the host’s Antigravity CLI and brings its answer back to this conversation. A subscription-only session can use this without an API provider. For account setup, see [Antigravity](#antigravity).

For agents, `list_ox_models` returns the host account’s choices in `antigravity_models`. Filter by the requested name if one was supplied, then pass the exact returned `model` and the review brief as `task` to `ask_ox_antigravity`. Report an unavailable model or failed review to the user. To inspect the account’s choices directly, run `agy models` on the host.

OX requests Antigravity’s strict tool permissions by default. To use the host account’s saved tool permissions, set `OX_ANTIGRAVITY_REVIEW_PERMISSIONS=host` in the environment that launches OX. [Headless CLI reference](https://antigravity.google/docs/cli/headless/) · [Google’s Antigravity terms, §6](https://antigravity.google/terms)

### Upgrade from the original single-provider relay

If there is no `codeox.toml`, `ox codex` follows the old Responses provider settings in
`config.toml`. `ox claude`, multi-vendor routing and Brave need `codeox.toml`. Use
`ox provider add` to create it. ox does not migrate old entries or rewrite the `model`
value in `config.toml`. For a new session, choose the qualified alias explicitly.
To resume a legacy session, keep its original mode and model slug available. A
`model_catalog_json` override prevents legacy startup.

## Choose the iroh relay

A host reaches paired devices directly when the networks allow and otherwise through an iroh relay that cannot read the traffic. Each host chooses its relay: in OX Desktop under Settings → Remote access, on the phone under Settings → Host connection, or here:

```sh
ox host relay              # the choice, the admission and the last vouch
ox host relay use ox       # the OX relay in Helsinki (the default)
ox host relay use public   # iroh's public relays, and no request to any gate
```

- **The OX relay in Helsinki** (`https://relay-hel1.oxstack.eu`, gate `https://gate.oxstack.eu`). The relay carries keys the gate admits. The host makes Helsinki its home once admitted and uses iroh's public relays until then. It checks admission at startup, every 15 minutes, and soon after a device connects while admission is pending. The host can enroll its own key. It can also be admitted by an iPhone using App Attest or by an admitted host. An admitted host vouches with its key for paired devices, incoming worker links, the key it dials linked hosts with, and its linked worker hosts. Those grants end when the host's admission ends. The host publishes the gate's origin in its address record. A legacy pairing can still request 15 minutes of admission through that gate.
- **Public relays.** iroh's public relays only. The host sends nothing to any gate.
- **Your own relay**, below.

New invitations for a host using Helsinki use `ox://`. Invitations for a host
using public or operator-owned relays use `iroh://`. Updated OX apps accept both
and keep existing paired host keys. An updated host using Helsinki can enroll
its own key when remote access is enabled. A client opening an `ox://` or `oxe://` invitation enrolls its own key when
the host advertises the OX gate.
[Relay enrollment for OX and OXE](../relay-gate/README.md#v1enroll-for-ox-and-oxe)

The chosen relay is a fallback, not the path in use. The phone's Hosts tab and Host connection page, and the Hosts list in OX Desktop, show how the device reaches each host right now and the round trip: `Direct · 4 ms`, or `Relay · OX relay in Helsinki · 38 ms` while no direct path is open.

With the OX relay or your own, when the relay has not been connected for a minute the listener also uses iroh's public relays, and returns once the relay answers and the host is still admitted, checked every 15 minutes. `ox host doctor` shows the home relay and the admission.

## Use your own iroh relay

To make your own relay the host's home:

```sh
printf '%s\n' "$OX_RELAY_OPERATOR_TOKEN" | ox host relay set https://relay.example --gate https://gate.example --token-stdin
ox host relay          # relay, gate, last vouch and how long the admission lasts
ox host relay use own  # back to this relay after choosing another
ox host relay off      # iroh's public relays, the same as use public
```

Without `--token-stdin` the command asks for the operator token without echo. A relay other than `relay-hel1.oxstack.eu` needs its gate: `--gate https://gate.example`. Settings show this choice but do not take the token: set it in a terminal on the host. [Relay gate](../relay-gate/README.md)

- **What the host does.** The key listener uses only your relay as its home and publishes the gate's origin in its address record. It vouches at the gate (`/v1/operator/vouch`) for its own key, the key it dials linked hosts with, the keys its paired devices and incoming worker links last connected with, and the keys of the worker hosts it links to. It vouches at start, whenever a device connects with a key it has not vouched for, and every day; each vouch admits for 30 days. When your relay has not been connected for a minute, the listener also uses iroh's public relays, and returns to yours when it answers and the last vouch holds, checked every 15 minutes. `ox host doctor` shows the home relay and the vouch.
- **What a device does.** Desktop, the phone and the host keep their iroh endpoint key between starts. Desktop keeps it in `iroh-endpoint-key.json` in its state directory, the phone in its app-private storage (excluded from backups on iOS), and the host in `iroh-client-key.json` in its state directory, each private to the user. Before it pairs, or after a failed connection, a device reads the host's address record; when it names a gate, the device admits its own key there for 15 minutes with a request signed by that key (`/v1/pairing`). Once it is paired and connected, the host vouches for it.
- **Where a host was last reached.** Each of the three also keeps `iroh-addresses.json` beside that key: for up to 64 hosts, the relay and the addresses the last connection used. The next dial starts there while the address lookup service is asked, and still works when that service does not answer. The file only says where to look. A host is whoever holds its key, so a wrong or changed entry reaches nobody. Deleting it costs one address lookup.
- **What is stored.** The choice is in `relay.json` in the host state directory, mode 0600: `{"choice":"ox"}`, `{"choice":"public"}`, or your relay's URL, gate and operator token. A `relay.json` written by the first release with this setting holds only the relay, gate and token and is read as your own relay. Without the file the host uses the OX relay. The token is never printed and is sent only to the gate.
- **Mixed versions.** A host of the previous release refuses `ox host relay` and the relay choice in Settings; update it first. Devices of the previous release start with a new endpoint key each time, so the host cannot vouch for them; they reach a host on a gated relay only directly or while it falls back to the public relays. A device paired before this release is vouched for after its first connection on this release; connect each device once, or pair it again.

### The iPhone vouches with App Attest

OX Mobile on iOS admits itself and its hosts to the OX relay without the operator token. It proves with [Apple App Attest](https://developer.apple.com/documentation/devicecheck/establishing-your-app-s-integrity) that it is the signed OX app, so the OX relay can carry its traffic and its hosts' even when no host has the token.

- **When.** After the phone loads its pairings at start, at least once a day while the app is open, and right after it pairs with a new host. It runs in the background: a failure is logged and tried again after 5 minutes, doubling up to 6 hours. Nothing waits for it and nothing is shown.
- **What it sends.** Once, the phone makes an App Attest key and registers it at `https://gate.oxstack.eu` (`/v1/attest/register`, with `clientDataHash` the SHA-256 of the gate's challenge bytes). It then vouches (`/v1/vouch`) for its own endpoint key and the key of each paired host, the 64 hex characters of the host's `iroh://` address, at most eight per request, with an assertion over `ox-relay-gate/vouch/1\n<challenge>\n<ids joined with ",">`. Each id is admitted for 30 days. The exact routes and checks are in the [relay gate's README](../relay-gate/README.md#v1vouch-a-registered-phone-admits-endpoint-ids).
- **Which gate.** Always the OX gate, for every paired host, whatever gate a host names in its address record. Only the OX gate accepts this app's App Attest key, and an id admitted at a relay its host does not use costs nothing and is ready if the host switches to the OX relay.
- **What is stored.** The App Attest key id, whether it is registered, and the ids and time of the last vouch, in `relay-vouch.json` in the app's private storage. The key itself stays in the iPhone's Secure Enclave.
- **When the gate refuses.** An unknown key (`409 unknown_key`), or a key App Attest no longer has, is replaced and registered again at once. A refused attestation (`403 attestation_rejected`) waits a week before a new key is tried. A device without App Attest, such as the simulator, does nothing.
- **Not on Android.** Android has no App Attest; Play Integrity comes later. Android devices are admitted by their host: its endpoint vouch on the OX relay, or its operator vouch on your own relay.
- **Signing.** TestFlight and App Store builds use Apple's production App Attest environment. The signing step adds `com.apple.developer.devicecheck.appattest-environment = production` when the App Store Connect profile allows it, which needs the App Attest capability on the App ID; `OX_IOS_REQUIRE_APP_ATTEST=1` makes signing fail without it. The gate's `APPLE_APP_IDS` must list `<team id>.dev.ox.mobile`.
