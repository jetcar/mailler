FROM node:24-alpine AS frontend-builder

WORKDIR /frontend

COPY frontend/package*.json ./
RUN npm ci

COPY frontend/ ./
RUN npm run build

FROM rust:1.93-bookworm AS rust-builder

WORKDIR /src/backend-rust

COPY backend-rust/Cargo.toml backend-rust/Cargo.lock* backend-rust/rust-toolchain.toml ./
COPY backend-rust/src ./src
COPY backend-rust/examples ./examples

RUN cargo build --release --bin mailler-rust

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=rust-builder /src/backend-rust/target/release/mailler-rust /usr/local/bin/mailler-rust
COPY --from=frontend-builder /frontend/dist /app/public

ENV PORT=3000 \
    PASSI_MAILLER_WWWROOT=/app/public

EXPOSE 3000 25 587 465

HEALTHCHECK --interval=15s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3000/health || exit 1

ENTRYPOINT ["/usr/local/bin/mailler-rust"]
