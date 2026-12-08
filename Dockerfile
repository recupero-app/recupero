# syntax=docker/dockerfile:1

# The build stage runs on the build machine and cross-compiles for the target
# platform, so no emulation is needed and every platform can be built from
# the same Rust image.
FROM --platform=$BUILDPLATFORM rust:1.100.1-alpine3.24@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS build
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
COPY . .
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
    && cargo build --release --locked --bin recupero --target "$target" \
         --config "target.$target.linker='$linker'" \
    && install -D "target/$target/release/recupero" /out/recupero \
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
