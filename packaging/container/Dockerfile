# R8a scenario A: Core inside a container without host privilege or host mounts.
# Build: docker build -f packaging/container/Dockerfile -t harnessport-core:r8a .
# Actual build/run is a separate, explicitly approved operation (NOT VERIFIED here).
FROM rust:1.100.1-bookworm AS build
WORKDIR /src
# The base image tag pins the same Rust toolchain as rust-toolchain.toml.
# Do not copy rust-toolchain.toml into the image: rustup would try to install
# or select a toolchain during an offline build.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked -p harnessportd

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 harnessport \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin harnessport \
    && mkdir -p /var/lib/harnessport \
    && chown 65532:65532 /var/lib/harnessport \
    && chmod 0700 /var/lib/harnessport
COPY --from=build /src/target/release/harnessportd /usr/local/bin/harnessportd
COPY packaging/container/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod 0555 /usr/local/bin/harnessportd /usr/local/bin/entrypoint.sh
LABEL org.opencontainers.image.title="harnessport-core" \
      org.opencontainers.image.description="HarnessPort Core loopback-only API (R8a scenario A)"
USER 65532:65532
ENV HARNESSPORT_STATE=/var/lib/harnessport \
    HARNESSPORT_BIND=127.0.0.1:41801
VOLUME ["/var/lib/harnessport"]
# Inside the container Core must listen on loopback only (ensure_loopback).
EXPOSE 41801
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD curl --fail --silent --show-error http://127.0.0.1:41801/v1/health || exit 1
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
