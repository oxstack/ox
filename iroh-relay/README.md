# OX iroh relay

An [iroh relay](https://docs.rs/iroh-relay) helps a phone and an OX host find a
direct path to each other, and carries their traffic when no direct path
exists. The traffic is encrypted end to end between the two devices; the relay
sees who is connected and how much they send, never the content.

These files set up one relay on a small Debian 13 server. An OX host uses it
as its home after `ox host relay set https://<hostname>`; without that, OX uses
iroh's public relays. [Own iroh relay](../docs/configuration.md#use-your-own-iroh-relay)

## What you need

- A Debian 13 server with a public IPv4 address, created with your SSH key.
  1 GB of memory runs the relay; building it on the server needs about 4 GB.
- A DNS name for it, pointing straight at the server. On Cloudflare the
  records must be **DNS only**: a proxied record sends the traffic through
  Cloudflare, blocks the relay's own certificate and drops its UDP port.

## Set up

Copy this folder to the server and run, as root, with the `iroh-relay`
version from `app/Cargo.lock`. Run from a checkout, the script reads that
version itself.

```sh
IROH_RELAY_VERSION=1.6.0 RELAY_HOSTNAME=relay-hel1.oxstack.eu ACME_CONTACT=you@example.org ADMIN_USER=oscar sh setup.sh
```

The script can be run again at any time. It:

- installs every Debian update, and turns on daily automatic updates with a
  reboot at 04:00 when one is needed;
- creates `ADMIN_USER` with root's SSH keys and sudo, then turns off root and
  password login. Log in as that user before you close the root session;
- opens TCP 22, 80 and 443 and UDP 7842 in the server's firewall and closes
  the rest;
- builds `iroh-relay` at that version and runs it as the `iroh-relay`
  service, which gets its own Let's Encrypt certificate.

If the provider has its own firewall, give it the same four inbound rules.

| Port | For |
|---|---|
| TCP 22 | SSH |
| TCP 80 | Certificate issuance and the captive-portal check |
| TCP 443 | The relay |
| UDP 7842 | QUIC address discovery, which lets devices find a direct path |

## Check it

```sh
systemctl status iroh-relay
journalctl -u iroh-relay -n 50
curl -s 127.0.0.1:9090/metrics | grep relayserver_accepts_total   # stays 0 while closed
curl -s -o /dev/null -w '%{http_code}\n' https://relay-hel1.oxstack.eu/   # 200
```

The log shows TLS handshake errors for the first seconds after the first
start, until the certificate is issued.

## Update the relay

Debian updates itself. The relay does not: its version follows the iroh
version in `app/Cargo.lock`. After an iroh upgrade in the apps, run the script
again with the version now in that file. The script only rebuilds when the
installed relay differs from it.

## Limits

- The relay starts closed: `access = { allowlist = [] }` in `config.toml` refuses
  every endpoint. To admit OX hosts and devices, replace it with the
  [relay gate](../relay-gate/README.md#v1admit-the-relays-question)'s hook,
  `access = { http = { url = "https://<gate host>/v1/admit" } }`, and give the
  relay the hook token in `IROH_RELAY_HTTP_BEARER_TOKEN`. A refused endpoint
  simply never comes online on it.
- There is no monitoring or alert when the relay is down.
- The server keeps no state worth backing up: a new one is ready after one
  run of the script and a DNS change.
