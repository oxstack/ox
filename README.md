# OX

**Run Codex, Claude Code, and Antigravity from your desk or phone. Continue a plan across runtimes when you’re ready to switch.**

OX starts the official CLIs on a per-user host so you can close the window, follow a turn from your phone, and pick it up again. Codex and Claude Code use your subscription or an OX API route. Antigravity uses the Google account signed in on the host.

## Install and first run

**iPhone (beta).** Install [TestFlight from the App Store](https://apps.apple.com/app/testflight/id899247664) on your iPhone. Open the [OX Mobile beta invitation](https://testflight.apple.com/join/rFUxRdY8) on the same phone, then tap **Accept** and **Install** in TestFlight. Once OX Mobile opens, scan a pairing QR code from your OX host or tap **Paste invitation**.

**Android (beta).** Join the [OX Mobile testers group](https://groups.google.com/g/ox-mobile/) with your Google account. Then open the [OX Mobile beta on Google Play](https://play.google.com/apps/testing/dev.ox.mobile) on your Android phone, signed in with the same account, tap **Become a tester** and install [OX Mobile from Google Play](https://play.google.com/store/apps/details?id=dev.ox.mobile). Once OX Mobile opens, pair it the same way as on iPhone.

**macOS 11 or later.** Download the DMG for [Apple Silicon](https://github.com/oxstack/ox/releases/download/dev/ox-desktop-macos-arm64.dmg) or [Intel](https://github.com/oxstack/ox/releases/download/dev/ox-desktop-macos-x86_64.dmg). Open it, drag **OX Desktop** onto **Applications**, then launch OX Desktop from Applications. While it’s open, OX Desktop downloads signed updates and restarts when local agents are idle. If you installed from an older DMG, install the latest one once to enable automatic updates.

**Linux (glibc 2.39 or later, x86-64 or ARM64) and macOS terminal installs.** Use the installer for CLI commands and background updates:

```sh
curl -fsSL https://raw.githubusercontent.com/oxstack/ox/main/install.sh | sh -s -- --desktop
cd ~/Work/my-project && ox desktop .
```

OX Desktop opens on the project folder you pass. If launched from the application menu, it opens your home directory and offers **Choose project folder…**. Install the official CLI for the route you want to use.

| You have | Install the CLI | Then |
| --- | --- | --- |
| ChatGPT plan | `npm install -g @openai/codex@latest` (the same command upgrades it) | `codex login`, or **Sign in** in the app |
| Claude plan | `curl -fsSL https://claude.ai/install.sh \| bash` (`claude update` upgrades it) | `claude`, then `/login`, or **Sign in** in the app |
| Google account | [Antigravity CLI](https://antigravity.google/docs/cli/) with ACP support | **Sign in** in the app, or follow the [host setup](docs/configuration.md#antigravity) |
| Any model through an API key | Codex or Claude Code | `ox setup` (Anthropic, OpenAI, OpenRouter or a local server), then pick the model in OX |

The first-run card can install or update Codex and links to setup for Claude Code and Antigravity. You can switch to an installed runtime or add an API provider.

### macOS notes

The installer verifies the download's SHA-256 checksum, installs `ox`, `ox-desktop` and `ox-host` in `~/.local/bin`, and puts **OX Desktop** in `~/Applications`. If your shell cannot find `ox`, add the line the installer prints to your shell profile.

### Linux notes

The same installer adds **OX Desktop** to your application launcher. It runs on Wayland or X11 with a Vulkan driver.

### First session

1. **Connect.** Choose Codex, Claude Code, Antigravity or an API key on the first-run card. It checks again while you install or sign in. Later, choose the runtime and billing route in the header. To add an API model, open **Settings → Accounts → Configure provider**, or run `ox setup`. A saved provider becomes the active route. Run `ox help settings` for the desktop and phone screens, file paths and checks.
2. **Send a prompt.** Choose **New session**, type, press Enter. Existing Codex and Claude Code sessions from your terminal appear in the sidebar.
3. **Keep it running.** Turn on **Background host (start at login)** in Desktop **Settings → Remote access** or **Settings → Hosts** (or on your phone under **Settings → HOST & FLEET**), or run `ox host install`, so the session host starts at login. Close the window during a turn; reopen it and the turn is still there.
4. **Check the setup.** `ox host doctor` checks the host, remote access by its key, paired devices and the stock client versions, and names the fix for anything that blocks.

## What OX is

- **The relay (`ox`).** One small binary between the stock clients and your model provider. Add a provider key once and both clients get the same models, picker and web search. Any model in either client: a Claude model in Codex, a GPT model in Claude Code, OpenRouter or a self-hosted model in both. [Relay and CLI](docs/relay.md)
- **OX Desktop (`ox-desktop`).** A native Linux and macOS workbench for Codex, Claude Code and Antigravity sessions across projects and billing routes. [Desktop guide](app/README.md)
- **The session host (`ox-host`).** A per-user background process that owns every session, its approvals and its workers. Closing the desktop does not stop a turn. It starts on demand, or at login via the **Background host** switch in Settings or `ox host install`. [Host design](docs/design/desktop/host-notes.md)
- **OX Mobile.** The [native iPhone and Android app](app/ox-mobile/README.md) connects to your host by the host's key. The connection is encrypted end to end, goes directly when the networks allow, and otherwise passes through a relay that cannot read it. Scan a pairing QR code to follow turns, answer approvals and questions, and start sessions.
- **Workers.** A session can start a background Codex goal, Claude Code workflow or plain session as a separate job, on an API model or a subscription. Workers appear under their parent on both screens. Without the session host, workers start read-only unless the main agent asks for write, and classifier or YOLO workers are refused.
- **Design reviews.** Ask Codex or Claude for a second opinion from Antigravity. The answer comes back to the same thread. [Design review setup](docs/configuration.md#ask-antigravity-for-a-design-review)
- **Handoffs.** Continue a conversation in another runtime, billing route, model or paired host. Use **Continue in…** to choose where it goes. The new session receives selected messages and the latest visible plan. [Handoff setup](docs/configuration.md#continue-a-session-in-another-runtime-route-or-model)
- **One mode model.** Every permission preset maps to one of four levels: read (Codex Read only, Claude Plan), write (Workspace, Accept edits), classifier (Auto-review, Auto) and YOLO (YOLO, bypass permissions). Agent-launched workers inherit the verified source level or request a lower one. The operator can choose a different level. A handoff with no chosen mode starts in the mode you saved for new sessions of its runtime, else at its source's level. Agents can lower a child's mode but never raise it. An agent-launched worker inherits a verified YOLO parent without another prompt. Explicit YOLO requests and handoffs use the operator confirmation or a stored grant. [Mode model](docs/design/desktop/host-notes.md#permission-modes-for-workers-and-handoffs)

### Pair a phone

1. Install OX Mobile on your phone. Use the [iPhone TestFlight beta or the Android Google Play beta](#install-and-first-run), or the [Android build guide](app/ox-mobile/README.md#run-on-android).
2. On the host, open **Settings → Remote access**, turn on **Access by host key**, then choose **Pair a device**. Or run `ox host pair`.
3. Open OX Mobile and choose **Scan pairing QR code**. Scan the QR shown on the host. You can also copy the invitation and choose **Paste invitation**.
4. On iPhone, open **Host settings → Notifications** to turn alerts on and choose which events send them.

[Native phone setup](app/ox-mobile/README.md#try-a-live-conversation) · [Migrating from the browser app](app/README.md#migrating-from-the-browser-app)

### Pair a headless host

From a machine that already reaches the server over SSH, bootstrap and pair in one step:

```sh
ox host ssh user@server --worker-host --name "Build server"
```

`ox host ssh` checks for `ox` and `ox-host` on the remote machine, fetches and runs `install.sh --host` (which verifies the release archive's `.sha256` checksum) when they are missing (unless `--no-install` is passed), starts the remote session host on demand without changing login-service settings when already installed, issues a one-time invitation over the encrypted SSH pipe without writing secrets to `/tmp` or process arguments, and redeems it locally. Add `-p <port>`, `--commands`, `--terminal`, `--dev` / `--stable`, `--install-url <url>` or `--dry-run` as needed ([Bootstrap and pair a remote host over SSH](docs/configuration.md#bootstrap-and-pair-a-remote-host-over-ssh)). Subsequent Desktop, Mobile and worker traffic uses OX's E2EE Iroh QUIC transport directly.

To pair manually on the server instead, run the installer with `--host`, then run `ox host pair`. It prints a QR code, the invitation, the host's `iroh://` address and a 12-character code. Scan the QR in OX on the phone, or copy the invitation and choose **Paste invitation**. The invitation lasts five minutes. Add `--terminal` to give the device terminal access, `--worker-host` to let another OX host run workers here with the same invitation, and `--commands` to let that host's agents run commands here unattended ([Let a linked host run commands](docs/configuration.md#let-a-linked-host-run-commands)). The flags combine. To pair without carrying a code, run `ox host pair --window`, scan or enter the printed address on the device, then accept the waiting request with `ox host pending` and `ox host approve <id>`. The device reaches the host by its key. The connection is encrypted end to end, goes directly when the networks allow, and otherwise passes through a relay that cannot read it. Host lists on the phone and desktop show the host's name, which you set with `ox host name`, and the start of its address below it. [Pairing and devices](docs/threat-model.md#pairing-and-devices) To reuse configured API keys, select the server and choose **Send API keys…**. Choose the destination, select the provider or Brave Search keys you want, and send. The receiver can use those keys and incur charges until you remove or rotate them.

Managed desktop and headless installations install updates automatically. A busy host starts new conversations on the new release right away and lets running turns finish on the previous one ([details](docs/configuration.md#new-conversations-during-an-update)). Use **Host settings → Host updates** in OX Mobile, or select the server in desktop **Settings → Hosts**, to choose Automatic, Download only or Manual and the Dev or Stable channel.

### Terminal only

If you only want the relay in your terminal, leave out `--desktop`:

```sh
curl -fsSL https://raw.githubusercontent.com/oxstack/ox/main/install.sh | sh
ox setup
ox codex      # or: ox claude
```

With stock [OpenCode](https://opencode.ai/download) on PATH, run `ox opencode`
to use the same OX API providers from OpenCode's terminal interface. Run
`ox opencode models` for the model IDs accepted by OpenCode and
`ox help opencode` for interactive and scripted examples.

[CLI guide](docs/relay.md)

## Upgrade

For a macOS DMG install, choose **Settings → Updates & about → Check manually** to turn off automatic updates. **Check for updates** on the same page still works. [macOS update details](app/README.md#install-on-macos)

Installer-managed copies of OX Desktop download and verify a complete release in the background. Choose **Restart to update** to switch the desktop, CLI, session host and bundled phone interface together, **Restart when idle** to switch automatically once all host-managed agents finish, or **Later** to defer the decision. You can bring the prompt back from **Settings → Accounts → Restart to update**.

For an older installation, rerun the install command once to enable background updates. Include `--desktop` for the full suite or omit it for the standalone CLI. Run `ox update` to apply an update from the terminal, including on a headless machine. A running host gives active turns up to ten minutes to finish. Check the running version with `ox host doctor`.

To disable and stop the login service, turn off **Background host (start at login)** in Settings or run `ox host uninstall`. Both keep your sessions and pairings. `ox host uninstall --purge` also deletes OX's host state. Neither touches Codex or Claude Code sessions or sign-ins.

## When something is wrong

| What you see | What to do |
| --- | --- |
| Anything in the desktop or phone | `ox host doctor`. Each FAIL line ends with the fix. |
| Provider, key or model errors | `ox doctor`, then the [relay troubleshooting table](docs/relay.md#troubleshooting). |
| "The running OX session host speaks protocol …" | `ox host restart`. The desktop and host versions differ. |
| The phone says the host is restarting for an update | Wait a few seconds and send again. |
| Host doctor warns that Codex or Claude predates the tested baseline | Use the upgrade command in the warning if the client lacks a feature you need. |
| Remote access fails | Run `ox host doctor`. It checks that the host answers on its key and reaches its home relay. |
| A host says "This pairing used Tailscale, which OX no longer uses" | Pair again: run `ox host pair` on the host and scan or paste the invitation. Then remove the old host row. |

## Documentation

[Find a guide by task, its implementation and its tests](docs/README.md). For providers and billing, start with [configuration](docs/configuration.md). For sessions, start with the [desktop guide](app/README.md) or the [native mobile guide](app/ox-mobile/README.md).
