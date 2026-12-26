# Third-party notices

Svyaz is licensed under the MIT License; see [`LICENSE`](LICENSE). Its Rust
workspace and frontend use third-party dependencies. This notice covers those
dependencies, not the Svyaz project license.

## Dependency license inventory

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
