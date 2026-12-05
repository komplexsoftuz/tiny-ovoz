# syntax=docker/dockerfile:1
#
# tiny-ovoz: многостадийная сборка.
#   docker build -t tiny-ovoz .                            модели — в volume /models, качаются при первом старте
#   docker build -t tiny-ovoz:bundled --target bundled .   модели внутри образа (+85 МБ), сеть не нужна вовсе
# Последняя стадия (по умолчанию) — runtime.
#
# Сборка x86-64 без -C target-cpu: tinyasr сам выбирает AVX / AVX2 / AVX-512 / VNNI во время работы.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p tiny-ovoz-server -p tiny-ovoz-cli \
    && mkdir -p /out \
    && cp target/release/tiny-ovoz target/release/tiny-ovoz-cli /out/

FROM debian:bookworm-slim AS base
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin ovoz \
    && mkdir -p /models && chown ovoz:ovoz /models
COPY --from=build /out/ /usr/local/bin/
COPY scripts/fetch-models.sh /opt/tiny-ovoz/scripts/
COPY models.sha256 /opt/tiny-ovoz/
COPY docker/entrypoint.sh /opt/tiny-ovoz/
COPY LICENSE NOTICE README.md /opt/tiny-ovoz/
ENV MODELS_DIR=/models \
    PORT=8080 \
    LOG_FORMAT=json
VOLUME /models
USER ovoz
EXPOSE 8080
HEALTHCHECK --interval=15s --timeout=3s --start-period=120s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT}/readyz" > /dev/null || exit 1
ENTRYPOINT ["/opt/tiny-ovoz/entrypoint.sh"]
CMD ["tiny-ovoz"]

FROM base AS bundled
RUN /opt/tiny-ovoz/scripts/fetch-models.sh /models

FROM base AS runtime
