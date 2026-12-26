# Third-party notices

Svyaz is licensed under the MIT License; see [`LICENSE`](LICENSE). Its Rust
workspace and frontend use third-party dependencies. This notice covers those
dependencies, not the Svyaz project license.

See the [license bundle and versioned MPL source downloads](LICENSES/README.md).

## Dependency license inventory

Selected resolved versions (workspace, separate `crates/crypto-wasm` graph
and client, 2026-12-26). SPDX `OR` offers alternatives; `AND` requires both.

| Component | License |
| --- | --- |
| vodozemac 0.11.2 (Olm/Megolm, native and WASM), cpal 0.17.3 | Apache-2.0 |
| str0m 0.26.0, str0m-proto 0.8.0, str0m-rust-crypto 0.7.0 | MIT OR Apache-2.0 |
| unsafe-libopus 0.2.0, curve25519-dalek 5.1.0, ed25519-dalek and x25519-dalek 3.0.0 | BSD-3-Clause |
| argon2 0.5.3, hkdf 0.12.4/0.13.0, sha2 0.10.9/0.11.3, chacha20poly1305 0.10.1/0.11.0, zeroize 1.9.2 | MIT OR Apache-2.0 |
| blake3 1.8.9 | CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception |
| ring 0.17.14 | Apache-2.0 AND ISC |
| rustls 0.23.48 | Apache-2.0 OR ISC OR MIT |
| webpki-root-certs 1.0.12, webpki-roots 0.26.11/1.0.12 | CDLA-Permissive-2.0 |
| quinn 0.11.12, image 0.25.10, tauri 2.13.0, wasm-bindgen 0.2.130 | MIT OR Apache-2.0 |
| axum 0.8.9, tokio 1.54.1, rusqlite 0.44.0 | MIT |
| attohttpc 0.30.1, cssparser 0.38.0, cssparser-macros 0.7.1, dtoa-short 0.3.5, option-ext 0.2.0, selectors 0.41.0 | MPL-2.0 |
| react and react-dom 18.3.1, qrcode 1.5.4, vite 6.4.6, @vitejs/plugin-react 4.7.0 | MIT |
| @tauri-apps/api and @tauri-apps/cli 2.13.0 | Apache-2.0 OR MIT |
| typescript 5.9.3 | Apache-2.0 |
| @resvg/resvg-js 2.6.2 (development) | MPL-2.0 |

The vendored [str0m-rust-crypto](crates/third-party/str0m-rust-crypto/Cargo.toml)
by Martin Algesten is from [str0m](https://github.com/algesten/str0m).
Local change: dimpl uses rust-crypto; DTLS certificates use rcgen with ring.
Keep the upstream attribution and change description with the copy.

These terms allow coexistence with MIT project code subject to their own
conditions. For r-efi 5.3.0/6.0.0 use the MIT alternative. For binary releases
include original license and copyright texts, BSD disclaimers, Apache 2.0
license, applicable NOTICE files and modification notices, and the data
license for bundled roots. For MPL-covered files distributed in executable
form, make their corresponding source (including modifications) available
under MPL 2.0 and tell recipients how to obtain it. Check the actual shipped
artifacts per target. This selected inventory alone is insufficient as a
redistribution bundle. Upstream sources: `https://crates.io/crates/NAME/VERSION`
and `https://www.npmjs.com/package/NAME/v/VERSION`.

The dependency graph is platform- and feature-dependent. The checked-in Cargo
manifests and frontend package manifest are the source of the dependency
versions. License metadata was inspected with `cargo metadata --offline` and
`pnpm licenses list`. The dependency graph reports licenses including:

- Apache License 2.0 (`Apache-2.0`)
- MIT License (`MIT`)
- BSD licenses (`BSD-2-Clause`, `BSD-3-Clause`)
- Mozilla Public License 2.0 (`MPL-2.0`)
- ISC License (`ISC`)
- Unicode License 3.0 (`Unicode-3.0`)
- Zlib License (`Zlib`)
- Creative Commons Zero 1.0 (`CC0-1.0`)
- Unlicense (`Unlicense`)
- Blue Oak Model License 1.0.0 (`BlueOak-1.0.0`)
- Apache-2.0 with LLVM exception (`Apache-2.0 WITH LLVM-exception`)

Some dependencies offer a choice of licenses (for example, `MIT OR
Apache-2.0`); the applicable choice and terms are those stated by the
dependency's own license files. Frontend development dependencies are included
in the `pnpm licenses list` inventory as well.

## Notices and source

Each third-party component remains subject to its own copyright and license.
Retain the applicable copyright notices and license texts when redistributing
those components. Their source distributions and license files can be
identified from the package/version entries in Cargo metadata and the pnpm
license inventory. No third-party copyright ownership is claimed by this
document.
