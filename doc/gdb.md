# GDB Remote Debugging

> **Prerequisite:** Build Nanvix with the `gdb` Cargo feature (`GDB=yes`) before debugging.

The microvm machine type exposes a GDB Remote Serial Protocol (RSP) server over TCP for
interactively debugging the Nanvix guest kernel.

## Table of Contents

- [Building for Debug](#building-for-debug)
- [Quick Start](#quick-start)
- [Using the Provided `.gdbinit`](#using-the-provided-gdbinit)
- [Supported Features](#supported-features)
- [Limitations](#limitations)
- [Testing the GDB Server](#testing-the-gdb-server)

## Building for Debug

Build Nanvix with `GDB=yes`, which enables the `gdb` Cargo feature of `uservm` and `nanvixd`:

```bash
./z build -- all GDB=yes
```

The GDB server needs KVM, so `GDB=yes` is available on Linux only.

You also need a GDB client with x86_64 target support (`gdb-multiarch` or `x86_64-elf-gdb`).

## Quick Start

**1. Launch nanvixd with the GDB server:**

```bash
RUST_LOG=info ./bin/nanvixd.elf \
    -gdb-port 1234 \
    -- ./bin/hello-rust-nostd.elf
```

The VM pauses until a GDB client connects. If the VM is shut down before a client connects, or
while it is being debugged, for instance because nanvixd exits, the GDB server stops: GDB then
reports that the program was killed, or that the remote connection was closed.

You can also launch `uservm` directly:

```bash
RUST_LOG=info ./bin/uservm.elf \
    -kernel ./bin/kernel.elf \
    -initrd ./bin/hello-rust-nostd.elf \
    -gdb-port 1234
```

**2. Connect GDB (in a second terminal):**

```bash
gdb-multiarch ./bin/kernel.elf
(gdb) target remote :1234
(gdb) break _start
(gdb) continue
```

## Using the Provided `.gdbinit`

A ready-to-use [`.gdbinit`](../.gdbinit) is included at the repository root. When you launch GDB
from the project directory it is loaded automatically:

```bash
gdb-multiarch
```

## Supported Features

| Feature              | Description                                     |
| -------------------- | ----------------------------------------------- |
| Register read/write  | All x86_64 GPRs, RIP, RFLAGS, segment registers |
| Memory read/write    | Guest physical memory (identity-mapped)         |
| Software breakpoints | `INT3`-based, unlimited count                   |
| Single-stepping      | `stepi` executes one guest instruction          |
| Continue             | Resumes guest execution                         |
| Ctrl+C break-in      | Interrupts running guest from GDB (see note)    |

## Limitations

- **MicroVM only.** At the crate level, the `gdb` feature requires `microvm`.
- **Physical addresses only.** Memory access uses guest physical addresses. The kernel uses identity
  mapping, so virtual and physical addresses match for kernel code.
- **No hardware breakpoints.** Only software breakpoints (`INT3`) are supported.
- **Single vCPU.** The GDB server supports single-threaded debugging only.
- **Ctrl+C latency.** The break-in signal is processed at the next vCPU exit (e.g., port I/O), not
  asynchronously during pure guest computation. In practice this is near-instant because the Nanvix
  guest performs frequent I/O.

## Testing the GDB Server

Builds leave the GDB server out unless `GDB=yes`, but on Linux, `lint-check` and `run-unit-tests`
cover it anyway, so that CI catches changes that break it:

- `rust-lint-check-uservm-gdb` and `rust-lint-check-nanvixd-gdb` lint `uservm` and `nanvixd` with
  the `gdb` feature.
- `test-uservm-gdb` runs the unit tests of the GDB server, which need no KVM device. They check, for
  instance, that once the VM shuts down, the server stops waiting for a client, shuts the connection
  with its client down, and reports a vCPU run that the shutdown interrupted as the termination of
  the guest.

How a shutdown ends a session with a real GDB client needs a manual check on a Linux host with KVM,
after changes to the GDB server or to how User VMs shut down. Run it in HTTP mode, in which
`nanvixd` shuts down gracefully on Ctrl+C and tears down the VM that it runs. In interactive mode,
`nanvixd` puts the host terminal in raw mode, which passes Ctrl+C to the guest instead.

1. Build Nanvix with `GDB=yes` (see [Building for Debug](#building-for-debug)).
2. Start `nanvixd` in HTTP mode with the GDB server. `-log-to-stdout` shows its log, including the
   records of the GDB server, in the terminal:

   ```bash
   RUST_LOG=info ./bin/nanvixd.elf -http-addr 127.0.0.1:8080 -gdb-port 1234 -log-to-stdout
   ```

3. In a second terminal, spawn a guest that keeps running, such as `./bin/echo-rust-nostd.initrd`,
   which waits for input, with a `NEW` request (see [HTTP Mode](run-linux.md#http-mode)).
4. Press Ctrl+C in the terminal of `nanvixd`, in one of these cases:
   - while the VM waits for a GDB client to connect;
   - with GDB connected (see [Quick Start](#quick-start)), and the guest stopped at a breakpoint
     (for instance, `break kmain`, then `continue`);
   - with GDB connected, and the guest running (`continue`, with no breakpoint set).

Repeat steps 2 to 4 for each case. In each case, `nanvixd` exits promptly, and GDB reports that the
program was killed, or that the remote connection was closed (at the latest on its next command).
