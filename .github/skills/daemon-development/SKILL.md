---
name: daemon-development
description: Guide for developing and debugging Nanvix guest daemons. Use this when asked about daemon architecture or daemon changes.
---

# Daemon Development

Use this skill when the user asks about developing, modifying, or debugging system daemons in
Nanvix. Daemons are long-running system services that run in user-space and provide core OS
functionality.

## Daemon Overview

| Daemon   | Path                  | Target | Purpose              |
|----------|-----------------------|--------|----------------------|
| `memd`   | `src/daemons/memd/`   | Guest  | Memory management.   |
| `procd`  | `src/daemons/procd/`  | Guest  | Process management.  |

## Guest Daemons (`memd`, `procd`)

Guest daemons are `#![no_std]`, `#![no_main]` Rust binaries that run inside the Nanvix microkernel
environment. They communicate with the kernel through kernel calls (`sys::kcall`) and handle system
events/messages.

### Memory Daemon (`memd`)

- Handles page faults by terminating faulting processes and resuming exception events.
- Processes IPC requests for memory management.
- Uses `sys::kcall::pm::terminate()` and `sys::kcall::event::resume()`.

### Process Daemon (`procd`)

- Runs the process-management core of `proc` (`ProcessManager`, in `src/libs/proc/src/manager/`),
  which owns the process records, pending requests, and wait queues, and requests every side effect
  (message sends, signal posts, CPU time additions, and diagnostics) from an injected `Runtime`.
  `ProcessDaemon` (`src/libs/proc/src/daemon.rs`) is the thin adapter that receives the messages and
  implements the runtime with kernel calls and the guest logger. The unit tests drive the core on
  the host with a runtime that records the effects.
- Owns the kernel's scheduling events, which are process and thread lifecycle events: process
  creation, thread termination, and process termination, delivered in production order. When the
  kernel boots without procd (for example, a program that runs as a bare ELF), it releases these
  events as they commit, and `evctrl()` refuses to register any process for them (`ENOTSUP`).
- Handles IPC-based process management requests, such as `waitpid()`, and drops the waits of a
  thread when its termination event arrives. The VFS daemon (`vfsd`) receives a copy of every
  thread-termination event too, and drops the requests of the terminated thread.

## Building Daemons

```bash
# Build all daemons as part of the full build.
./z build -- all

# Guest daemons: GUEST_CARGO_BUILD_CMD.
```

Guest daemons also build for the host, where `run-unit-tests` runs their unit tests
(`test-guest-daemons`) and `lint-check` lints them with `--tests`: the guest target cannot build the
test harness. The host build leaves out the guest runtime, which the target-specific dependencies
of the daemon hold (see below), and replaces the entry point with the test harness.

Host-side daemons that the UserVM links in-process (`hostfsd`, `networkd`) are host libraries:
list them in `ALL_HOST_RUST_LIBS` (`Makefile`), so that `check`, `lint-check`, and
`run-unit-tests` cover them.

## Creating a New Guest Daemon

1. Create directory at `src/daemons/<name>/`.

2. Add `Cargo.toml`:

   ```toml
   [package]
   name = "<name>"
   version.workspace = true
   license-file.workspace = true
   authors.workspace = true
   edition.workspace = true

   [[bin]]
   name = "<name>"
   path = "src/main.rs"

   [dependencies]
   sys = { workspace = true }
   syslog = { workspace = true }
   # Additional dependencies as needed.

   # Guest runtime, which the host build of the unit tests leaves out.
   [target.'cfg(target_os = "nanvix")'.dependencies]
   nvx = { workspace = true }
   nvx-crt0 = { workspace = true, features = ["rust-main", "provides-allocator"] }
   sysalloc = { workspace = true }
   libc_string = { workspace = true }
   ```

3. Create `src/main.rs` with:

   ```rust
   // Copyright(c) The Maintainers of Nanvix.
   // Licensed under the MIT License.

   #![no_std]
   #![cfg_attr(not(test), no_main)]

   extern crate alloc;
   #[cfg(target_os = "nanvix")]
   extern crate libc_string;
   #[cfg(target_os = "nanvix")]
   extern crate nvx;
   #[cfg(target_os = "nanvix")]
   extern crate nvx_crt0;

   #[cfg_attr(not(test), unsafe(no_mangle))]
   pub fn main() {
       // Daemon implementation.
   }
   ```

4. Add the crate to the workspace `members` in root
   `Cargo.toml`.

5. Add the daemon name to `ALL_GUEST_DAEMONS` in
   `build/make/lists/guest-daemons.mk`.

## Coding Rules (Daemon-Specific)

- Guest daemons must be `#![no_std]`, and `#![no_main]` outside unit tests.
- Use kernel calls (`sys::kcall::*`) for system interactions.
- Handle IPC messages by parsing `SystemMessage` structures.
- Always handle errors gracefully — daemons must not crash.
- Log all errors with `error!` before returning.
- Use the `syslog` crate for logging within guest daemons.
