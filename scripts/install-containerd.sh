#!/bin/bash
# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# Install Docker and containerd for Nanvix shim integration testing, and start
# them if they are not running (e.g., in a container without an init system).
# Run from WSL (Ubuntu 24.04): ./scripts/install-containerd.sh

set -euo pipefail

# Run the commands that need root with sudo, unless already root (e.g., in a
# container without sudo).
if [[ "${EUID}" -eq 0 ]]; then
    sudo() { "$@"; }
fi

# Seconds to wait for a daemon to start.
DAEMON_TIMEOUT=30

# Waits until a command succeeds, or fails after DAEMON_TIMEOUT seconds.
wait_for() {
    local daemon="$1"
    shift
    for _ in $(seq "${DAEMON_TIMEOUT}"); do
        if "$@" &>/dev/null; then
            return 0
        fi
        sleep 1
    done
    echo "ERROR: ${daemon} did not start within ${DAEMON_TIMEOUT}s (see /tmp/${daemon}.log)." >&2
    return 1
}

echo "=== Installing Docker (includes containerd) ==="
if command -v docker &>/dev/null && command -v containerd &>/dev/null; then
    echo "Docker already installed: $(docker --version)"
else
    curl -fsSL https://get.docker.com | sudo sh
    echo "Docker installed: $(docker --version)"
fi

echo "=== Configuring user ==="
sudo usermod -aG docker "$(whoami)" 2>/dev/null || true
sudo usermod -aG kvm "$(whoami)" 2>/dev/null || true

# Start containerd first, so that dockerd uses it instead of starting its own.
echo "=== Starting containerd ==="
if ! sudo ctr version &>/dev/null; then
    # In a container, /var/lib/containerd may be on overlayfs, which cannot hold
    # the upper directories of the overlay mounts of the overlayfs snapshotter.
    sudo mkdir -p /var/lib/containerd
    if [[ "$(stat -f -c %T /var/lib/containerd)" == "overlayfs" ]]; then
        sudo mount -t tmpfs tmpfs /var/lib/containerd
    fi
    # shellcheck disable=SC2024
    # Redirection intentionally runs as current user; /tmp is world-writable.
    sudo containerd &>/tmp/containerd.log &
    wait_for containerd sudo ctr version
fi

# Docker may run elsewhere: GitHub Actions mounts the Docker socket of the
# runner in job containers.
echo "=== Starting dockerd ==="
if ! sudo docker info &>/dev/null; then
    # shellcheck disable=SC2024
    # Redirection intentionally runs as current user; /tmp is world-writable.
    sudo dockerd --iptables=false &>/tmp/dockerd.log &
    wait_for dockerd sudo docker info
fi

echo "=== Verifying ==="
sudo docker version --format 'Docker {{.Server.Version}}'
containerd --version
sudo ctr version | grep -E "Version|Revision"

echo ""
echo "=== Done ==="
echo "Docker and containerd are ready for integration testing."
