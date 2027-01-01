**English** | [Русский](./README.ru.md)

# Svyaz (Связь)

Svyaz is a lightweight self-hosted messenger with end-to-end encrypted messaging (E2EE), group calls, federation and offline delivery. Run a node on your server with one Rust binary and embedded SQLite. By default the node fetches project news from GitHub. Updates and external push notifications can also contact third parties when enabled.

**[Download the latest release](https://github.com/Thes0ff/svyaz-node/releases/latest)** · [Changelog](./CHANGELOG.md) · [Security](./SECURITY.md) · [MIT](./LICENSE) · [Third-party notices](./THIRD_PARTY_NOTICES.md)

---

## Features

- **Encrypted messaging:** `X25519 + HKDF-SHA256 + XChaCha20-Poly1305`, with `Ed25519` signatures for offline capsules. New accounts, including the first administrator, start in `strict`. Save and confirm the personal recovery key before registration. A password reset restores account access. Losing every device and the key permanently loses old history unless a separate usable backup exists. Existing accounts keep their mode. With opt-in `server` recovery, the node operator can recover the device secret and read messages protected by it. In both modes the node sees identifiers, timestamps and ciphertext sizes.
  Update clients before registering, changing modes or recovering. Keep both keys until a replacement is confirmed. Recovery covers available keys only. Keep other devices and identity snapshots. If a recovery exchange is interrupted, the client verifies the stored package with a fresh `prepare` request and keeps both keys until the result is known. Recovery history keys are stored separately for each node and account. Switching to `strict` cannot erase earlier backups, exports, VM or filesystem snapshots or guarantee removal of SSD remnants. See [recovery limits](SECURITY.md).
- **Direct chats, groups and channels:** replies, edits, reactions, deletion for everyone, local full-text search with morphological analysis, voice messages, video notes and file attachments.
- **One-to-one calls, SFU group calls and guest links:** built-in STUN/TURN and a `str0m` SFU. Guests can join from a browser without registering.
  In a one-to-one audio call, each person can turn their own camera on and off if both clients support this feature and use WebRTC. The experimental native audio engine supports voice only.
- **Federation:** direct messages, groups and calls across servers with trust on first use (TOFU) and access policies (`disabled` / `allowlist` / `blocklist` / `open`).
  Turning federation off hides the remote directory and pauses delivery. Existing direct chats retain their history and queue. Delivery resumes only for permitted nodes. In updated clients, one tick in a cross-node direct chat means the remote node acknowledged the message; two indicate a read receipt. A hidden account disappears after a verified full sync with its home node. Older peers and indirect caches may retain a listing until it expires (24 hours by default).
- **Home nodes behind CGNAT:** start a node on your PC from the desktop app. A bridge (`/bridge/<node_id>/`) can provide internet access without a public IP on the PC or port forwarding.
- **LAN fallback:** discover a trusted home node via mDNS, exchange encrypted text messages when the primary node is unavailable and sync when it comes back online.
- **Experimental Bluetooth Low Energy (BLE) on Android:** relay fragmented `BleCapsule` messages over up to three radio hops (`hop_limit`: `2 → 1 → 0`). The client uses deduplication, a foreground service, exponential backoff and ATT request validation. Relaying requires no contact entry. Reading a message requires an accepted direct chat and verified contact keys. BLE is unavailable in the iOS PWA; native support is planned.
- **Portable identity:** move your identity, keys and contacts to another node with an encrypted snapshot. Check history and attachment availability separately.
- **Administration and branding:** open, invitation-only or closed registration, roles, bans, audit log, terms and privacy documents, custom logo and admin pack import/export.
- **Clients:** Windows and Linux (Tauri v2), Android (APK) and a bundled web client/PWA including Safari on iOS.

---

## Before running a node

**Software author.** The author publishes the source under MIT. The author's legal documents cover only the author's own node `node.svyazmsg.ru`, the website `svyazmsg.ru` and the Boosty token issuance system.

**Node operator.** You are responsible for your server's configuration, data processing and compliance with applicable law. Before opening registration, adapt the [operator templates](docs/legal/operator.md) and review them with counsel in your jurisdiction.

**E2EE limits.** Official channel posts and system events may be plaintext. The server can access audio and video in guest calls (`/join/`) and regular SFU calls without frame-level E2EE. TLS terminates at the bridge when one is used, exposing HTTP headers and session tokens to its operator.

`SVYAZ_E2EE_RATCHET=1` enables experimental v3 messaging and the associated SFU frame encryption profile. Both were opt-in and off by default in v1.0.0. The profile was untested on physical Android devices, WebView2, Safari and Firefox. Native Opus E2EE in `native-call` and federated media key negotiation are unimplemented. There has been no independent cryptographic audit. Until uploads are fully streamed, we recommend a **200 MiB** upload limit.

Set `official_news_enabled=false` to disable signed news downloads from GitHub. See [network connections](docs/network-audit.md), the [pre-release report](LEGAL-RELEASE-REPORT.md) and the [v1.0.0 upgrade guide](docs/releases/v1.0.0.en.md).

**Feedback:** Complaints go to the current node administrator. Bug reports and suggestions go only to the [encrypted developer mailbox](SECURITY.md#developer-mailbox), including from the sign-in screen. Logs are optional and can be previewed. If delivery fails, the client never forwards the report to the node operator. Administrators can disable external submissions with `developer_feedback_enabled=false` (default: `true`).

External delivery requires a build configured with `SVYAZ_DEV_FEEDBACK_URL`, `SVYAZ_DEV_FEEDBACK_KEY_ID` and `SVYAZ_DEV_FEEDBACK_PUBLIC_KEY_B64` (Web/PWA: use the `VITE_DEVELOPER_FEEDBACK_` prefix instead). Setting the corresponding `ENABLED` variable to `false` disables it. Unconfigured builds allow complaints only. Authorized readers can open **Settings → About and support → Developer inbox** on Desktop and select a local key file to decrypt reports from the active node.

## Quick start: run your own server

### Option 1. Your VPS (recommended)

Use Ubuntu or Debian with systemd, OpenSSL 3 and a public IPv4 address (`x86_64` or `ARM64`). Use a signed release with installer version 1.1.0 or later. Before running it with `sudo`, inspect the script and compare its SHA-256 with the verified signed checksum list for the same release. See [SSH, cloud-init, HTTPS and TURN/TLS](docs/deploy-zero-touch.md).

```bash
curl -fsSL https://github.com/Thes0ff/svyaz-node/releases/latest/download/install.sh -o install.sh
sudo bash install.sh --tls domain --domain chat.example.com
```

Without a domain, substitute the server's IP address:

```bash
sudo bash install.sh --tls ip --ip 203.0.113.10
```

Use a private terminal. Within 60 minutes, scan the QR code in the app or paste the one-time link into the connection screen to create the first administrator. Keep the link and terminal screenshots private.

### Option 2. A home server on your PC

1. Download the **Windows desktop** installer from [Releases](https://github.com/Thes0ff/svyaz-node/releases/latest).
2. Choose **Create your own server** on the start screen and use the wizard to start a local node.
3. For internet access without a public IP, connect the node to a bridge in server settings.

### Upgrade an existing node

To move between minor versions (for example, from `0.7.x` to `0.8.0`), run on the server:

```bash
sudo svyaz-update
```

Automatic updates stay on the current minor version.

---

## Install a client

See [GitHub Releases](https://github.com/Thes0ff/svyaz-node/releases/latest) for builds and signed checksums (`SHA256SUMS.txt`, `SHA256SUMS.txt.sig`).

| Platform | Installation |
| :--- | :--- |
| **Windows (x64)** | `Svyaz_*_x64-setup.exe` (NSIS) |
| **Linux (x64)** | `Svyaz_*_amd64.AppImage`, `Svyaz_*_amd64.deb` or the web client/PWA |
| **Android** | `app-universal-release.apk` (Android 9+, `arm64-v8a`) |
| **Web / iOS** | Open your node in a browser and add the PWA to your home screen. BLE is unavailable in the iOS PWA. |

You can also find client downloads at `/download` on a deployed node.

---

## Security and architecture

- **One server binary (`svyaz-server`):** `axum`, `tokio`, embedded SQLite (bundled `rusqlite`), `str0m` SFU, built-in STUN/TURN and adaptive QUIC transport.
- **Node authentication (TOFU):** each node has a persistent Ed25519 identity (`node_id` and key fingerprint). The client verifies the signature on first connection and warns about key changes.
- **Offline relay (`BleCapsule`):** a 34-byte header (version, UUIDv4, `hop_limit`, expiry, `routing_hint`), `X25519 + HKDF-SHA256 + XChaCha20-Poly1305` with `Ed25519` signatures, a 500-capsule queue and deduplication over the last 2,048 IDs. Relays forward without decrypting. Sizes, timing and retransmissions are observable.
- **Passwords and sessions:** `Argon2id` hashing, optional two-factor authentication (TOTP and backup codes), device management and session revocation.
- **Media retention:** configure a disk quota or an age limit for encrypted files. `forever` disables age-based cleanup under the base policy. A separate `media_retention_days` limit still applies when configured. Clients use a size-limited local LRU cache.

### Repository layout

```text
svyaz-node/
├── crates/
│   ├── server/          # HTTP/WS API, SQLite, BlobStore, federation, bridge, administration
│   ├── client-core/     # Local database, E2EE, media cache, sync, BLE queue
│   ├── crypto/          # Messaging and offline cryptography
│   ├── crypto-wasm/     # WebAssembly build for the web client
│   ├── media-sfu/       # STUN/TURN and str0m SFU
│   ├── media-sanitize/  # EXIF/metadata removal and image processing
│   ├── transport/       # Adaptive QUIC transport with BLAKE3 pinning
│   ├── audio-engine/    # Opus, DSP, noise suppression
│   ├── native-call/     # Native desktop voice engine
│   └── shared/          # Protocol types, API/WS contracts, BleCapsule codec
├── apps/client/
│   ├── src-tauri/       # Tauri v2 shell and Android BLE bridge (Ble.kt)
│   └── src/             # React, TypeScript and PWA
├── tools/
│   └── ble-probe/       # Windows BLE relay test tool (bleak)
├── deploy/              # systemd and deployment templates
├── docs/                # Technical docs, iOS CoreBluetooth plan, release notes
└── install.sh           # Linux node installer
```

---

## Build from source

### Requirements

- **Rust** ≥ 1.89
- **Node.js** 22 (as in CI) and **pnpm**
- **Windows:** Visual Studio Build Tools (MSVC), Windows SDK, WebView2 Runtime
- **Optional:** `ffmpeg` on `PATH` for desktop video compression; Android SDK, NDK and JDK 21 for APK builds

### Run and test locally

```bash
# Start the server
cargo run -p messeger-server

# Test the Rust workspace
cargo test --workspace

# Frontend and PWA
pnpm --dir apps/client install
pnpm --dir apps/client test
pnpm --dir apps/client build
pnpm --dir apps/client build:web
```

See `docs/` for subsystem documentation, the offline BLE protocol and plans for iOS CoreBluetooth integration.

---

## Redistribution

Svyaz is distributed under MIT (`Copyright (c) 2026 Thes0ff`). The `Release` workflow packages `LICENSE`, `THIRD_PARTY_NOTICES.md` and the entire [LICENSES directory](LICENSES/README.md) in `svyaz-third-party-licenses-<tag>.zip` alongside binaries and APKs and under `licenses/` in `svyaz-web-dist.tar.gz`. Keep the ZIP with redistributed binaries and APKs. Check the bundle against each build and provide access to corresponding MPL sources, including your modifications.

## Support the project

**[Our Boosty](https://boosty.to/svyaznode)** accepts voluntary contributions toward development and test environments. Contributions are optional for node installation and do not include hosting, setup or maintenance services.

The sidebar button is visible by default. Build the client or PWA with `VITE_SHOW_BOOSTY_SIDEBAR=false` to hide it across all nodes in that build. Settings links remain available.
