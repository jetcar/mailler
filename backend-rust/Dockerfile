FROM node:24-alpine AS frontend-builder

WORKDIR /frontend

COPY frontend/package*.json ./
RUN npm ci

COPY frontend/ ./
RUN npm run build

FROM rust:1.93.0-alpine AS rust-builder

RUN apk add --no-cache musl-dev

WORKDIR /src/backend-rust

COPY backend-rust/Cargo.toml backend-rust/Cargo.lock* backend-rust/rust-toolchain.toml ./
COPY backend-rust/src ./src
COPY backend-rust/examples ./examples

RUN cargo build --release --bin mailler-rust

FROM alpine:3.25 AS runtime

ARG OS_PATCH_RUN_ID=local
RUN echo "os-patch-run=${OS_PATCH_RUN_ID}" >/dev/null \
    && apk upgrade --no-cache \
    && apk add --no-cache ca-certificates curl \
    && adduser -D -u 1000 appuser

WORKDIR /app

COPY --from=rust-builder /src/backend-rust/target/release/mailler-rust /usr/local/bin/mailler-rust
COPY --from=frontend-builder /frontend/dist /app/public

ENV PORT=3000 \
    PASSI_MAILLER_WWWROOT=/app/public

USER appuser

EXPOSE 3000 25 587 465

HEALTHCHECK --interval=15s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3000/health || exit 1

ENTRYPOINT ["/usr/local/bin/mailler-rust"]
