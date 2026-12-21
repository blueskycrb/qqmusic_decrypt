# syntax=docker/dockerfile:1

FROM rust:1-slim-bookworm AS builder
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static

RUN cargo build --release --locked

FROM debian:bookworm-slim

RUN useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin app \
    && mkdir -p /data \
    && chown -R app:app /data

COPY --from=builder /build/target/release/qqmusic-web /usr/local/bin/qqmusic-web

USER app
WORKDIR /data

ENV BIND_ADDR=0.0.0.0 \
    PORT=8080 \
    DATA_DIR=/data \
    MAX_FILE_MB=500 \
    MAX_REQUEST_MB=1024 \
    JOB_TTL_MINUTES=60 \
    MAX_CONCURRENCY=2

EXPOSE 8080
VOLUME ["/data"]

CMD ["qqmusic-web"]
