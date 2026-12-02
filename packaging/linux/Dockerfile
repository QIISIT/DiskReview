FROM rust:slim-bookworm AS toolchain
FROM debian:buster-slim
# Debian 10 provides the glibc 2.28 build ABI. The archived package indexes retain their signatures.
RUN printf '%s\n' 'deb http://archive.debian.org/debian buster main' 'deb http://archive.debian.org/debian-security buster/updates main' > /etc/apt/sources.list \
    && apt-get -o Acquire::Check-Valid-Until=false update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates cmake curl file \
         libfontconfig1-dev pkg-config python3 git squashfs-tools xz-utils \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
COPY --from=toolchain /usr/local/cargo /usr/local/cargo
COPY --from=toolchain /usr/local/rustup /usr/local/rustup
WORKDIR /src
