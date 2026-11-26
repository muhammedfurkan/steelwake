# Linux gate image: the toolchain pinned in rust-toolchain.toml plus the real services the integration tests start
# (PostgreSQL 18, Redis 8, rclone, mailpit). Optional: nothing in the project requires Docker; see scripts/linux/run-gate.sh.
FROM redis:8-bookworm AS redis
FROM rclone/rclone:1.76 AS rclone
FROM axllent/mailpit:v1.34.0 AS mailpit

FROM rust:1.99.1-bookworm
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg openssl libssl3 \
 && curl -fsSL https://www.postgresql.org/media/keys/ACCC4CF8.asc | gpg --dearmor -o /usr/share/keyrings/pgdg.gpg \
 && echo "deb [signed-by=/usr/share/keyrings/pgdg.gpg] https://apt.postgresql.org/pub/repos/apt bookworm-pgdg main" > /etc/apt/sources.list.d/pgdg.list \
 && apt-get update \
 && apt-get install -y --no-install-recommends postgresql-18 \
 && rm -rf /var/lib/apt/lists/* \
 && rustup component add rustfmt clippy \
 && rustup toolchain install 1.85.0 --profile minimal
COPY --from=redis /usr/local/bin/redis-server /usr/local/bin/redis-server
COPY --from=rclone /usr/local/bin/rclone /usr/local/bin/rclone
COPY --from=mailpit /mailpit /usr/local/bin/mailpit
# PostgreSQL refuses to run as root, so the tests run as an ordinary user.
RUN useradd -m -u 1000 tester \
 && mkdir -p /cache /work && chown -R tester:tester /cache /work \
 && chmod -R a+rX /usr/local/rustup /usr/local/cargo
ENV STEELWAKE_PG_BIN_DIR=/usr/lib/postgresql/18/bin \
    CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_INCREMENTAL=0 \
    PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin
USER tester
WORKDIR /work
