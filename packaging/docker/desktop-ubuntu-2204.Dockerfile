# syntax=docker/dockerfile:1
#
# The build environment for a distributable HuaGIS desktop binary: Ubuntu 22.04, whose glibc is
# 2.35. A binary built here references no symbol newer than GLIBC_2.35, so it runs on Ubuntu 22.04
# and on every newer distribution (24.04, Debian 12+). Building on a newer host makes the program
# require that host's glibc and fail on 22.04 with "version `GLIBC_2.38' not found".
#
# The image holds only the toolchain, not the source: build it once, then run the build with this
# checkout and its cargo cache mounted (see docs/installation.md or the command in the pull
# request). Keeping the target directory in a named volume makes rebuilds incremental.
#
#   docker build -f packaging/docker/desktop-ubuntu-2204.Dockerfile -t huagis-build:ubuntu-2204 .
#   docker run --rm \
#     -v "$PWD:/src" \
#     -v "$HOME/.cargo/registry:/usr/local/cargo/registry" \
#     -v huagis-target-2204:/src/target \
#     -w /src huagis-build:ubuntu-2204 \
#     cargo build --release --locked -p rustgis -p rustgis-cli

FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive

# The native dependencies of eframe/winit on X11 and Wayland (libxkbcommon, libwayland, libX11,
# the XCB libraries), of rfd (GTK 3), of the C sources compiled into the tree (clang for zstd,
# bundled SQLite and ring), and the certificate store for crates.io and the sample data fetch.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential pkg-config clang cmake git curl ca-certificates \
        libssl-dev libgtk-3-dev \
        libxkbcommon-dev libwayland-dev \
        libx11-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
        libxcursor-dev libxrandr-dev libxi-dev libxinerama-dev \
        libgl1-mesa-dev libfontconfig1-dev libfreetype6-dev \
        libasound2-dev libudev-dev \
    && rm -rf /var/lib/apt/lists/*

# Stable Rust, installed without the shell-pipe installer. The workspace's rust-version is 1.90.
# `--build-arg RUSTUP_DIST_SERVER=https://rsproxy.cn` picks a faster mirror; the default is
# rustup's own server.
ARG RUSTUP_DIST_SERVER=https://static.rust-lang.org
ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH \
    CARGO_TERM_COLOR=never \
    RUSTUP_DIST_SERVER=${RUSTUP_DIST_SERVER}

RUN curl --proto '=https' --tlsv1.2 -sSf -o /tmp/rustup-init \
        https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init \
    && install -m 755 /tmp/rustup-init /usr/local/bin/rustup-init \
    && rustup-init -y --profile minimal --default-toolchain stable --no-modify-path \
    && rustc --version \
    && cargo --version

WORKDIR /src
CMD ["bash"]
