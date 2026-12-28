#!/bin/bash
# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# Smoke test for running Nanvix on Docker.
#
# Builds the image in docker/nanvix-hello with Docker, imports it into
# containerd, runs it with the Nanvix containerd shim, and checks that the
# output of the guest reaches the standard output of the container, and that
# the shim exits once containerd removed the container.
#
# Prerequisites:
#   - Linux host with KVM, and sudo unless running as root
#   - Nanvix built for x86 (see doc/build-linux.md)
#   - Docker and containerd running (see install-containerd.sh)
#   - The shim installed and configured (see install-shim.sh)
#
# Usage: ./scripts/docker-smoke-test.sh [--install]
#
#   --install  Install Docker, containerd, and the shim first.
#
# Environment variables:
#   NANVIX_DIR     Nanvix source tree with the built binaries (default: this repository)
#   SMOKE_TIMEOUT  Seconds to wait for the container to exit (default: 60)

set -euo pipefail

if [[ $# -gt 1 || ($# -eq 1 && "$1" != "--install") ]]; then
    echo "Usage: $0 [--install]" >&2
    exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

# The shim configuration and the build context (tar -C) need an absolute path.
NANVIX_DIR="$(realpath -m "${NANVIX_DIR:-${PROJECT_DIR}}")"
SMOKE_TIMEOUT="${SMOKE_TIMEOUT:-60}"

RUNTIME="io.containerd.nanvix.v1"
DOCKERFILE_DIR="${PROJECT_DIR}/docker/nanvix-hello"
GUEST_BINARY="hello-rust-nostd.elf"
EXPECTED_OUTPUT="Hello, world from Rust!"

# Unique names, so that runs on the same host do not clash.
SUFFIX="$(date +%s)-$$"
CONTAINER_ID="nanvix-smoke-${SUFFIX}"
DOCKER_IMAGE="nanvix-hello:smoke-${SUFFIX}"
CTR_IMAGE="docker.io/library/${DOCKER_IMAGE}"

# Run the commands that need root with sudo, unless already root (e.g., in a
# container without sudo).
if [[ "${EUID}" -eq 0 ]]; then
    sudo() { "$@"; }
fi

# Reports an error (as an annotation in GitHub Actions) and exits.
fail() {
    if [[ "${GITHUB_ACTIONS:-}" == "true" ]]; then
        echo "::error::$*"
    else
        echo "ERROR: $*" >&2
    fi
    exit 1
}

# Removes the container and the images, whatever the outcome of the test. The
# timeouts bound the removal of a container whose guest hangs.
cleanup() {
    sudo timeout 30 ctr tasks delete --force "${CONTAINER_ID}" &>/dev/null || true
    sudo timeout 30 ctr containers delete "${CONTAINER_ID}" &>/dev/null || true
    sudo ctr images remove "${CTR_IMAGE}" &>/dev/null || true
    sudo docker image rm "${DOCKER_IMAGE}" &>/dev/null || true
}

# Returns whether the shim process of the container is running.
shim_running() {
    local cmdline
    for cmdline in /proc/[0-9]*/cmdline; do
        if [[ "$(tr '\0' ' ' 2>/dev/null <"${cmdline}")" == \
            *"containerd-shim-nanvix-v1 "*"-id ${CONTAINER_ID} "* ]]; then
            return 0
        fi
    done
    return 1
}

if [[ "${1:-}" == "--install" ]]; then
    "${SCRIPT_DIR}/install-containerd.sh"
    NANVIX_DIR="${NANVIX_DIR}" "${SCRIPT_DIR}/install-shim.sh"
fi

echo "=== Checking prerequisites ==="
[[ -f "${NANVIX_DIR}/bin/${GUEST_BINARY}" ]] ||
    fail "${NANVIX_DIR}/bin/${GUEST_BINARY} not found: build Nanvix or set NANVIX_DIR."
command -v containerd-shim-nanvix-v1 &>/dev/null ||
    fail "containerd-shim-nanvix-v1 not found: run install-shim.sh or pass --install."
sudo docker info &>/dev/null ||
    fail "Docker is not running: run install-containerd.sh or pass --install."
sudo ctr version &>/dev/null ||
    fail "containerd is not running: run install-containerd.sh or pass --install."

trap cleanup EXIT

echo "=== Building ${DOCKER_IMAGE} ==="
# The build context holds only the Dockerfile and the guest binary, not the whole bin/ directory.
tar -cf - -C "${DOCKERFILE_DIR}" Dockerfile -C "${NANVIX_DIR}/bin" "${GUEST_BINARY}" |
    sudo docker build --tag "${DOCKER_IMAGE}" -

echo "=== Importing ${CTR_IMAGE} into containerd ==="
sudo docker save "${DOCKER_IMAGE}" | sudo ctr images import -

# ctr does not pass the labels of the image to the runtime. Pass its com.nanvix.* labels as
# container labels instead, which ctr adds to the OCI runtime spec as annotations.
label_args=()
while IFS= read -r label; do
    label_args+=(--label "${label}")
done < <(sudo docker image inspect --format \
    '{{range $key, $value := .Config.Labels}}{{printf "%s=%s\n" $key $value}}{{end}}' \
    "${DOCKER_IMAGE}" | grep '^com\.nanvix\.')
[[ ${#label_args[@]} -gt 0 ]] || fail "${DOCKER_IMAGE} has no com.nanvix.* labels."

echo "=== Running ${CONTAINER_ID} with ${RUNTIME} ==="
# ctr copies its standard input to the task: give it an empty one, as CI does, rather than the
# terminal of whoever runs the test.
status=0
output="$(sudo timeout --kill-after=10 "${SMOKE_TIMEOUT}" ctr run --rm \
    --runtime "${RUNTIME}" "${label_args[@]}" "${CTR_IMAGE}" "${CONTAINER_ID}" 2>&1 </dev/null)" ||
    status=$?
echo "${output}"

case "${status}" in
    0) ;;
    124 | 137) fail "${CONTAINER_ID} did not exit within ${SMOKE_TIMEOUT}s." ;;
    *) fail "ctr run failed with exit status ${status}." ;;
esac
grep -qF "${EXPECTED_OUTPUT}" <<<"${output}" ||
    fail "'${EXPECTED_OUTPUT}' not found in the output of ${CONTAINER_ID}."

# ctr run --rm deletes the task, after which containerd asks the shim to exit.
for _ in $(seq 10); do
    shim_running || break
    sleep 1
done
! shim_running || fail "the shim of ${CONTAINER_ID} did not exit."

echo "=== Docker smoke test passed ==="
