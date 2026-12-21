# Build from stdin with an empty context. Only distro package setup runs
# as root. The Rust toolchain, crates and source arrive later, read-only.
ARG BASE
FROM ${BASE}
USER root
ARG DISTRO
# The upstream Mint build image starts with Ubuntu's base-files. Select
# Mint's signed package explicitly even if Ubuntu's version sorts higher.
RUN set -eu; \
    case "$DISTRO" in \
        debian|linuxmint) \
            apt-get -o Acquire::Retries=3 -o APT::Update::Error-Mode=any update; \
            export DEBIAN_FRONTEND=noninteractive; \
            if [ "$DISTRO" = linuxmint ]; then \
                apt-get install -y --no-install-recommends --allow-downgrades base-files/adrien; \
            fi; \
            apt-get install -y --no-install-recommends \
                gcc libc6-dev binutils git python3 passwd ;; \
        fedora) \
            dnf -y install gcc glibc-devel binutils git-core python3 shadow-utils ;; \
        arch) \
            pacman -Syu --noconfirm --needed git python ;; \
        *) exit 1 ;; \
    esac; \
    useradd -m -s /bin/bash slingyci; \
    chmod 0700 /home/slingyci
USER slingyci
ENV HOME=/home/slingyci \
    PATH=/opt/rust/bin:/usr/bin:/bin \
    CARGO_HOME=/home/slingyci/.cargo \
    CARGO_TARGET_DIR=/home/slingyci/target \
    CARGO_BUILD_JOBS=2 \
    TMPDIR=/tmp
WORKDIR /src
