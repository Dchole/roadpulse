# Builds one RoadPulse service. Build context is the repository root:
#   docker build -f backend/Dockerfile --build-arg BIN=ingest .
FROM rust:1-bookworm AS build
ARG BIN
WORKDIR /src
COPY proto ./proto
COPY backend ./backend
ENV RP_PROTO_DIR=/src/proto
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/backend/target \
    cd backend && cargo build --release --bin ${BIN} && cp target/release/${BIN} /app

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /app /usr/local/bin/app
USER nobody
ENTRYPOINT ["/usr/local/bin/app"]
