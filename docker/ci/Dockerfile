# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# =============================================================================
# Nanvix CI container image.
#
# This image pre-installs every system package, Rust toolchain component, and
# Python dependency required by GitHub-hosted CI jobs so that workflows can skip
# the expensive apt-get update / install cycle at runtime.
#
# Build (with BuildKit, the default builder since Docker Engine 23.0):
#   docker build -t ghcr.io/nanvix/ci:ubuntu-24.04 -f docker/ci/Dockerfile .
#
# The image is rebuilt automatically by .github/workflows/ci-container.yml
# whenever the Dockerfile, setup scripts, rust-toolchain, or requirements.txt
# change.
# =============================================================================

FROM ubuntu:24.04

# Prevent interactive prompts during package installation.
ENV DEBIAN_FRONTEND=noninteractive

# ---------------------------------------------------------------------------
# System packages — reuses scripts/setup/ubuntu-core.sh to avoid duplication.
#
# The extra package installed here (sudo) is CI-container specific and
# therefore not part of the shared setup script.
# ---------------------------------------------------------------------------
COPY scripts/setup/ubuntu-core.sh /tmp/ubuntu-core.sh
RUN bash /tmp/ubuntu-core.sh \
    && apt-get install -y --no-install-recommends \
        sudo \
    && rm -rf /var/lib/apt/lists/* /tmp/ubuntu-core.sh

# ---------------------------------------------------------------------------
# Rust toolchain — derived from rust-toolchain at build time.
#
# The pinned channel becomes the default toolchain. rust-toolchain is copied
# into a directory that stands in for the repository root, where rustup reads
# it to install every component (and target) that it lists, so that the image
# cannot drift from it. Otherwise, the first cargo command of every CI job
# would download what the image lacks. rustfmt and clippy are added for the
# format and lint jobs.
# ---------------------------------------------------------------------------
COPY rust-toolchain /tmp/nanvix/rust-toolchain

ENV RUSTUP_HOME=/opt/rust/rustup \
    CARGO_HOME=/opt/rust/cargo
ENV PATH="${CARGO_HOME}/bin:${PATH}"

RUN RUST_CHANNEL="$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\(.*\)"/\1/p' \
        /tmp/nanvix/rust-toolchain | head -n 1)" \
    && if [ -z "${RUST_CHANNEL}" ]; then echo "error: failed to parse Rust channel from rust-toolchain" >&2; exit 1; fi \
    && curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --default-toolchain "${RUST_CHANNEL}" \
    && cd /tmp/nanvix \
    && rustup toolchain install --no-self-update \
    && rustup component add rustfmt clippy

# Fail the build if a CI job would still have to download something for
# rust-toolchain: run cargo where the file applies, as CI jobs do, without
# network access, then list the installed components in the build log.
# RUSTUP_AUTO_INSTALL=1 makes rustup try (and fail) to install anything
# missing, instead of skipping it.
RUN --network=none cd /tmp/nanvix \
    && RUSTUP_AUTO_INSTALL=1 cargo --version \
    && rustup component list --installed \
    && cd / \
    && rm -rf /tmp/nanvix

# ---------------------------------------------------------------------------
# Python virtual environment — mirrors requirements.txt.
# ---------------------------------------------------------------------------
COPY requirements.txt /tmp/requirements.txt
RUN python3 -m venv /opt/nanvix-venv \
    && /opt/nanvix-venv/bin/pip install --no-cache-dir -r /tmp/requirements.txt \
    && rm /tmp/requirements.txt
ENV PATH="/opt/nanvix-venv/bin:${PATH}" \
    VIRTUAL_ENV="/opt/nanvix-venv"

# ---------------------------------------------------------------------------
# Marker so native-setup can detect it is running inside the CI container.
# ---------------------------------------------------------------------------
RUN touch /etc/nanvix-ci-container

LABEL org.opencontainers.image.source="https://github.com/nanvix/nanvix" \
      org.opencontainers.image.description="Nanvix CI build environment"
