# Svyaz: third-party licenses

## Mozilla Public License 2.0

[Full MPL-2.0 text](MPL-2.0.txt). The corresponding unmodified source files are available under MPL-2.0 in these versioned source archives:

- [attohttpc-0.30.1](https://static.crates.io/crates/attohttpc/attohttpc-0.30.1.crate) ([repository](https://github.com/sbstp/attohttpc))
- [cssparser-0.38.0](https://static.crates.io/crates/cssparser/cssparser-0.38.0.crate) ([repository](https://github.com/servo/rust-cssparser))
- [cssparser-macros-0.7.1](https://static.crates.io/crates/cssparser-macros/cssparser-macros-0.7.1.crate) ([repository](https://github.com/servo/rust-cssparser))
- [dtoa-short-0.3.5](https://static.crates.io/crates/dtoa-short/dtoa-short-0.3.5.crate) ([repository](https://github.com/upsuper/dtoa-short))
- [option-ext-0.2.0](https://static.crates.io/crates/option-ext/option-ext-0.2.0.crate) ([repository](https://github.com/soc/option-ext.git))
- [selectors-0.41.0](https://static.crates.io/crates/selectors/selectors-0.41.0.crate) ([repository](https://github.com/servo/stylo))
- [@resvg/resvg-js 2.6.2](https://github.com/yisibl/resvg-js/tree/v2.6.2) (development tool; [npm package](https://registry.npmjs.org/@resvg/resvg-js/-/resvg-js-2.6.2.tgz))
- [@resvg/resvg-js-win32-x64-msvc 2.6.2](https://github.com/yisibl/resvg-js/tree/v2.6.2) (development tool)

## Other selected packages

For dual-licensed packages the table provides one permitted option. The str0m family shares the upstream MIT notice (Martin Algesten). Local changes to str0m-rust-crypto: dimpl uses rust-crypto; DTLS certificates use rcgen with ring. Development tools are included for reference. See the accompanying THIRD_PARTY_NOTICES.md for scope.

Desktop packages include the server sidecar and its dependencies, including
attohttpc 0.30.1 (MPL-2.0). Runtime entries depend on target and features.
CI still needs to check the actual linked contents of each binary and WASM
module against both Cargo lockfiles (cargo-deny/cargo-about plus artifact
inspection), and audit the 71 platform-specific JS packages missing locally
on the relevant runners.

### Runtime / bundled

| Package | License and notices |
| --- | --- |
| vodozemac-0.11.2 | [vodozemac-0.11.2.txt](vodozemac-0.11.2.txt) |
| cpal-0.17.3 | [cpal-0.17.3.txt](cpal-0.17.3.txt) |
| str0m-0.26.0 | [str0m-MIT.txt](str0m-MIT.txt) |
| str0m-proto-0.8.0 | [str0m-MIT.txt](str0m-MIT.txt) |
| str0m-rust-crypto-0.7.0 | [str0m-MIT.txt](str0m-MIT.txt) |
| unsafe-libopus-0.2.0 | [unsafe-libopus-0.2.0.txt](unsafe-libopus-0.2.0.txt) |
| curve25519-dalek-5.1.0 | [curve25519-dalek-5.1.0.txt](curve25519-dalek-5.1.0.txt) |
| ed25519-dalek-3.0.0 | [ed25519-dalek-3.0.0.txt](ed25519-dalek-3.0.0.txt) |
| x25519-dalek-3.0.0 | [x25519-dalek-3.0.0.txt](x25519-dalek-3.0.0.txt) |
| argon2-0.5.3 | [argon2-0.5.3.txt](argon2-0.5.3.txt) |
| hkdf-0.12.4 | [hkdf-0.12.4.txt](hkdf-0.12.4.txt) |
| hkdf-0.13.0 | [hkdf-0.13.0.txt](hkdf-0.13.0.txt) |
| sha2-0.10.9 | [sha2-0.10.9.txt](sha2-0.10.9.txt) |
| sha2-0.11.3 | [sha2-0.11.3.txt](sha2-0.11.3.txt) |
| chacha20poly1305-0.10.1 | [chacha20poly1305-0.10.1.txt](chacha20poly1305-0.10.1.txt) |
| chacha20poly1305-0.11.0 | [chacha20poly1305-0.11.0.txt](chacha20poly1305-0.11.0.txt) |
| zeroize-1.9.2 | [zeroize-1.9.2.txt](zeroize-1.9.2.txt) |
| blake3-1.8.9 | [blake3-1.8.9.txt](blake3-1.8.9.txt) |
| ring-0.17.14 | [ring-0.17.14-LICENSE.txt](ring-0.17.14-LICENSE.txt), [ring-0.17.14-LICENSE-BoringSSL.txt](ring-0.17.14-LICENSE-BoringSSL.txt), [ring-0.17.14-LICENSE-other-bits.txt](ring-0.17.14-LICENSE-other-bits.txt) |
| rustls-0.23.48 | [rustls-0.23.48.txt](rustls-0.23.48.txt) |
| webpki-root-certs-1.0.12 | [webpki-root-certs-1.0.12.txt](webpki-root-certs-1.0.12.txt) |
| webpki-roots-0.26.11 | [webpki-roots-0.26.11.txt](webpki-roots-0.26.11.txt) |
| webpki-roots-1.0.12 | [webpki-roots-1.0.12.txt](webpki-roots-1.0.12.txt) |
| quinn-0.11.12 | [quinn-0.11.12.txt](quinn-0.11.12.txt) |
| image-0.25.10 | [image-0.25.10.txt](image-0.25.10.txt) |
| tauri-2.13.0 | [tauri-2.13.0.txt](tauri-2.13.0.txt) |
| wasm-bindgen-0.2.130 | [wasm-bindgen-0.2.130.txt](wasm-bindgen-0.2.130.txt) |
| axum-0.8.9 | [axum-0.8.9.txt](axum-0.8.9.txt) |
| tokio-1.54.1 | [tokio-1.54.1.txt](tokio-1.54.1.txt) |
| rusqlite-0.44.0 | [rusqlite-0.44.0.txt](rusqlite-0.44.0.txt) |
| react-18.3.1 | [react-18.3.1.txt](react-18.3.1.txt) |
| react-dom-18.3.1 | [react-dom-18.3.1.txt](react-dom-18.3.1.txt) |
| qrcode-1.5.4 | [qrcode-1.5.4.txt](qrcode-1.5.4.txt) |
| @tauri-apps/api-2.13.0 | [tauri-apps_api-2.13.0.txt](tauri-apps_api-2.13.0.txt) |
| datasketches 0.5.0 | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt), [datasketches-0.5.0-NOTICE.txt](datasketches-0.5.0-NOTICE.txt) |
| dpi 0.1.2 | Apache-2.0 AND MIT — [Apache-2.0.txt](Apache-2.0.txt), [dpi-0.1.2-LICENSE-LIBM-MIT.txt](dpi-0.1.2-LICENSE-LIBM-MIT.txt) |
| flagset 0.4.7, sync_wrapper 1.0.3, tao 0.38.0, prost 0.14.6 | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| sketches-ddsketch 0.4.2 (Copyright 2019 Mike Heffner) | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| matrix-pickle 0.2.3, pageant 0.2.5, russh 0.66.2, russh-cryptovec 0.66.2, russh-util 0.66.0 † | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| icu_collections 2.4.0, icu_locale_core 2.4.0, icu_normalizer 2.4.0, icu_normalizer_data 2.4.0, icu_properties 2.4.0, icu_properties_data 2.4.0, icu_provider 2.4.0 | Unicode-3.0 — [Unicode-3.0.txt](Unicode-3.0.txt) |
| litemap 0.8.3, potential_utf 0.1.6, tinystr 0.8.5, writeable 0.6.4, yoke 0.8.4, zerofrom 0.1.8, zerotrie 0.2.5, zerovec 0.11.9 | Unicode-3.0 — [Unicode-3.0.txt](Unicode-3.0.txt) |
| unicode-ident 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 — [Apache-2.0.txt](Apache-2.0.txt), [unicode-ident-1.0.27-LICENSE-UNICODE.txt](unicode-ident-1.0.27-LICENSE-UNICODE.txt) |
| libsqlite3-sys 0.41.0 + bundled SQLite 3.55.0 | MIT (bindings); SQLite is public domain (the author disclaims copyright to the source code) — [libsqlite3-sys-0.41.0.txt](libsqlite3-sys-0.41.0.txt) |
| rustls-webpki 0.103.17 | ISC (Chromium exception; see below) — [rustls-webpki-0.103.17.txt](rustls-webpki-0.103.17.txt) |
| rfd 0.18.0 (including window_identifier) | MIT — [rfd-0.18.0.txt](rfd-0.18.0.txt), [rfd-0.18.0-window_identifier.txt](rfd-0.18.0-window_identifier.txt) |
| brotli 9.1.5 | BSD-3-Clause AND MIT — [brotli-9.1.5-BSD-3-Clause.txt](brotli-9.1.5-BSD-3-Clause.txt), [brotli-9.1.5-MIT.txt](brotli-9.1.5-MIT.txt) |
| matchit 0.8.4 | MIT AND BSD-3-Clause — [matchit-0.8.4.txt](matchit-0.8.4.txt), [matchit-0.8.4-httprouter.txt](matchit-0.8.4-httprouter.txt) |
| encoding_rs 0.8.44 | (Apache-2.0 OR MIT) AND BSD-3-Clause — [encoding_rs-0.8.44-MIT.txt](encoding_rs-0.8.44-MIT.txt), [encoding_rs-0.8.44-WHATWG.txt](encoding_rs-0.8.44-WHATWG.txt) |

### Build / proc-macro / dev-only

| Component | License and notices |
| --- | --- |
| vite-6.4.6 | [vite-6.4.6.txt](vite-6.4.6.txt) |
| @vitejs/plugin-react-4.7.0 | [vitejs_plugin-react-4.7.0.txt](vitejs_plugin-react-4.7.0.txt) |
| @tauri-apps/cli-2.13.0 | [tauri-apps_cli-2.13.0.txt](tauri-apps_cli-2.13.0.txt) |
| typescript-5.9.3 | [typescript-5.9.3.txt](typescript-5.9.3.txt), [typescript-5.9.3-notices.txt](typescript-5.9.3-notices.txt) |
| matrix-pickle-derive 0.2.3 † (proc-macro) | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| prost-derive 0.14.6 (proc-macro) | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| yoke-derive 0.8.4, zerofrom-derive 0.1.8, zerovec-derive 0.11.7 (proc-macros) | Unicode-3.0 — [Unicode-3.0.txt](Unicode-3.0.txt) |
| target-lexicon 0.13.5 (Linux desktop, build-only) | Apache-2.0 WITH LLVM-exception — [target-lexicon-0.13.5-LICENSE.txt](target-lexicon-0.13.5-LICENSE.txt) |
| cfg_aliases 0.2.2 (build-only) | MIT — [cfg_aliases-0.2.2.txt](cfg_aliases-0.2.2.txt), [cfg_aliases-0.2.2-NOTICES.md](cfg_aliases-0.2.2-NOTICES.md) |
| cssparser-macros 0.7.1 (proc-macro) | MPL-2.0 — [MPL-2.0.txt](MPL-2.0.txt) |
| @resvg/resvg-js 2.6.2, @resvg/resvg-js-win32-x64-msvc 2.6.2 (build/dev-only) | MPL-2.0 — [MPL-2.0.txt](MPL-2.0.txt) |
| baseline-browser-mapping 2.11.42 (build/dev-only) | Apache-2.0 — [Apache-2.0.txt](Apache-2.0.txt) |
| caniuse-lite 1.0.30001830 (build/dev-only) | CC-BY-4.0 (see package LICENSE) |

† The six crates in the two marked entries ship no LICENSE file in their
locked crate archives. The shared Apache text comes from flagset 0.4.7.
The 18 ICU4X-family crates share one license file; unicode-ident has its own
Unicode copyright notice. For rustls-webpki, separately check whether files
under `third-party/chromium` ship and obtain their applicable notices during
the full audit; the ISC text refers to a separate Chromium license.

Additional notices for ring: [ring-0.17.14-once_cell-LICENSE-APACHE.txt](ring-0.17.14-once_cell-LICENSE-APACHE.txt), [ring-0.17.14-once_cell-LICENSE-MIT.txt](ring-0.17.14-once_cell-LICENSE-MIT.txt), [ring-0.17.14-fiat-LICENSE.txt](ring-0.17.14-fiat-LICENSE.txt).
