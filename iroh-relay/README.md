# OX iroh relay

An [iroh relay](https://docs.rs/iroh-relay) helps a phone and an OX host find a
direct path to each other, and carries their traffic when no direct path
exists. The traffic is encrypted end to end between the two devices; the relay
sees who is connected and how much they send, never the content.

These files set up one relay on a small Debian 13 server. OX uses the
Helsinki relay for admitted hosts by default. Use
`ox host relay set https://<hostname>` to choose your own relay.
[Own iroh relay](../docs/configuration.md#use-your-own-iroh-relay)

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
IROH_RELAY_VERSION=1.7.0 RELAY_HOSTNAME=relay-hel1.oxstack.eu ACME_CONTACT=you@example.org ADMIN_USER=oscar sh setup.sh
```

The script provisions a fresh machine. It:

- installs every Debian update, and turns on daily automatic updates with a
  reboot at 04:00 when one is needed;
- creates `ADMIN_USER` with root's SSH keys and sudo, then turns off root and
  password login. Log in as that user before you close the root session;
- opens TCP 22, 80 and 443 and UDP 7842 in the server's firewall and closes
  the rest;
- builds `iroh-relay` at that version with AWS-LC and runs it as the `iroh-relay`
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

Upgrade the relay first, then roll out OX hosts, desktops and phones
independently. Iroh 1.7 prefers the hybrid X25519 + ML-KEM-768 key exchange.
Mixed versions can still use X25519. The phone-to-host exchange becomes
hybrid once both endpoints upgrade, even when they communicate through a
relay. The endpoint-to-relay HTTPS exchange becomes hybrid once both sides
of that connection upgrade. Endpoint identities and saved pairings carry
over. [Iroh 1.7 release notes](https://www.iroh.computer/blog/iroh-1-7-0)

Use the version in `app/Cargo.lock`. For Helsinki's ARM64 Linux relay, stage
the official AWS-LC-enabled binary after verifying its archive against the
digest published with the [GitHub release](https://github.com/n0-computer/iroh/releases/tag/v1.7.0).
On x86-64, use the corresponding x86_64 asset and its published digest.

```sh
version=1.7.0
asset="iroh-relay-v${version}-aarch64-unknown-linux-musl.tar.gz"
gh release download "v$version" -R n0-computer/iroh --pattern "$asset"
printf '%s  %s\n' 20ce9b66f2f288e6c7ae7debd3db798c9ae0d3a6d2ed3d16d7ef825377062171 "$asset" | sha256sum -c
```

After the checksum passes, extract the archive and copy its `iroh-relay`
binary to the server. The binary-only switch preserves the admission hook,
service environment, and certificate state. `setup.sh` writes the initial
closed configuration, so use the steps below for an existing relay.

On the relay server, from the directory containing the verified binary:

```sh
./iroh-relay --version  # expect iroh-relay 1.7.0
sudo cp -p /usr/local/bin/iroh-relay /usr/local/bin/iroh-relay.previous
sudo install -m 755 ./iroh-relay /usr/local/bin/iroh-relay.next
sudo mv -f /usr/local/bin/iroh-relay.next /usr/local/bin/iroh-relay
sudo systemctl restart iroh-relay
```

Check the journal and HTTPS endpoint. With an OpenSSL build supporting
`X25519MLKEM768`, verify HTTPS using each group individually. Check that a
paired device can reach its host over the relay and that the gate still
refuses a key without admission. The restart briefly drops relay connections.

```sh
for group in X25519MLKEM768 X25519; do
  openssl s_client -brief -verify_return_error -verify_hostname relay-hel1.oxstack.eu \
    -connect relay-hel1.oxstack.eu:443 -servername relay-hel1.oxstack.eu \
    -tls1_3 -groups "$group" </dev/null || break
done
```

If the checks fail, restore the saved binary and restart:

```sh
sudo install -m 755 /usr/local/bin/iroh-relay.previous /usr/local/bin/iroh-relay.next
sudo mv -f /usr/local/bin/iroh-relay.next /usr/local/bin/iroh-relay
sudo systemctl restart iroh-relay
```

## Limits

- The relay starts closed: `access = { allowlist = [] }` in `config.toml` refuses
  every endpoint. To admit OX hosts and devices, replace it with the
  [relay gate](../relay-gate/README.md#v1admit-the-relays-question)'s hook,
  `access = { http = { url = "https://<gate host>/v1/admit" } }`, and give the
  relay the hook token in `IROH_RELAY_HTTP_BEARER_TOKEN`. A refused endpoint
  simply never comes online on it.
- There is no monitoring or alert when the relay is down.
- When replacing the server, carry over the admission configuration, hook
  token and certificate cache before switching DNS.
