# Building Nanvix OCI Images

This guide shows how to build and run OCI container images for Nanvix workloads.

> For details on the image format, layer structure, and annotation semantics, see the
> [Nanvix OCI Image Specification](nanvix-oci-image-spec.md).

## Prerequisites

- Docker installed (see [setup](setup.md))
- containerd 2.0 or later, whose task API the shim serves (`scripts/install-containerd.sh` installs
  it along with Docker)
- Nanvix built — application binaries (`.elf`) available (see [build](build-linux.md))
- The shim installed and configured (see [run-linux.md](run-linux.md); on Windows, see
  [run-windows.md](run-windows.md#running-containers))

## Obtaining Application Binaries

Nanvix OCI images package **pre-compiled ELF binaries** that target the Nanvix kernel. These
binaries are not standard Linux executables — they are cross-compiled for the Nanvix `i686-nanvix`
target.

There are several ways to obtain them:

### From a Nanvix build

After building Nanvix (see [build](build-linux.md)), example binaries are available in the `bin/`
directory of the Nanvix source tree:

```bash
ls $NANVIX_DIR/bin/*.elf
# hello-rust-nostd.elf  — "Hello, world!" (no std, no filesystem)
# vfs-test.elf          — VFS test (requires ramfs)
```

### Preparing the build context

Place your `.elf` binary alongside a `Dockerfile` in a build directory:

```text
build-ctx/
├── Dockerfile
├── myapp.elf
└── sysroot/       # (optional) filesystem contents for ramfs
    ├── lib/
    └── data/
```

## Dockerfile Examples

### Minimal Image (No Ramfs)

For self-contained applications that don't need a filesystem:

```dockerfile
FROM scratch
COPY myapp.elf /initrd/myapp.elf
LABEL com.nanvix.os="nanvix"
LABEL com.nanvix.arch="x86"
LABEL com.nanvix.initrd.path="/initrd/myapp.elf"
ENTRYPOINT ["/initrd/myapp.elf"]
```

### Image With Ramfs

For applications that need shared libraries, data files, or configuration:

```dockerfile
FROM scratch
COPY myapp.elf /initrd/myapp.elf
COPY sysroot/ /ramfs/
LABEL com.nanvix.os="nanvix"
LABEL com.nanvix.arch="x86"
LABEL com.nanvix.initrd.path="/initrd/myapp.elf"
LABEL com.nanvix.ramfs.root="/ramfs"
ENTRYPOINT ["/initrd/myapp.elf"]
```

### Base Image With Shared Libraries

```dockerfile
# nanvix-python:3.12 base image
FROM scratch
COPY python-sysroot/lib/ /ramfs/lib/
COPY python-sysroot/usr/ /ramfs/usr/
COPY python-runner.elf /initrd/python-runner.elf
LABEL com.nanvix.os="nanvix"
LABEL com.nanvix.arch="x86"
LABEL com.nanvix.initrd.path="/initrd/python-runner.elf"
LABEL com.nanvix.ramfs.root="/ramfs"
ENTRYPOINT ["/initrd/python-runner.elf"]
```

Application images inherit the base layers:

```dockerfile
FROM nanvix-python:3.12
COPY server.py /ramfs/app/server.py
COPY myapp.elf /initrd/myapp.elf
LABEL com.nanvix.initrd.path="/initrd/myapp.elf"
LABEL com.nanvix.initrd.args="/app/server.py"
ENTRYPOINT ["/initrd/myapp.elf"]
```

## Building and Running

```bash
# Build
docker build -t myapp:latest .

# Import into containerd
docker save myapp:latest | sudo ctr images import -

# Run with the Nanvix shim
sudo ctr run --rm --runtime io.containerd.nanvix.v1 \
  --label com.nanvix.os=nanvix \
  --label com.nanvix.arch=x86 \
  --label com.nanvix.initrd.path=/initrd/myapp.elf \
  docker.io/library/myapp:latest myapp-test
```

For images with ramfs, add the ramfs label:

```bash
sudo ctr run --rm --runtime io.containerd.nanvix.v1 \
  --label com.nanvix.os=nanvix \
  --label com.nanvix.arch=x86 \
  --label com.nanvix.initrd.path=/initrd/myapp.elf \
  --label com.nanvix.ramfs.root=/ramfs \
  docker.io/library/myapp-ramfs:latest myapp-ramfs-test
```

> **Note:** `ctr run` does not propagate Docker `LABEL` directives into the OCI runtime spec
> automatically. You must pass `com.nanvix.*` annotations via `--label` flags.

The standard streams of the task are those of the program of the guest: `ctr run` shows what it
writes to its standard output and error, and gives it its own input. Its console behaves as a pipe,
unless `ctr run -t` asks for a terminal, which echoes the input: a program that runs without `vfsd`
reads its console as it is either way (see [`terminal`](run-linux.md#new--spawn-an-application)).
With `ctr run -t`, the standard error of the program goes to the standard output, as on a terminal,
which the shim does not resize (`ResizePty`): it starts at 80 columns by 24 rows, which only the
program of the guest may change (`TIOCSWINSZ`), and `ctr run -t` may log that the resize failed.
Unlike a Linux terminal, it does not turn the newlines that the program writes into CR-LF pairs
(`ONLCR`): in the raw console of `ctr run -t`, a newline then moves the cursor down without
returning it to the start of the line.

`ctr run` exits with the exit status of the guest. If the VM fails, the shim reports exit status
255, which containerd also reports for a process whose exit status it cannot determine.

`ctr task kill` with `SIGKILL` stops the VM at once, and the task then exits with status `137`
(128 + the signal). Any other signal, such as `SIGTERM`, the default of `ctr task kill`, is
delivered to the program of the guest, which may handle it: the task then exits with the status
that the program chooses, or with 128 + the signal if the signal terminates it (`143` for
`SIGTERM`). As with `runc`, nothing escalates to `SIGKILL` for you: `docker stop` and the stop of a
Kubernetes pod send `SIGKILL` once their grace period expires, but `ctr task kill` does not.

The shim exits once containerd deletes the task of the container. If the shim gets `SIGINT` or
`SIGTERM` before that, it first stops the task as a deletion does: it stops `nanvixd`, and with it
the VM, and removes the ramfs image. If `nanvixd` is still starting, the shim stops waiting for it
at once. The shim gives up after 10 seconds, so that a hung cleanup cannot keep it running.

## Smoke Test

[`scripts/docker-smoke-test.sh`](../scripts/docker-smoke-test.sh) runs these steps end to end on a
Linux host with KVM: it builds [`docker/nanvix-hello/Dockerfile`](../docker/nanvix-hello/Dockerfile)
with `bin/hello-rust-nostd.elf`, imports the image into containerd, runs it with the Nanvix runtime,
checks the output of the guest, and checks that the shim exits once the container is removed. Pass
`--install` to install Docker, containerd, and the shim first. CI runs it nightly.

```bash
./scripts/docker-smoke-test.sh --install
```

## Further Reading

- [Nanvix OCI Image Specification](nanvix-oci-image-spec.md) — Layer structure, annotation
  semantics, platform compatibility, and how the shim consumes images.
