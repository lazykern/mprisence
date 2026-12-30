FROM ubuntu:22.04

ARG RUST_VERSION=1.96.0
ARG CARGO_DEB_VERSION=3.8.0
ARG APPIMAGE_RUNTIME_VERSION=20251108
ARG APPIMAGE_RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl dpkg-dev git libdbus-1-dev pkg-config squashfs-tools \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSfL \
        "https://github.com/AppImage/type2-runtime/releases/download/${APPIMAGE_RUNTIME_VERSION}/runtime-x86_64" \
        -o /opt/appimage-runtime-x86_64 \
    && echo "${APPIMAGE_RUNTIME_SHA256}  /opt/appimage-runtime-x86_64" | sha256sum -c - \
    && chmod 755 /opt/appimage-runtime-x86_64

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION" \
    && cargo install cargo-deb --version "$CARGO_DEB_VERSION" --locked \
    && rm -rf "$CARGO_HOME/registry"
