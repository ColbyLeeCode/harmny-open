FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY .cargo/ .cargo/
COPY crates/ crates/
RUN cargo build --locked --release -p rip-signaling

FROM debian:bookworm-slim
COPY --from=builder /app/target/release/rip-signaling /usr/local/bin/rip-signaling
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["rip-signaling", "--bind", "0.0.0.0"]
