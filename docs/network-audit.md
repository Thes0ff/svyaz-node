# Git-tracked secrets and local-path audit

Scope: files tracked by Git in this checkout, reviewed for accidentally
committed credentials/private keys and machine-specific absolute paths. The
untracked `screenshots/` directory was not included. Generated/build and
dependency data (`gen/`, `target/`, `node_modules/`, lockfiles) were not opened.

## Findings

- No committed credential files were found in the tracked path inventory
  (private-key, keystore, environment-secret, or `.secrets/` paths).
- No actionable embedded credential was identified in the source/configuration
  paths inspected. The repository's documented updater and release credentials
  are references to externally supplied secrets, not embedded values.
- A Windows user-profile path appears in
  `apps/client/src-tauri/src/autostart.rs` only as a unit-test input/output
  fixture (`C:\Users\Иван\...`); it is synthetic test data, not a deployed
  path or credential.
- A `C:\work` value in `apps/client/src-tauri/src/instance.rs` is likewise a
  test fixture. It does not configure runtime storage.
- `apps/client/src-tauri/tauri.conf.json` contains the public updater key and
  public release-feed URL; these are verification inputs, not private signing
  material.

## External-link check

`SupportProjectLink` opens the external Boosty URL in a new tab with
`rel="noopener noreferrer"`, preventing opener access and referrer disclosure.
The sidebar support entry is now opt-in via the Vite build variable
`VITE_SHOW_BOOSTY_SIDEBAR=true`; it is absent unless explicitly enabled.

This is a repository snapshot audit, not a substitute for checking deployment
environment files, release secrets, or Git history for previously committed
secret values.
