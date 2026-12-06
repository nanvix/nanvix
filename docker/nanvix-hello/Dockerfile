# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# =============================================================================
# Minimal Nanvix OCI image that runs hello-rust-nostd with the Nanvix containerd
# shim (see doc/docker-images.md).
#
# The build context must contain hello-rust-nostd.elf, for example:
#   docker build -f docker/nanvix-hello/Dockerfile -t nanvix-hello bin
#
# scripts/docker-smoke-test.sh builds and runs this image.
# =============================================================================

FROM scratch
COPY hello-rust-nostd.elf /initrd/hello-rust-nostd.elf
LABEL com.nanvix.os="nanvix"
LABEL com.nanvix.arch="x86"
LABEL com.nanvix.initrd.path="/initrd/hello-rust-nostd.elf"
ENTRYPOINT ["/initrd/hello-rust-nostd.elf"]
