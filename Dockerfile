FROM rust:1.100-slim-bookworm AS build
WORKDIR /src
# The dependencies first, with empty programs: they change less often than the code.
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY engine/Cargo.toml engine/Cargo.toml
COPY devdb/Cargo.toml devdb/Cargo.toml
RUN mkdir -p src/bin engine/src devdb/src \
 && echo 'fn main() {}' | tee src/main.rs src/bin/seed.rs devdb/src/main.rs > /dev/null \
 && touch src/lib.rs engine/src/lib.rs devdb/src/lib.rs \
 && cargo build --release --locked --no-default-features --bin ratib-api --bin seed
COPY engine engine
COPY migrations migrations
COPY .sqlx .sqlx
COPY fonts fonts
COPY templates templates
COPY src src
# The checked queries compile against .sqlx (SQLX_OFFLINE=true in .cargo/config.toml): no database while building.
RUN touch src/main.rs src/lib.rs src/bin/seed.rs engine/src/lib.rs \
 && cargo build --release --locked --no-default-features --bin ratib-api --bin seed

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/ratib-api /src/target/release/seed /usr/local/bin/
RUN useradd --uid 10001 --no-create-home ratib
USER ratib
ENV PRODUCTION=true PORT=4016
EXPOSE 4016
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s \
  CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/$PORT && printf 'GET /api/health HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q ' 200 ' <&3"]
CMD ["ratib-api"]
