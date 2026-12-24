FROM rust:1.90-bookworm AS build
ARG TARGETARCH
WORKDIR /src
COPY scripts/fetch-mihomo.sh scripts/fetch-rules.sh scripts/
RUN bash scripts/fetch-mihomo.sh --platform "linux-${TARGETARCH}" --output /tmp/mihomo && \
    bash scripts/fetch-rules.sh --output /tmp/rules
COPY Cargo.toml Cargo.lock ./
COPY apps/core apps/core
COPY apps/server apps/server
COPY packages/proto packages/proto
COPY packages/ui packages/ui
RUN cargo build --locked --release -p zelu-server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl tini && \
    rm -rf /var/lib/apt/lists/* && install -d -m 0700 -o 10001 -g 10001 /var/lib/zelu /run/zelu
COPY --from=build /src/target/release/zelu-server /usr/local/bin/zelu-server
COPY --from=build /tmp/mihomo /usr/local/bin/mihomo
COPY --from=build /tmp/rules/ /usr/share/zelu/rules/
USER 10001:10001
ENV ZELU_STATE_DIR=/var/lib/zelu ZELU_RUNTIME_DIR=/run/zelu ZELU_LISTEN=0.0.0.0:8080 \
    ZELU_MIHOMO_BIN=/usr/local/bin/mihomo ZELU_RULE_BASELINE=/usr/share/zelu/rules
EXPOSE 8080
ENTRYPOINT ["/usr/bin/tini","--","/usr/local/bin/zelu-server"]
CMD ["serve"]
