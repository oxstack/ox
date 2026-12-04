# Remote access: real-tailnet check

The automated tests cover the remote access rules in [OX session host](host-notes.md#remote-access-and-privacy) without a live tailnet. This procedure checks the same behavior with OX Mobile on a physical phone. Run it before a release that changes `app/ox-host-web`, `app/ox-desktop/src/platform/remote.rs` or the Tailscale setup steps.

## Automated coverage

From the repository root, run these checks with `cargo test --manifest-path app/Cargo.toml --workspace` or `cargo nextest run --manifest-path app/Cargo.toml --workspace`.

1. Private Serve socket: `server::tests::serve_reaches_the_http_router_through_an_owner_private_socket`. Loopback-only TCP listener: `ox-host-web` `server::tests::listener_binds_loopback_whatever_the_configured_port`
2. Identity headers only via Serve: `ox-host-web` `server::tests::identity_headers_count_only_on_the_serve_path_and_never_alone` (with `server::tests::serve_identity_from_a_non_loopback_peer_or_foreign_origin_is_rejected`)
3. Invitation and pairing expiry: `ox-host-web` `state::tests::pairing_invitations_and_unused_pairings_expire_on_a_pinned_clock`
4. Revocation cuts the live socket: `ox-host-web` `server::tests::revoking_a_device_closes_its_live_socket_immediately`
5. Funnel refused: `ox-host-web` `access::tests::funnel_in_serve_status_fixture_refuses_remote_access` (fixture `app/ox-desktop/tests/fixtures/serve-status.json`)
6. The host queues a generic alert with an opaque reference for each eligible phone. See `native_sender_queues_one_generic_alert_for_each_live_phone_only` in [native push tests](../../../app/ox-host-web/src/push/native_tests.rs).

## Prerequisites

- The test computer runs `ox host`. `ox host status` reports it running. OX Desktop is optional. The equivalent host and phone controls are noted below.
- Tailscale is signed in on the host and the phone, under the same user. MagicDNS and HTTPS certificates are enabled for the tailnet.
- A second tailnet machine (a laptop is fine) for requests from another node.
- A way to reach the host from outside the tailnet: the phone on cellular with Tailscale turned off works.
- Enable remote access with `ox host pair` or **Settings → Remote access** in OX Desktop. Pair OX Mobile using a Tailscale invitation. Use a second unpaired phone for the single-use check and a push-enabled build for the notification check.

Below, `HOST` is the host's MagicDNS name, for example `work.tail1234.ts.net`, and `TSIP` is its tailnet IPv4 address from `tailscale ip -4`. By default, OX uses HTTPS port 8443 on the tailnet and port 48162 on loopback (`ox host pair --port <port> --listen-port <port>` overrides them when a port is already taken).

Record before starting:

```sh
git rev-parse HEAD          # or the OX release version
tailscale version
tailscale serve status --json
```

## 1. The listener binds to loopback only

On the host:

```sh
ss -ltnp | grep 48162                          # Linux
lsof -nP -iTCP:48162 -sTCP:LISTEN              # macOS
tailscale serve status
```

Expected: on a fresh setup, the TCP listener binds to `127.0.0.1:48162`. Serve status shows `https://HOST:8443` proxying to `unix:<private-directory>/serve-48162.sock`. Copy that target from `tailscale serve status --json` for the Funnel check. A restored mapping can use its socket even when another process occupies the old TCP port.

From the second tailnet machine:

```sh
curl -m 5 -sS http://TSIP:48162/
```

Expected: connection refused or timeout.

## 2. Identity headers count only on the Serve path

On the host, send a forged identity directly to the loopback port:

```sh
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:48162/ \
  -H 'Tailscale-User-Login: you@example.com'
```

Expected: `403`. The Host header is not the Serve hostname.

From the second tailnet machine, which is not paired, call the API through Serve:

```sh
curl -s -o /dev/null -w '%{http_code}\n' https://HOST:8443/api/challenge \
  -H 'Origin: https://HOST:8443' -H 'Content-Type: application/json' \
  -d '{"purpose":"connect"}'
```

Expected: `403`. Serve attaches a real login header, but without a paired device cookie it grants nothing. Repeat with an extra `-H 'Tailscale-User-Login: someone-else@example.com'`. Expected: still `403`.

## 3. Pairing invitations expire and are single use

1. Generate an invitation with `ox host pair` or **Settings → Remote access** in OX Desktop. Wait six minutes and try it from OX Mobile on an unpaired phone. Pairing should fail.
2. Use a fresh invitation to pair one phone. Try the same invitation on the second phone. Pairing on that phone should fail.
3. Unused pairings expire after 30 days. The unit test covers the boundary. To repeat the check on a disposable test host, stop the host and set the test phone's `last_used` in `remote.json` in the host state directory to a Unix time 31 days ago. Keep the file mode `0600`. Start the host again. `ox host devices` should omit the expired device, and OX Mobile should require a new pairing.

## 4. Revoking a device cuts its live connection

1. Open a session on the paired phone and leave the screen on.
2. Find the test phone using `ox host devices` and disconnect it with `ox host revoke <device-id>`. OX Desktop's **Settings → Remote access** can also revoke the phone.

The session should stop updating within about a second and any open terminal should close. Reopen OX Mobile and verify that a fresh connection is refused until the phone pairs again.

## 5. Funnel is refused

Set `SERVE_TARGET` to the Unix target recorded above. On the test host, publish that target through Funnel:

```sh
tailscale funnel --bg --https=8443 "$SERVE_TARGET"
tailscale serve status --json        # shows "AllowFunnel": {"HOST:8443": true}
```

Expected:

- OX Desktop, Settings, Remote access shows "Funnel is enabled on HTTPS port 8443. Remove public sharing on that port in Tailscale before enabling OX." Enable and Pair fail with that message.
- From outside the tailnet (phone on cellular, Tailscale off): `curl -i https://HOST:8443/` returns `403` with a body saying OX remote access is private to the tailnet.

Clean up:

```sh
tailscale funnel --https=8443 off
tailscale serve status
```

If the Serve mapping is gone, enable Remote access again in OX Desktop.

## 6. Notifications carry no content

1. Enable alerts for this host in OX Mobile. On the host, start a test session and ask it to run a command that needs approval and contains a unique marker.
2. Close OX Mobile and lock the phone before the approval arrives. Tap the alert and verify that the app fetches the exact pending approval from the paired host.
3. Repeat with an agent question. If the build offers session alerts, also enable them and repeat with a finished, failed or goal-reached session. Record the device build, relay, and whether the app was locked and closed when tapped.

Each notification should show generic text for its event. The marker, command, session title, file names and diff text should stay out of the lock screen and notification centre. Repeat with the approval already resolved and with the host offline. OX Mobile should report that it cannot open the approval without presenting a stale decision. See [native production verification](../../mobile-parity.md#production-verification).

## Recording results

Add a row to the table below in the same commit as any fix. Use `pass`, `fail` or `skipped`, and give the reason for anything other than `pass` in Notes.

| Date | OX commit | Tailscale | Host OS | Phone | 1 | 2 | 3 | 4 | 5 | 6 | Notes |
| ---- | --------- | --------- | ------- | ----- | - | - | - | - | - | - | ----- |
