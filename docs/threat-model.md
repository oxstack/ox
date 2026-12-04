# OX threat model

This is the baseline for security review of OX. Read it before reporting a
finding. `SECURITY.md` has the rules for reviewers; this file describes the
system those rules apply to.

## What OX is

OX runs stock Codex and Claude Code for one person on machines that person
owns. It is a local relay to model providers, a desktop workbench, a session
host that keeps sessions running, and a phone and multi-host view reached over
the owner's Tailscale network or, when the owner turns it on, by the host's
own key.

OX is a power tool. Its user is a developer who chose to give an agent a shell.
**The user may do anything to their own machine, through OX or through the
agent, and that is the product working.** OX does not protect the user from the
model they chose, from their own instructions, or from the stock clients'
behaviour. Stock Claude Code and Codex in a terminal are the baseline: OX being
as permissive as they are is never a vulnerability.

What OX must not do is act against its user on its own: leak a secret, send
data somewhere the user did not choose, let someone who is not the user in, or
install code that is not ours.

## Who is trusted

| Party | Trust |
| --- | --- |
| The local user, and any process running as that user | Fully trusted. A same-user process can read files and keys and act as the operator on the host socket, including answering pending approvals. |
| The model and the agent | Trusted as much as the user's chosen permission mode says. Their actions are the user's actions. |
| A paired device (phone, desktop, worker host) | Trusted as the user, within the grants the user gave that device. |
| The user's Tailscale network | Trusted to deliver the identity of the tailnet user. Not trusted alone: a request also needs a paired device's cookie and signature. |
| iroh relays and address lookup (Number 0's public service by default) | Not trusted with content. They carry traffic that is encrypted end to end to the host's key and cannot read or alter it. They see network addresses, which keys connect and how much. They can refuse service. |
| The model provider a key was saved for | Trusted with that key and the prompts sent to it. |
| Other local users, other tailnet users, the public internet | Not trusted. |
| GitHub releases of `oxstack/ox` | Trusted as the source of updates, together with the signature check on macOS. |

## What we protect

1. **Provider API keys and subscription sign-ins.** They cost money and give
   access to the user's accounts.
2. **Pairing credentials and device keys.** They are the user's identity
   towards a host.
3. **The update channel.** It installs code.
4. **Prompts, replies, file contents and terminal output.** They leave the
   machine only for the provider the user chose, or a host the user paired.
5. **The release signing keys**, which live in the CI environment
   `apple-release` and nowhere else.

## The boundaries, and what holds them

### Provider keys

- Saved keys are in `ox-api-keys.json` under the Codex home, mode 0600, owned
  by the user, opened without following links. Each key is bound to the
  provider URL it was saved for and is sent only there.
- Keys are taken out of the stock client's environment. Error text that goes
  back to a client has secrets replaced. OX has no telemetry and keeps no log
  of prompts or replies.
- The phone and web views see a key's name and whether it is set, never its
  value. They can replace a key; they cannot read one.
- Known limit: a key supplied through an environment variable is not bound to
  a URL. It is used for whatever URL the provider entry names.

### Copying keys to another host

- Only a paired operator device can start it, with a signed request. The user
  reviews the destination, the key names and what would be replaced, and the
  send is refused if anything changed since the review.
- A destination named by its key (`iroh://…`) has no tailnet owner to check.
  The invitation the operator carried from that host names it, as it does for
  a host paired from the desktop.
- A destination added from the web view by its Tailscale address must be an
  untagged machine of the same Tailscale user. A host already paired from the desktop can be chosen
  without that check: the paired operator is trusted to pick the recipient.
  A tagged machine is refused by the direct path and names its tag in the
  error, because Tailscale cannot say which person owns a tag.
- The receiver can use the keys and incur charges. That is stated to the user.

### Pairing and devices

- An invitation is a one-time code, valid for five minutes. The device proves
  a P-256 key and gets a host-only, HTTP-only cookie. Sensitive requests are
  signed with a fresh single-use nonce.
- By default an invitation is redeemable by any Tailscale login that Serve
  authenticated on the receiving host's origin, and the login that redeems it
  becomes the device's identity for every later request. That is what makes a
  tagged machine pairable: it belongs to a tag, not a user, so binding its
  invitation to "its" login would admit nobody. The one-time code, its five
  minute life, the loopback listener and the tailnet's own ACL remain the
  gate. `ox host pair --for LOGIN`, an invitation minted by a paired device,
  and the phone's "Pair another device" all bind one login when the operator
  wants that stronger rule.
- On the host's own key there is no Tailscale login. An invitation or window
  made for the key is redeemable only on the key, and one made for Tailscale
  logins only through Serve. Every device paired on the key shares one fixed
  identity, so what tells them apart is each device's own credential and
  signing key. Anyone who learns the key can reach the pairing routes; the
  one-time code, its five minute life, and the operator's acceptance of a
  window request remain the gate.
- A pairing window is the alternative to carrying a code: the operator opens
  it on the host (desktop, phone or `ox host pair --window`) for five
  minutes, and a device that reaches that origin may ask to pair meanwhile.
  The window is only the advertisement. Asking registers nothing: the request
  waits for the operator on that host to accept it, in the desktop, on a
  paired phone or with `ox host approve`, and only that decision creates the
  device. A process that can reach the loopback port therefore cannot admit
  itself, with or without a window open. It closes on its own after five
  minutes or eight devices, when the operator closes it, on a restart, or
  when remote access or the Serve origin changes. `--for LOGIN` narrows who
  may ask.
- Device keys are non-extractable in the browser, in the Secure Enclave or
  Keychain on macOS, and in Secret Service or a 0600 file on Linux.
- OX Mobile generates a software P-256 signing key. Its saved credential
  contains that private key, the paired origin and the host's session token.
  On iPhone, OX stores it as an app-scoped generic password in the iOS
  Keychain with WhenUnlockedThisDeviceOnly protection.
  On Android, OX uses a 0600 file in the app's UID-private internal storage
  and excludes the credential directory from cloud backup and device transfer. Phone signing keys are
  loaded into the app process to sign requests. A compromise that can read
  the app's protected storage or memory can recover the credential and act
  within that pairing's grants until the host revokes or expires it.
- Revoking a device removes its record and closes its live sockets and
  terminals. Phone and desktop pairings expire after 30 days unused.

### What is reachable from where

- With `ox host pair --iroh` or `ox host iroh on`, the host also answers on
  its own key over QUIC (iroh), reachable from other networks. That door
  serves only the API, never the browser client, and takes no identity from
  any header. The connection is encrypted and authenticated end to end to the
  host's key, which the paired device pinned from the invitation. The key is
  in `iroh-key.json` in the host's state directory, mode 0600. `ox host iroh
  off` closes the door; devices paired on it stop working until it is on
  again. It is off until the user turns it on.
- The relay, gateway and host web server bind their TCP listeners to loopback.
  Tailscale Serve targets a Unix socket in an owner-private directory. The host uses its state directory when the socket path fits, or a private per-user directory under `/tmp` for long paths.
  Existing TCP mappings migrate on startup or through Remote access when
  Tailscale needs sudo. The legacy mapping requires migration to protect a stopped host.
- The host web server is published only through Tailscale Serve. OX refuses
  Tailscale Funnel, so nothing is reachable from the public internet. Requests
  must carry the Serve origin and exactly one Tailscale login.
- The relay uses a random token for each launch. The shared gateway uses one
  static key for all its routes; who can reach it is the tailnet's decision.

### What a paired device can do

- Send prompts, stop, fork and rename sessions, answer approvals, change a
  session's permission mode, and start workers and handoffs.
- Open a terminal on the host only if the user granted that device terminal
  access, which is off by default. Each terminal start is previewed and
  confirmed.
- Change host settings with a signed request.

A paired device doing any of this is the user acting remotely.

### Permission modes

- Modes are read, write, classifier and YOLO, mapped to the stock clients' own
  presets. OX adds no restriction to a session beyond the stock client's.
- An agent’s launches are bounded by its active session and recorded grant.
  The operator can explicitly start or raise a worker above the parent’s mode.
  Linked hosts also apply their own grants.
- Starting a worker in YOLO needs the operator's confirmation, a standing
  grant, or a host policy the user set. Guards of this kind are settings.

### Updates and installation

- Downloads come only from GitHub's release hosts, and are checked against the
  published SHA-256.
- On macOS a build signed with our Developer ID accepts only updates and
  installer packages signed by the same team. `OX_ALLOW_UNSIGNED=1` or
  `--allow-unsigned` turns that off; it is the user's choice.
- Known limit: on Linux the only check is the SHA-256, which comes from the
  same place as the download.

### Native approval push relay

The pilot uses outbound HTTPS from an opted-in OX host to a relay. The host
authenticates each device using its existing pairing and keeps the approval
record and the authority to decide it. The relay authenticates the sending
host with a separate credential scoped to that host and treats request
headers and bodies as untrusted.

- Enrollment binds the provider routing token to the authenticated host and
  paired installation. Unpairing revokes the binding and cancels queued work
  for it. A new token starts a new generation. The relay checks registration
  state, generation and event expiry again before dispatch.
- The relay holds routing tokens, opaque installation and event references,
  and delivery timestamps and status. APNs and FCM receive the routing token,
  a fixed generic alert and an opaque event reference. For current
  installations they also receive an opaque pairing hint derived from the
  installation ID. It is stable for an enrollment and can link its alerts.
  Session titles, prompts, commands, decisions and pairing keys stay on the
  paired path.
- A notification tap fetches the current approval from the paired host. An
  alert can arrive twice, after revocation or after resolution because the
  provider may already have accepted the send. The host checks the pairing
  and current request before showing or acting on it. A relay or provider
  outage may delay the alert. The paired app can open pending approvals
  directly over the existing connection.
- The pilot uses dedicated APNs and FCM credentials for the app builds they
  serve. These are separate from the Apple distribution identity, App Store
  Connect upload key and OX host credentials. The relay sends only to the
  configured providers. Self-operated relays use credentials authorized for
  their installed builds.
- Access to the relay datastore, its WAL and backups exposes routing tokens
  and delivery metadata. Keep them on a private volume with restricted
  backups and purge retired data. The relay can suppress or send misleading
  alerts if compromised. The phone and host still authenticate each other
  for approval access and decisions.

A host uses the stateless push worker, by default the built-in one, unless its
configuration names a relay with a credential or turns native push off
(`ox host push off`). It contacts the worker only for a phone that turned
alerts on.

- The worker keeps no registration, host identity or delivery record. It
  holds the APNs key and, in a key-value store, the current APNs provider
  token. It sees a phone's routing token for the length of one request.
- It takes no host credential: the routing token is the capability. Whoever
  holds a phone's token can send that phone the fixed generic alert, at the
  rate the operator's limit allows. The alert text cannot be chosen by the
  caller, and a tap still fetches the approval over the paired path.
- Revocation is the host deleting the routing token. Nothing remains at the
  worker to revoke or to leak.
- The host associates each routable session alert's random reference with
  its recipient, exact route and thread in a bounded in-memory cache. The
  address is available through a signed lookup by that same paired phone
  while its enrollment is active and the reference is current. The worker
  receives the reference without the route or thread.

### Live Activity completion

- The iPhone must opt in to show status for one conversation. It creates a
  Live Activity and shares that activity’s routing token in a signed settings
  request to the paired host. The host checks the live turn and keeps the
  token and exact scope, thread, and turn in memory. This is separate from
  the phone’s notification enrollment.
- The host can send a confirmed running or approval phase for that exact turn
  and one completion when it ends. It rechecks the active pairing and the
  configured OX relay before sending. The worker gets only that activity’s
  token, a short expiry and the phase on an update. The APNs payload carries no
  conversation address. The token can update or end the display and grants no
  session or approval access.
- Stopping the activity ends it locally and clears its matching host binding,
  including authorization for a queued completion. A request already handed
  to the relay can still finish. A host restart discards in-memory bindings.
  An offline host or relay can leave a stale display until iOS retires it.

### The release pipeline

- The signing certificate and the App Store Connect key are in the
  `apple-release` environment. CLI signing, desktop signing, mobile signing/upload and the read-only TestFlight status workflow enter it.
- Which branches and tags may enter that environment, and who may create `v*`
  tags, are repository settings.
- Merging by itself uses `AUTO_QUEUE_TOKEN`, a token of the maintainer. Only
  `auto-queue.yml` names it. That workflow runs `main`'s copy of itself and
  of its script, checks out no pull request code, and starts only for the
  maintainer's own pull requests from this repository.
- A pull request merges by itself only after the reviewer app has finished a
  review of its head commit. The app is matched by its exact account and
  type, and the merge is bound to the commit that was judged.

## Not threats

Do not report these. They are the product, or a decision already made.

- The agent or the user runs a destructive or dangerous command.
- OX does not ask for confirmation where stock Claude Code or Codex would not.
- A session runs in YOLO because the user, or a host policy the user set,
  chose it.
- A process running as the same local user reads OX's files, sockets or keys.
- A paired device, within its grants, controls sessions or changes settings.
- The user copies keys to a host they paired, or turns off the signature rule.
- The shared gateway has one key for everyone who can reach it.
- Prompts and files go to the provider the user configured.
- A provider key in a 0600 file is not encrypted at rest.
- Session titles are visible to the push service in encrypted form.

## Threats

Report these.

- A provider key, a subscription token, a pairing token, a device key or the
  gateway key reaches a log, an error message, a client's environment, the
  phone or web view, a push payload, or any host other than the one it was
  saved for.
- A key bound to one provider URL is sent to another URL, including after a
  settings change made from a paired device.
- On the host's own key, anyone without a device paired on that key reaches
  a session, a terminal or the settings; a header names an identity there; a
  device paired through Tailscale is accepted there, or the reverse; or the
  door answers while it is turned off.
- Anyone who is not the user's Tailscale login with a paired device reaches a
  session, a terminal or the settings. This includes a request arriving through
  Funnel, with a forged or duplicated identity header, or from another local
  user.
- A revoked or expired device keeps working, or a signed request can be
  replayed.
- A device gets a terminal without the terminal grant, or a worker gets more
  access than the session that started it.
- A worker tool allows an agent to answer its own approval or YOLO request, or read
  another user's or another chain's sessions.
- An update or install accepts code that fails its checksum, or on a signed
  macOS installation code that is not signed by our team, without the user
  having set the override.
- A file holding a secret is created with group or other permissions, or
  through a link someone else controls.
- A workflow change lets a job that runs third-party code, or a pull request
  from outside, read the signing secrets or the auto-queue token.
- A pull request merges by itself on the word of anyone but the reviewer app:
  a comment from another account is taken as a finished review, a commit
  pushed after the review is merged, or a lookup that failed is read as
  "nothing blocking".
- Prompts, replies, file contents or terminal output are sent anywhere the
  user did not configure.
