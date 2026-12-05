# syntax=docker/dockerfile:1

FROM rust:1.100.1-alpine3.24@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked --bin recupero \
    && install -D target/release/recupero /out/recupero \
    && mkdir -p /out/root/config /out/root/data /out/root/status /out/root/run/secrets

# The binary is statically linked and brings its own time zone data, so the
# image contains nothing else: no shell, no package manager, no libc.
FROM scratch
LABEL org.opencontainers.image.title="Recupero" \
      org.opencontainers.image.description="Self-hosted calendar assistant that schedules tasks into your calendar" \
      org.opencontainers.image.source="https://github.com/recupero-app/recupero" \
      org.opencontainers.image.licenses="MIT"
COPY --from=build /out/recupero /recupero
# Owned by the unprivileged user, so that fresh named volumes are writable.
COPY --from=build --chown=65532:65532 /out/root/ /
USER 65532:65532
VOLUME ["/config", "/data", "/status"]
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/recupero", "healthcheck"]
ENTRYPOINT ["/recupero"]
CMD ["worker"]
