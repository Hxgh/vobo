# Build natively on the runner and cross-compile, instead of emulating rustc under QEMU.
FROM --platform=$BUILDPLATFORM rust:1.90-bookworm AS build
ARG TARGETARCH
ARG BUILDARCH
WORKDIR /src
RUN if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
      case "$TARGETARCH" in \
        arm64) pkg="gcc-aarch64-linux-gnu libc6-dev-arm64-cross"; tgt="aarch64-unknown-linux-gnu" ;; \
        amd64) pkg="gcc-x86-64-linux-gnu libc6-dev-amd64-cross"; tgt="x86_64-unknown-linux-gnu" ;; \
        *) echo "Unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
      esac; \
      apt-get update && apt-get install -y --no-install-recommends $pkg && rm -rf /var/lib/apt/lists/*; \
      rustup target add "$tgt"; \
    fi
COPY scripts/fetch-mihomo.sh scripts/fetch-rules.sh scripts/
RUN bash scripts/fetch-mihomo.sh --platform "linux-${TARGETARCH}" --output /tmp/mihomo && \
    bash scripts/fetch-rules.sh --output /tmp/rules
COPY Cargo.toml Cargo.lock ./
COPY apps/core apps/core
COPY apps/server apps/server
COPY packages/proto packages/proto
COPY packages/ui packages/ui
RUN --mount=type=cache,id=cargo-registry-${TARGETARCH},sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git-${TARGETARCH},sharing=locked,target=/usr/local/cargo/git \
    if [ "$TARGETARCH" = "$BUILDARCH" ]; then \
      cargo build --locked --release -p zelu-server && \
      cp target/release/zelu-server /tmp/zelu-server; \
    elif [ "$TARGETARCH" = "arm64" ]; then \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
      CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
      AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
      cargo build --locked --release -p zelu-server --target aarch64-unknown-linux-gnu && \
      cp target/aarch64-unknown-linux-gnu/release/zelu-server /tmp/zelu-server; \
    elif [ "$TARGETARCH" = "amd64" ]; then \
      CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
      CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
      AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
      cargo build --locked --release -p zelu-server --target x86_64-unknown-linux-gnu && \
      cp target/x86_64-unknown-linux-gnu/release/zelu-server /tmp/zelu-server; \
    else \
      echo "Unsupported TARGETARCH: $TARGETARCH" >&2; exit 1; \
    fi

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl tini && \
    rm -rf /var/lib/apt/lists/* && install -d -m 0700 -o 10001 -g 10001 /var/lib/zelu /run/zelu
COPY --from=build /tmp/zelu-server /usr/local/bin/zelu-server
COPY --from=build /tmp/mihomo /usr/local/bin/mihomo
COPY --from=build /tmp/rules/ /usr/share/zelu/rules/
USER 10001:10001
ENV ZELU_STATE_DIR=/var/lib/zelu ZELU_RUNTIME_DIR=/run/zelu ZELU_LISTEN=0.0.0.0:8080 \
    ZELU_MIHOMO_BIN=/usr/local/bin/mihomo ZELU_RULE_BASELINE=/usr/share/zelu/rules
EXPOSE 8080
ENTRYPOINT ["/usr/bin/tini","--","/usr/local/bin/zelu-server"]
CMD ["serve"]
