# R8a scenario A: Core внутри контейнера без опасных host mounts.
# Сборка: docker build -f packaging/container/Dockerfile -t harnessport-core:r8a .
# Запуск: см. docs/R8A_CONTAINERS.md; сеть/порт — только по явному разрешению.
FROM rust:1.83-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY sdk ./sdk
RUN cargo build --release --locked -p harnessportd

FROM debian:bookworm-slim
RUN groupadd --gid 65532 harnessport \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin harnessport \
    && mkdir -p /var/lib/harnessport \
    && chown 65532:65532 /var/lib/harnessport
COPY --from=build /src/target/release/harnessportd /usr/local/bin/harnessportd
COPY packaging/container/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod 0555 /usr/local/bin/harnessportd /usr/local/bin/entrypoint.sh
USER 65532:65532
ENV HARNESSPORT_STATE=/var/lib/harnessport
VOLUME ["/var/lib/harnessport"]
# Внутри контейнера Core обязан слушать loopback (ensure_loopback в daemon).
EXPOSE 41801
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
