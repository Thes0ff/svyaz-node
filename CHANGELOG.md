**English** | [Русский](./CHANGELOG.ru.md)

# Svyaz changelog

Highlights by tag, newest first. Follow a version for release notes, upgrade instructions and known limits. See [GitHub Releases](https://github.com/Thes0ff/svyaz-node/releases) for downloads.

## 1.3.0 — unreleased draft

Draft notes for the upcoming release; the tag and release notes are not published yet.

- **Federation (Stage A):** signed directory snapshots are bound to the request nonce and reconciled by the node, while merge-only compatibility with older nodes is kept. `POST /api/federation/delivery` reports authenticated delivery states for outgoing messages. On the first policy update, previously approved `allowed` nodes are transferred into `allow` rules once; later policy saves do not restore removed rules. Denied outbox events are paused.
- **Strict recovery (Stage B):** new accounts, including the first administrator, start in `strict`. Verified multi-device recovery packages use the `v2` format and remain readable in the `v1` format. Rotation is atomic; switching to `strict` clears `identity_backup` and requests SQLite/WAL cleanup. Old backups, filesystem or VM snapshots, active readers and SSD remnants are not guaranteed to be erased. Legacy clients `1.2.7` receive `HTTP 426` for registration, initial setup, recovery management and recovery-by-key operations. E2EE protects message contents, while TLS protects only the transport.
- **2FA and password reset:** the 2FA challenge is preserved on an identity conflict, and the client shows a warning after a password reset to keep the recovery key and devices.
- **Rollback warning:** after a node has stored `v2` recovery packages, rolling the server back to a version that does not understand `v2` is dangerous and can invalidate recovery packages under the old procedure.

## 1.x

- [v1.2.7](./docs/releases/v1.2.7.en.md) — Messages keep blank lines and indentation, and copying text in Chromium and Edge no longer adds line breaks. A blank line separates official news headlines from the post body.
- [v1.2.6](./docs/releases/v1.2.6.en.md) — Send 2–10 photos and videos together as an album in chats and channel comments. Albums share a caption, and you can retry each tile independently or browse loaded items in Lightbox.
- [v1.2.5](./docs/releases/v1.2.5.en.md) — Bug reports and suggestions go to an encrypted developer mailbox. Complaints stay with the node administrator. Desktop adds a reader inbox, and users can preview filtered logs before attaching them.
- [v1.2.4](./docs/releases/v1.2.4.en.md) — User and directory searches now ignore case in Latin and Cyrillic text. Fixed invitations from the directory and kept remote accounts that differ only by case separate in search results.
- [v1.2.3](./docs/releases/v1.2.3.en.md) — Deferred media downloads now show progress and the decryption stage. You can retry failed downloads, and finishing a download no longer switches chats.
- [v1.2.2](./docs/releases/v1.2.2.en.md) — Added camera controls in compatible one-to-one WebRTC audio calls, per-participant volume and recent nodes. Direct chats and profiles now display saved display names instead of usernames, while keeping usernames for search and contact export.
- [v1.2.1](./docs/releases/v1.2.1.en.md) — Fixed Android crashes when opening or sharing downloads. Added MIME type fallback and localized errors.
- [v1.2.0](./docs/releases/v1.2.0.en.md) — Added English and Russian language selection, localized installers and language preferences for APNs notifications.
- [v1.1.0](./docs/releases/v1.1.0.en.md) — Added HTTPS for public IPv4, TURN over TLS, SSH setup and cloud-init. Setup tokens expire after 60 minutes.
- [v1.0.1](./docs/releases/v1.0.1.en.md) — Added chat drag and drop. Fixed desktop updates, SSH deployment and Android package signing.
- [v1.0.0](./docs/releases/v1.0.0.en.md) — Added chunked attachment uploads and separate document confirmations. Experimental v3 messaging and SFU frame encryption are off by default.

## 0.x

- [v0.8.1](./docs/releases/v0.8.1.en.md) — Redesigned settings with search and fixed home node startup in protected Windows directories.
- [v0.8.0](./docs/releases/v0.8.0.en.md) — Added LAN/mDNS fallback and experimental Android BLE messaging.
- [v0.7.1](./docs/releases/v0.7.1.en.md) — Improved connection diagnostics, version checks and node updater rollback handling.
- [v0.7.0](./docs/releases/v0.7.0.en.md) — Required encrypted envelopes in unofficial chats. Raised minimum Rust to 1.89. Upgrade from 0.6.x manually.
- [v0.6.9](./docs/releases/v0.6.9.en.md) — Moved WebSocket authentication to the first frame and added session token hashing. Upgrade server and clients together.
- [v0.6.8](./docs/releases/v0.6.8.en.md) — Added permission guidance and Android incoming call notifications.
- [v0.6.7](./docs/releases/v0.6.7.en.md) — Added home node Wi-Fi pairing by QR code and local connection diagnostics.
- [v0.6.6](./docs/releases/v0.6.6.en.md) — Added cosmetic supporter badges, frames and acknowledgments.
- [v0.6.5](./docs/releases/v0.6.5.en.md) — Added signed project news and optional nightly server patch updates.
- [v0.6.4](./docs/releases/v0.6.4.en.md) — Fixed external update links on Android and rebuilt WASM.
- [v0.6.3](./docs/releases/v0.6.3.en.md) — Fixed recovery, trust checks, synchronization and installation rollback.
- [v0.6.2](./docs/releases/v0.6.2.en.md) — First public release: self-hosted messaging, calls, home nodes and Linux installer.
