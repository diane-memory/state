# state — cloud / self-hosted server image.
#   docker build -t state .
#   docker run -p 8080:8080 -v state-data:/data state          (SQLite in the volume)
#   docker run -p 8080:8080 -e DATABASE_URL=postgres://… state  (Postgres)
FROM rust:1-bookworm AS build
# musl: the Linux binaries /install.sh hands out are static, so they run on any x86_64 Linux
# whatever its glibc (Ubuntu 20.04, Amazon Linux 2 and older CI images included)
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock* rust-toolchain.toml ./
# for the toolchain rust-toolchain.toml picks, which may not be the image's default
RUN rustup target add x86_64-unknown-linux-musl
COPY src ./src
COPY web ./web
COPY docs ./docs
RUN cargo build --release --locked --bin state --bin state-hook || cargo build --release --bin state --bin state-hook
ENV CC_x86_64_unknown_linux_musl=musl-gcc
RUN cargo build --release --locked --target x86_64-unknown-linux-musl --bin state --bin state-hook \
 && ./target/x86_64-unknown-linux-musl/release/state version

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tini && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /data state && mkdir -p /data && chown state /data
COPY --from=build /src/target/release/state /src/target/release/state-hook /usr/local/bin/
# binaries this server hands out through /install.sh: static Linux ones built here, macOS ones
# from the build context's dist/
COPY --from=build /src/target/x86_64-unknown-linux-musl/release/state /src/target/x86_64-unknown-linux-musl/release/state-hook /opt/state/dist/linux-x86_64/
COPY dist/ /opt/state/dist/
USER state
ENV STATE_DIR=/data PORT=8080
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s CMD ["/bin/bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/${PORT} && printf 'GET /healthz HTTP/1.0\\r\\n\\r\\n' >&3 && grep -q '\"ok\":true' <&3"]
# tini forwards SIGTERM so the server can save snapshots before it stops
ENTRYPOINT ["/usr/bin/tini", "--", "state"]
CMD ["serve", "--cloud"]
