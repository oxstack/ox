# OX Mobile privacy policy for iOS

Effective December 4, 2026.

OX Mobile lets you use coding sessions on an OX host that you or your organization operates. This policy explains what the iPhone app, the paired host and the optional OX notification service do with your information.

## Pairing and conversations

When you pair, the app sends the device name or model available from iOS and a public signing key to the host. The host stores the pairing date and the time of recent use. The app reports its platform and version when pairing and when authenticating. The host operator can change the displayed device label. The host uses pairing records to recognize authorized devices and check their requests. Your iPhone saves the host address, session credential and private signing key in the iOS Keychain with device-only protection. The app reaches the host by the host's own key. The connection is encrypted end to end between your iPhone and the host. To find the host and to carry traffic when a direct path is not possible, the app uses relay and address lookup servers operated by Number 0 (iroh). They receive your network address and the host key you connect to, and they cannot read what is sent. A host operator can choose their own relay instead. The app then also connects to that relay, and before pairing with that host it asks the relay's gate, named by the host, to admit the app's relay key; the relay and gate receive your network address and that key. The app keeps the relay key in its private storage, excluded from backups. To let the OX relay carry its connections, the app also proves to the OX relay's gate with Apple App Attest that it is the genuine OX app, and asks the gate to admit its relay key and the keys of the hosts it is paired with. The gate receives your network address, an App Attest key identifier and attestation from Apple, and those keys; it does not record which device asked for which key.

The app sends the host the messages, attachments you select from Photos or Files, approval decisions and settings you submit. If you open a host terminal, it sends your commands and displays the output. The host maintains project and session history and returns it to authorized devices. The host retains uploaded documents in its private storage so the agent can read them in later turns. The coding tools, model providers and other services configured on the host may receive messages, files or tool requests needed to carry out your instructions. Their operators' policies apply to the data they receive.

If you enter a provider key, the phone sends it to the paired host for storage and use. If you confirm a transfer of selected keys, the destination host receives copies. Removing a phone pairing does not remove those copies or cancel access at the provider.

## On your iPhone

OX Mobile saves preferences and text drafts on your device so you can resume a conversation. The private draft file is excluded from iOS backup. Selected attachments are held separately from saved text drafts. The app uses the camera to read a pairing QR code when you choose to scan one. You can also paste an invitation link. When a protected action requests Face ID or your passcode, iOS performs the check and gives the app the result.

## Optional notifications

If you turn on alerts for a host, iOS supplies an Apple Push Notification service (APNs) device token. Your host stores the token for that pairing. With the default OX relay, the host sends the token, alert type, expiry time, an opaque event reference and, when available, a pairing hint to a Cloudflare Worker. The worker uses the host's network address for rate limiting and asks Apple to deliver a fixed message such as “OX needs your approval.” The worker code does not save device tokens or delivery records. Conversation text, project paths and commands are excluded from the notification. Opening an approval or question retrieves the details from your paired host.

A host operator can choose a different relay. The OX self-operated relay stores device registrations and delivery status in its own database. Its operator controls that database, its backups and retention. Apple delivers iOS notifications in either configuration. [OX notification settings and relay options](mobile-push-relay-host.md)

## Your choices and deletion

- Turn off alerts for a pairing in **Host settings → Notifications**. If the host is offline, reconnect and use **Check again** so it can finish unenrolling the phone. You can also change notification permission in iOS Settings.
- Choose **Remove paired host** in OX Mobile to remove that pairing credential and its saved drafts from the phone. Revoke a device on the host to end its access there.
- The host operator controls session files, runtime history and backups. Contact that operator to request access to or deletion of host-held data. For information sent to a model provider, use that provider's privacy controls. Revoke a provider key at the provider if you want it to stop working on every host.

## Questions

The iOS app does not send conversations to an OX advertising or analytics service. If you send feedback through TestFlight or open a GitHub issue, the OX maintainers receive the information you choose to share through that service.

For a general privacy question, contact the OX maintainers through the [OX issue tracker](https://github.com/oxstack/ox/issues). Issues are public. If a question involves personal information, request a private follow-up and keep those details out of the issue. Use the repository's [private vulnerability reporting instructions](../SECURITY.md#reporting-a-vulnerability) for a security concern.
