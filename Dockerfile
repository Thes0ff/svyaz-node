# syntax=docker/dockerfile:1

# «Связь» node in one container: build the Rust binary and the browser client,
# then ship them on a small Debian base with the data directory as a volume.
#
#   docker build -t svyaz-server .
#   docker run -d --name svyaz \
#     -p 8443:8443 -p 3578:3578/udp -p 3579:3579/udp \
#     -v svyaz-data:/var/lib/svyaz svyaz-server
#
# The first start prints the `svyaz-node://setup?...` link and its QR code to the
# container log (`docker logs -f svyaz`); scan it in the app to create the
# administrator. `/var/lib/svyaz` holds SQLite, `node_identity.key` and the relay
# buffer, so it must be a persistent volume.

# ---- build stage -----------------------------------------------------------
FROM rust:1-bookworm AS build
WORKDIR /src
# The repo-wide `.cargo/config.toml` pins a target directory for the Windows
# development machine; inside the image cargo uses its own defaults.
COPY . .
RUN cargo build --release -p messeger-server

# ---- web (PWA) stage -------------------------------------------------------
# The node serves the browser client from `SVYAZ_WEB_DIR`, so building it here
# gives `docker run` both the API and the messenger UI. The lockfile lives in
# `apps/client` (a one-package pnpm workspace), and Corepack ships with Node.
FROM node:22-slim AS web
# Corepack ships with Node and pins the package manager the lockfile was written
# with. The `npm` fallback covers old Corepack builds whose signing keys are
# stale (it fails before installing anything, so pnpm is never half-configured).
RUN corepack enable && corepack install --global pnpm@10 \
 || npm install --global pnpm@10
WORKDIR /src/apps/client
# Install first, with only the manifests in the layer, so a source edit does not
# re-resolve the dependency tree.
COPY apps/client/package.json apps/client/pnpm-lock.yaml apps/client/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY apps/client/ ./
RUN pnpm build:web

# ---- runtime stage ---------------------------------------------------------
FROM debian:bookworm-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --create-home --home-dir /var/lib/svyaz \
      --shell /usr/sbin/nologin svyaz \
 && mkdir -p /var/lib/svyaz \
 && chown -R svyaz:svyaz /var/lib/svyaz

COPY --from=build /src/target/release/svyaz-server /usr/local/bin/svyaz-server
# Browser client (PWA). `chmod` keeps it readable when the build ran with a
# stricter umask; the service user only ever reads it.
COPY --from=web /src/apps/client/dist-web /usr/share/svyaz/web
RUN chmod -R a+rX /usr/share/svyaz/web

ENV SVYAZ_BIND=0.0.0.0 \
    SVYAZ_PORT=8443 \
    SVYAZ_DATA_DIR=/var/lib/svyaz \
    SVYAZ_WEB_DIR=/usr/share/svyaz/web \
    SVYAZ_REGISTRATION_MODE=invite_only \
    SVYAZ_ANNOUNCEMENTS_ENABLED=1 \
    RUST_LOG=info
# The port above must stay equal to EXPOSE below (and to the published `-p`
# mapping): it is what the container listens on and what the first-run setup
# link advertises. 8088 is only the bare development default of the binary
# (`cargo run` without env); deployments always pin 8443.
#
# Behind a reverse proxy or a public domain set SVYAZ_PUBLIC_URL, otherwise the
# setup QR points at the container-side address and the banner prints a warning:
#   docker run ... -e SVYAZ_PUBLIC_URL=https://chat.example.com svyaz-server

VOLUME ["/var/lib/svyaz"]
EXPOSE 8443
EXPOSE 3578/udp
EXPOSE 3579/udp

USER svyaz
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${SVYAZ_PORT}/api/health" || exit 1

ENTRYPOINT ["/usr/local/bin/svyaz-server"]
