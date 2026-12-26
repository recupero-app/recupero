# syntax=docker/dockerfile:1

# Two images come out of this file:
#
# - the worker (the last stage, built by default): `docker build .`
# - the web interface (recupero-web): `docker build --target web .`

# The site of the UI: markdown-pages.js and its libraries, pinned in
# ui/package-lock.json, plus the pages in ui/site. Platform-independent, so
# it is built once on the build machine.
FROM --platform=$BUILDPLATFORM docker.io/library/node:26.14.0-alpine3.25@sha256:454d0b047f8c94058fee4e5c4c05c6ff84eb61989321c334cbb6f343f295a9eb AS site
# npm fetches markdown-pages.js from its git tag.
RUN apk add --no-cache git
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci --omit=dev --ignore-scripts --no-audit --no-fund
COPY ui/ ./
RUN scripts/assemble.sh /out/site

# The front-end part of the UI image's SBOM, from the same install as the
# site; the release and edge workflows merge it with the SBOM of the
# recupero-web crate. `docker build --target web-sbom --output <directory> .`
# writes it as site.cdx.json.
FROM site AS site-sbom
RUN node scripts/sbom.mjs site /out/site > /out/site.cdx.json

FROM scratch AS web-sbom
COPY --link --from=site-sbom /out/site.cdx.json /

# The build stage runs on the build machine and cross-compiles for the target
# platform, so no emulation is needed and every platform can be built from
# the same Rust image.
FROM --platform=$BUILDPLATFORM docker.io/library/rust:1.100.1-alpine3.24@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS build
# A pipe in a RUN fails when any of its commands fails.
SHELL ["/bin/ash", "-o", "pipefail", "-c"]
# clang and llvm-ar compile the C and assembly parts of ring (TLS) for every
# target; one clang serves all of them.
RUN apk add --no-cache musl-dev clang llvm
WORKDIR /src
ARG TARGETPLATFORM
COPY rust-toolchain.toml ./
RUN case "$TARGETPLATFORM" in \
      linux/amd64) target=x86_64-unknown-linux-musl ;; \
      linux/arm64) target=aarch64-unknown-linux-musl ;; \
      linux/arm/v7) target=armv7-unknown-linux-musleabihf ;; \
      linux/arm/v6) target=arm-unknown-linux-musleabihf ;; \
      *) echo "unsupported platform: $TARGETPLATFORM" >&2; exit 1 ;; \
    esac \
    && echo "$target" > /target \
    && rustup target add "$target"
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY schema/ schema/
COPY deploy/instance.example.json deploy/
# The version both binaries report, from the workflow that builds the image:
# `0.1.0` for a release, `edge (<short commit>)` for an edge build. Unset,
# they report the crate's version with `-dev`. It comes from the build's
# inputs only, never from the time of the build.
ARG RECUPERO_VERSION
# Foreign targets link with the LLVM linker shipped with Rust against Rust's
# bundled musl. Their few C parts (ring) are built with clang, which needs
# no libc of the target. Parallel platform builds get a registry cache each,
# as cargo's download lock lives outside it.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,target=/src/target \
    target="$(cat /target)" \
    && host="$(rustc -vV | sed -n 's/^host: //p')" \
    && if [ "$target" = "$host" ]; then linker=cc; else linker=rust-lld; \
         t="$(echo "$target" | tr - _)"; export "CC_$t=clang" "AR_$t=llvm-ar"; fi \
    && cargo build --release --locked --bin recupero --bin recupero-web --target "$target" \
         --config "target.$target.linker='$linker'" \
    && install -D "target/$target/release/recupero" /out/recupero \
    && install -D "target/$target/release/recupero-web" /out/recupero-web \
    && mkdir -p /out/root/config /out/root/data /out/root/status /out/root/run/secrets \
         /out/root/api-key \
         /out/web-root/config /out/web-root/state /out/web-root/api-key

# The web interface: its binary and the site, nothing else.
FROM scratch AS web
LABEL org.opencontainers.image.title="Recupero Web" \
      org.opencontainers.image.description="Web interface of Recupero, the self-hosted calendar assistant" \
      org.opencontainers.image.source="https://github.com/recupero-app/recupero" \
      org.opencontainers.image.licenses="MIT"
COPY --link --from=build /out/recupero-web /recupero-web
COPY --link --from=site /out/site /site
# Owned by the unprivileged user, so that fresh named volumes are writable.
COPY --link --from=build --chown=65532:65532 /out/web-root/ /
USER 65532:65532
# /config holds instance.json and its backups, /state the generated login.
# /api-key is where the worker's API key is mounted, read-only.
VOLUME ["/config", "/state"]
ENV RECUPERO_WEB_ADDR=0.0.0.0:8082
EXPOSE 8082
# Kept for `docker run`. No TZ: the time zone comes from instance.json.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/recupero-web", "healthcheck"]
ENTRYPOINT ["/recupero-web"]
CMD ["serve"]

# The worker. The binary is statically linked and brings its own time zone
# data, so the image contains nothing else: no shell, no package manager,
# no libc.
FROM scratch AS worker
LABEL org.opencontainers.image.title="Recupero" \
      org.opencontainers.image.description="Self-hosted calendar assistant that schedules tasks into your calendar" \
      org.opencontainers.image.source="https://github.com/recupero-app/recupero" \
      org.opencontainers.image.licenses="MIT"
COPY --link --from=build /out/recupero /recupero
# Owned by the unprivileged user, so that fresh named volumes are writable.
COPY --link --from=build --chown=65532:65532 /out/root/ /
USER 65532:65532
# /api-key holds the key of the internal API, which the UI mounts read-only.
VOLUME ["/config", "/data", "/status", "/api-key"]
EXPOSE 8080
# Kept for `docker run`. No TZ: the time zone comes from instance.json.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/recupero", "healthcheck"]
ENTRYPOINT ["/recupero"]
CMD ["worker"]
