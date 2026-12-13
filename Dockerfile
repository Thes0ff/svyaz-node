# syntax=docker/dockerfile:1

# «Связь» node in one container: build the Rust binary, then ship it on a small
# Debian base with the data directory as a volume.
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

ENV SVYAZ_BIND=0.0.0.0 \
    SVYAZ_PORT=8443 \
    SVYAZ_DATA_DIR=/var/lib/svyaz \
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
