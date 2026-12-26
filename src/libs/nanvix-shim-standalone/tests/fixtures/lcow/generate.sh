#!/bin/bash
# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

#
# Regenerates the layer.vhd files of this directory with gen.go, which converts the layers of the
# test image with the tar2ext4 of hcsshim, as the lcow differ of containerd does. Needs Go 1.26.8 or
# later, and network access to fetch hcsshim. Each run changes the last 512 bytes of every layer,
# the VHD footer, which holds a random identifier.
#

set -euo pipefail

# Version of hcsshim that containerd vendors.
readonly HCSSHIM_VERSION="v0.15.0"

FIXTURES_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly FIXTURES_DIR
WORK_DIR="$(mktemp -d)"
readonly WORK_DIR
trap 'rm -rf "${WORK_DIR}"' EXIT

# gen.go builds in a module of its own, outside of this repository.
cp "${FIXTURES_DIR}/gen.go" "${WORK_DIR}/"
cd "${WORK_DIR}"
go mod init nanvix-lcow-fixtures
go get "github.com/Microsoft/hcsshim@${HCSSHIM_VERSION}"
go run . "${FIXTURES_DIR}"
