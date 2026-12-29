# Release checklist

Run this before tagging a release. CI covers most of it. The manual section covers what CI cannot do: sleep, reboot, a real network and a real phone reaching the host by its key.

## What CI already proves

| Area | Check | Where it runs |
| --- | --- | --- |
| Fast feedback | fmt, clippy, unit tests, Linux workbench, stock-client protocol on baseline and latest | `fast.yml`, on the proposed merge commit and before publishing |
| Native portability | Core, host and CLI tests on Linux ARM64, Apple silicon and Intel macOS | Native changes on PRs, main and releases |
| Focused desktop checks | macOS desktop crate tests and signed host API checks | Changes to the relevant application, fixtures, shared dependencies or build configuration |
| Packages and windows | Packaged app, window tests, stock sessions and clean-account installation | Packaging or window-test changes, `full-ci`, main, nightly and tags |
| Install as a new account | install, `ox host install`, doctor, restart, crash restart, reinstall restarts the host, uninstall keeps state, `--purge` removes it and leaves Codex and Claude Code data | `app/tests/host_clean_account.sh` (Linux systemd, macOS launchd) |
| Upgrade mid-turn | turn keeps running during the drain, new turns refused with the reason, new host under a new epoch, client reconnects, session idle and continues | `app/tests/host_upgrade_session.py`, Claude floor and latest |
| Host crash | SIGKILL mid-approval: new epoch, approval retired, session interrupted, stale answer refused, no native child left | `app/tests/host_stock_session.py` |
| Restart retirements | YOLO requests declined, unstarted handoffs failed, reasons name the update | `ox-host` `durable` and `handover` unit tests |
| Remote rules | no identity from headers on the host key, invitation grants and roles, pairing window approval, invitation and pairing expiry, revocation, Tailscale pairings dropped on load, push payloads | `ox-host-web` `server` and `state` unit tests, for example `the_host_key_grants_nothing_to_headers_and_closes_with_the_key`, `an_invitation_refuses_every_role_it_does_not_grant` and `devices_paired_through_tailscale_are_dropped_on_load_and_listed_for_repairing` |
| Diagnostics | doctor fails on a stopped host, reports the host key listener, key location and home relay, and warns for a stock client below its tested baseline | `ox-host` `doctor` unit tests |

The required **OX merge check** runs on GitHub’s proposed merge commit. The fast lane targets ten minutes on a warm cache. The check also waits for the native, focused application, or packaged tests selected for that change.

Before tagging, the latest `main` run of `CI` and `OX Desktop` must be green on all four legs, and the last nightly must be green.

## Manual checks

Use a real laptop, a real phone and the release candidate from the dev release. For each case, start a Claude Code turn and a Codex turn that take at least a minute (for example "run the test suite, then summarise it"), and leave one approval pending in a third session. Run `ox host doctor` after each case; it must end with "OX host is healthy" apart from expected warnings.

Write the result of each line as pass, fail (with what happened) or skipped (with why).

### Fresh install (macOS and Linux)

- [ ] On an account that has never run OX: `curl -fsSL https://raw.githubusercontent.com/oxstack/ox/main/install.sh | sh -s -- --desktop`, then `ox desktop .`. The app opens and the host starts.
- [ ] `ox host install`. Log out and in: `ox host status` says running and installed.
- [ ] Pair the phone (README, "Pair a phone"). Run one Claude and one Codex session from the phone and from the desktop.

### Upgrade

- [ ] Stage an update and choose **Later**. Confirm the original CLI, desktop and host are still active. Disconnect from the network, open About, and choose **Restart to update**. Confirm all three versions match and the paired phone reconnects.
- [ ] With a long turn running, rerun the installer. The installer says it is restarting the host; the turn finishes; the phone shows the turn's result without re-pairing; `ox host doctor` shows the new version.
- [ ] Repeat with a turn that outlasts `ox host restart --timeout 30`. The turn is reported as interrupted, and the installer output says how many turns were interrupted.

### Sleep

- [ ] Close the laptop lid mid-turn for 5 minutes, then open it. Expected: the turn either completes or fails with the client's network error. The session is not stuck in running; a new turn starts. The pending approval is still answerable from both devices.
- [ ] The phone reconnects on its own within 30 seconds of the laptop waking.

### Reboot

- [ ] Reboot mid-turn with an approval and a YOLO worker request pending. After login (login service installed): the host is running, the interrupted sessions show "interrupted", the approval is gone (never replayed), the YOLO request shows "declined" with a reason that says the host restarted, and reopening each session shows its native history.
- [ ] Without the login service: opening OX Desktop starts the host.

### Lost network

- [ ] Turn Wi-Fi off mid-turn for 2 minutes, then on. Expected: the stock client retries or the turn fails with a network error; the session is not stuck; the next turn works. The phone reconnects.
- [ ] With the network off, answer a pending approval on the desktop. It reaches the runtime.

### Remote access by host key

Use the phone on cellular, away from the laptop's network, for these checks.

- [ ] In **Settings → Remote access**, turn on **Remote access by host key**. The page shows the host's `iroh://` address. `ox host doctor` reports the listener on, where the host key is kept, and the home relay connected.
- [ ] Run `ox host pair`, scan the QR code in OX Mobile, and paste a second invitation under **Settings → Hosts → Pair a host** on another desktop. Both pair. **Paired hosts** on the phone and **Settings → Hosts** on the desktop show the host's name, not its address.
- [ ] Wait six minutes and try an unused invitation: pairing fails. Try an invitation that was already used on another unpaired device: pairing fails.
- [ ] Run `ox host pair --worker-host` and paste it under **Settings → Hosts → Pair a host** on another OX Desktop with **Also let this computer run workers on it** ticked. The host appears in **Settings → Hosts** and in **Manage worker hosts**.
- [ ] Run `ox host pair --window`, enter the printed address on an unpaired phone, then approve the request with `ox host pending` and `ox host approve <id>`. The phone pairs only after approval.
- [ ] Turn Wi-Fi off on the laptop mid-turn for a minute, then on. Expected: the turn continues on the laptop; the phone shows disconnected, then reconnects and catches up; no approval is answered twice.
- [ ] Revoke the phone with `ox host revoke <device-id>` while a session is open. It stops updating within about a second, any open terminal closes, and a fresh connection is refused until it pairs again.
- [ ] Turn remote access off. The phone cannot connect, and `ox host doctor` reports remote access off.
- [ ] Lock the phone with an approval pending. The alert shows generic text only, no command, title or file name. Tapping it opens the exact approval from the host.
- [ ] On a phone or desktop still holding a host paired through Tailscale, the old host row shows "This pairing used Tailscale, which OX no longer uses" and a **Remove** button. `ox host devices` on the host lists the dropped pairing with the same helper.

### Uninstall

- [ ] `ox host uninstall`: the login service is gone, sessions and pairings are kept (`ox desktop .` still shows them).
- [ ] `ox host uninstall --purge`: OX host state is gone, `~/.codex` and `~/.claude` are untouched.

## Cutting the release

1. Merge to `main` and wait for `CI` (which calls the four-leg `OX Desktop` build) to publish the dev release.
2. Write the release notes in `docs/releases/vX.Y.Z.md`: what changed for users, upgrade notes, known issues with their issue numbers.
3. Tag: `git tag -a vX.Y.Z -m "OX vX.Y.Z" && git push origin vX.Y.Z`. The tag runs `CI`, which builds all four CLI and desktop legs, including macos-26-intel, and publishes the release.
4. Check that the published GitHub release contains the tag’s notes. CI includes the matching file from the tagged commit. Install with the plain installer command on a clean machine and run `ox host doctor`.
