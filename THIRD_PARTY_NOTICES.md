# Third-party notices

Svyaz is licensed under the MIT License; see [`LICENSE`](LICENSE). Its Rust
workspace and frontend use third-party dependencies. This notice covers those
dependencies, not the Svyaz project license.

See the [license bundle and versioned MPL source downloads](LICENSES/README.md).

## Dependency license inventory

Selected resolved versions (workspace, separate `crates/crypto-wasm` graph
and client, 2026-12-28). SPDX `OR` offers alternatives; `AND` requires both.

Desktop packages include the server sidecar and its dependencies, including
attohttpc 0.30.1 (MPL-2.0). Runtime entries depend on target and features.
CI still needs to check the actual linked contents of each binary and WASM
module against both Cargo lockfiles (cargo-deny/cargo-about plus artifact
inspection), and audit the 71 platform-specific JS packages missing locally
on the relevant runners.

### Runtime / bundled

| Component | License and notices |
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
| attohttpc 0.30.1, cssparser 0.38.0, dtoa-short 0.3.5, option-ext 0.2.0, selectors 0.41.0 | MPL-2.0 |
| react and react-dom 18.3.1, qrcode 1.5.4 | MIT |
| @tauri-apps/api 2.13.0 | Apache-2.0 OR MIT |
| datasketches 0.5.0 | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt), [datasketches-0.5.0-NOTICE.txt](LICENSES/datasketches-0.5.0-NOTICE.txt) |
| dpi 0.1.2 | Apache-2.0 AND MIT — [Apache-2.0.txt](LICENSES/Apache-2.0.txt), [dpi-0.1.2-LICENSE-LIBM-MIT.txt](LICENSES/dpi-0.1.2-LICENSE-LIBM-MIT.txt) |
| flagset 0.4.7, sync_wrapper 1.0.3, tao 0.38.0, prost 0.14.6 | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| sketches-ddsketch 0.4.2 (Copyright 2019 Mike Heffner) | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| matrix-pickle 0.2.3, pageant 0.2.5, russh 0.66.2, russh-cryptovec 0.66.2, russh-util 0.66.0 † | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| icu_collections 2.4.0, icu_locale_core 2.4.0, icu_normalizer 2.4.0, icu_normalizer_data 2.4.0, icu_properties 2.4.0, icu_properties_data 2.4.0, icu_provider 2.4.0 | Unicode-3.0 — [Unicode-3.0.txt](LICENSES/Unicode-3.0.txt) |
| litemap 0.8.3, potential_utf 0.1.6, tinystr 0.8.5, writeable 0.6.4, yoke 0.8.4, zerofrom 0.1.8, zerotrie 0.2.5, zerovec 0.11.9 | Unicode-3.0 — [Unicode-3.0.txt](LICENSES/Unicode-3.0.txt) |
| unicode-ident 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt), [unicode-ident-1.0.27-LICENSE-UNICODE.txt](LICENSES/unicode-ident-1.0.27-LICENSE-UNICODE.txt) |
| libsqlite3-sys 0.41.0 + bundled SQLite 3.55.0 | MIT (bindings); SQLite is public domain (the author disclaims copyright to the source code) — [libsqlite3-sys-0.41.0.txt](LICENSES/libsqlite3-sys-0.41.0.txt) |
| rustls-webpki 0.103.17 | ISC (Chromium exception; see below) — [rustls-webpki-0.103.17.txt](LICENSES/rustls-webpki-0.103.17.txt) |
| rfd 0.18.0 (including window_identifier) | MIT — [rfd-0.18.0.txt](LICENSES/rfd-0.18.0.txt), [rfd-0.18.0-window_identifier.txt](LICENSES/rfd-0.18.0-window_identifier.txt) |
| brotli 9.1.5 | BSD-3-Clause AND MIT — [brotli-9.1.5-BSD-3-Clause.txt](LICENSES/brotli-9.1.5-BSD-3-Clause.txt), [brotli-9.1.5-MIT.txt](LICENSES/brotli-9.1.5-MIT.txt) |
| matchit 0.8.4 | MIT AND BSD-3-Clause — [matchit-0.8.4.txt](LICENSES/matchit-0.8.4.txt), [matchit-0.8.4-httprouter.txt](LICENSES/matchit-0.8.4-httprouter.txt) |
| encoding_rs 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause — [encoding_rs-0.8.44-MIT.txt](LICENSES/encoding_rs-0.8.44-MIT.txt), [encoding_rs-0.8.44-WHATWG.txt](LICENSES/encoding_rs-0.8.44-WHATWG.txt) |

### Build / proc-macro / dev-only

| Component | License and notices |
| --- | --- |
| vite 6.4.6, @vitejs/plugin-react 4.7.0 | MIT |
| @tauri-apps/cli 2.13.0 | Apache-2.0 OR MIT |
| typescript 5.9.3 | Apache-2.0 |
| matrix-pickle-derive 0.2.3 † (proc-macro) | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| prost-derive 0.14.6 (proc-macro) | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| yoke-derive 0.8.4, zerofrom-derive 0.1.8, zerovec-derive 0.11.7 (proc-macros) | Unicode-3.0 — [Unicode-3.0.txt](LICENSES/Unicode-3.0.txt) |
| target-lexicon 0.13.5 (Linux desktop, build-only) | Apache-2.0 WITH LLVM-exception — [target-lexicon-0.13.5-LICENSE.txt](LICENSES/target-lexicon-0.13.5-LICENSE.txt) |
| cfg_aliases 0.2.2 (build-only) | MIT — [cfg_aliases-0.2.2.txt](LICENSES/cfg_aliases-0.2.2.txt), [cfg_aliases-0.2.2-NOTICES.md](LICENSES/cfg_aliases-0.2.2-NOTICES.md) |
| cssparser-macros 0.7.1 (proc-macro) | MPL-2.0 — [MPL-2.0.txt](LICENSES/MPL-2.0.txt) |
| @resvg/resvg-js 2.6.2, @resvg/resvg-js-win32-x64-msvc 2.6.2 (build/dev-only) | MPL-2.0 — [MPL-2.0.txt](LICENSES/MPL-2.0.txt) |
| baseline-browser-mapping 2.11.42 (build/dev-only) | Apache-2.0 — [Apache-2.0.txt](LICENSES/Apache-2.0.txt) |
| caniuse-lite 1.0.30001830 (build/dev-only) | CC-BY-4.0 (see package LICENSE) |

† The six crates in the two marked entries ship no LICENSE file in their
locked crate archives. The shared Apache text comes from flagset 0.4.7.
The 18 ICU4X-family crates share one license file; unicode-ident has its own
Unicode copyright notice. For rustls-webpki, separately check whether files
under `third-party/chromium` ship and obtain their applicable notices during
the full audit; the ISC text refers to a separate Chromium license.

The vendored `crates/third-party/str0m-rust-crypto`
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
lockfiles and frontend pnpm lockfile are the source of the dependency
versions. License metadata was inspected with `cargo metadata --offline` and
`pnpm licenses list`. The dependency graph reports licenses including:

- Apache License 2.0 (`Apache-2.0`)
- MIT License (`MIT`)
- BSD licenses (`BSD-2-Clause`, `BSD-3-Clause`)
- Mozilla Public License 2.0 (`MPL-2.0`)
- ISC License (`ISC`)
- Unicode License 3.0 (`Unicode-3.0`)
- Zlib License (`Zlib`)
- Creative Commons Attribution 4.0 (`CC-BY-4.0`) for development data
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
