FROM ubuntu:22.04

ARG RUST_VERSION=1.96.0
ARG CARGO_DEB_VERSION=3.8.0

ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl dpkg-dev git libdbus-1-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION" \
    && cargo install cargo-deb --version "$CARGO_DEB_VERSION" --locked \
    && rm -rf "$CARGO_HOME/registry"
