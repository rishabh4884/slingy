# Build from stdin with an empty context. Only distro package setup runs
# as root. The Rust toolchain, crates and source arrive later, read-only.
ARG BASE
FROM ${BASE}
USER root
ARG FAMILY
RUN set -eu; \
    case "$FAMILY" in \
        apt) \
            apt-get -o Acquire::Retries=3 -o APT::Update::Error-Mode=any update; \
            DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
                gcc libc6-dev binutils git python3 passwd ;; \
        dnf) \
            dnf -y install gcc glibc-devel binutils git-core python3 shadow-utils ;; \
        pacman) \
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
