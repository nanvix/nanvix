# Deterministic Snapshotting in Standalone Mode

This document describes guidelines for taking and restoring deterministic snapshots in Nanvix
standalone build modes, with emphasis on interactions with RAMFS and host-mounted filesystems.

## 1. Overview

A snapshot captures the full execution state of a Nanvix guest VM at a specific point in time,
enabling fast warm-start restores that skip kernel boot, initrd loading, and daemon initialization.
Snapshots are supported by the standard Nanvix build.

A snapshot consists of two files stored in `snapshots/` relative to the working directory:

| Platform    | Memory file             | State file                  |
| ----------- | ----------------------- | --------------------------- |
| Linux/KVM   | `snapshots/<stem>.vmem` | `snapshots/<stem>.kvm.json` |
| Windows/WHP | `snapshots/<stem>.vmem` | `snapshots/<stem>.whp.cbor` |

Where `<stem>` is derived from the kernel filename (e.g., `kernel` from `bin/kernel.elf`).

## 2. What a Snapshot Captures

### 2.1 Deterministic State (Included)

| Component             | Storage      | Notes                                                                      |
| --------------------- | ------------ | -------------------------------------------------------------------------- |
| Guest physical memory | `.vmem` file | All pages, including kernel heap, stacks, and daemon data                  |
| vCPU registers        | State file   | RIP, RSP, general-purpose, segment, control registers                      |
| Interrupt controller  | State file   | LAPIC/IOAPIC state                                                         |
| Timer state           | State file   | PIT/LAPIC timer configuration                                              |
| RAMFS contents        | Guest memory | RAMFS is loaded into guest physical memory; any modifications are captured |
| vfsd state            | Guest memory | File descriptor table, pending queue, hostfs enabled flag                  |

### 2.2 Non-Deterministic State (Not Included)

| Component             | Reason                                                    |
| --------------------- | --------------------------------------------------------- |
| Host TSC value        | Host CPU timestamp counter continues independently        |
| Wall-clock time       | The pvclock wall-clock offset is refreshed from host UTC on restore |
| Kernel CSPRNG seed    | The kernel requests a fresh seed from the host after restore |
| IKC channels          | Host-side Tokio mpsc channels are recreated on each spawn |
| hostfsd worker thread | Host OS thread with open file descriptors; spawned fresh  |
| Host file descriptors | Kernel fd table entries are per-process, not serialized   |
| Network sockets       | Host kernel state; not captured                           |

Because a snapshot cannot capture the host I/O state of the guest, the VMM refuses a snapshot
while any of it is live (see §3.1).

## 3. Guidelines for Deterministic Snapshots

### 3.1 Rule: Snapshot While Host I/O Is Idle

A restored guest gets a fresh host: the files, sockets, and requests that the previous host held
for it are gone. So, before it writes the snapshot files, the VMM (`handle_snapshot()`, on KVM and
WHP alike) checks that the host holds no I/O state of the guest:

- The host handled every message that the guest sent before the snapshot request.
- No message of the host is in transit to the guest: it would be lost, and a restored guest would
  wait for it.
- No request waits in the I/O handler for the data that the guest sends after it.
- No hostfs request is in progress, and the hostfs worker holds no file or directory open for the
  guest.
- No network call is in progress, and the network daemon holds no endpoint (socket) for the
  guest.
- No exec supervisor of a session image took commands of the host (`::syscall::session`): the new
  host could not send commands to the restored supervisor, so the VMM refuses such a snapshot at
  once, without reporting it busy.

From this check until the snapshot files are written, the VMM also holds back the messages that
the host sends to the guest of its own accord, such as a signal that `nanvixd` delivers: a message
that reached the guest in between would be announced in the snapshot, but missing from the
restored VM.

Most of this state settles by itself, or once the guest runs on, which it cannot do while the VMM
checks it: the host handles the messages that the guest sent, and completes the hostfs requests and
network calls that it serves, while the guest receives a reply in transit only as it reads it, and
sends the data of a request that waits for it. While any such state is live, the VMM does not wait
for it, as the vCPU is stopped meanwhile, but reports the snapshot busy to the guest, through the
snapshot status register of the control registers (`DEFAULT_MICROVM_CTRL_SNAPSHOT_STATUS`), and
lets the guest run on. The kernel then gives the permission of the `snapshot` kernel option back,
sleeps for 5 ms, so that the other threads run and the kernel receives the replies, and requests the
snapshot again, for up to one second in all, even if a caught signal restarts `snapshot()`
(`SA_RESTART`). If the snapshot is still busy then, `snapshot()` fails with `EBUSY`, and the
snapshot stays allowed. So an application that requests its snapshot first thing, while replies of
the host to the startup of the daemons may still be in transit, gets its snapshot once they arrive.

Only the guest can close the host files and sockets that it holds open, which it keeps across any
retry. While any is open, once the rest of the host I/O of the guest settled (it may close them),
the VMM refuses the snapshot with an error that names the live state, for example
`snapshot refused: live host I/O (open hostfs descriptors: 1)`, and the VM ends with that error, as
it does when the guest requests a snapshot without the `snapshot` kernel option: `nanvixd` logs the
error and exits with status 255. The guest cannot catch the error, but a snapshot ends the VM
anyway.

The console-input subscription that vfsd takes at its startup is host state too, but the snapshot
keeps it: vfsd does not take it again, and without it, the host of a restored VM would never tell
vfsd of console input, so console reads would wait for good. Before it takes the snapshot, the VMM
writes the subscription to the console subscription register of the control registers
(`DEFAULT_MICROVM_CTRL_CONSOLE_SUBSCRIBED`), which the snapshot then holds, and the VMM of a
restored VM reads it back, so that its host notifies vfsd of console input as before.

A mounted hostfs does not prevent a snapshot: mounting hostfs only turns forwarding on in vfsd,
as the host starts the hostfs worker before the VM boots. The guest may mount and use hostfs
before the snapshot, provided that it closes the host files that it opened and that its hostfs
operations completed:

```text
boot → daemon init → [mount hostfs → open/read/close] → [snapshot] → workload
```

This ensures:

- The vfsd pending queue is empty — no orphaned IKC operations waiting for responses that
  will never arrive.
- The fd table contains no hostfs-backed descriptors — no stale `remote_fd` references to
  non-existent host file handles.
- RAMFS state is fully self-contained in guest memory — byte-for-byte reproducible.

### 3.2 Rule: RAMFS State is Part of the Snapshot

RAMFS data resides entirely in guest physical memory. Any files created, modified, or deleted
on RAMFS before the snapshot are captured and restored exactly. This makes RAMFS the safe
filesystem for pre-populating guest state before snapshotting:

```text
boot → create files on RAMFS → [snapshot] → restore (files are present)
```

### 3.3 Rule: HostFS Reinitializes on Restore

On snapshot restore, the host-side `standalone_io_handler` spawns a fresh `hostfsd-worker`
thread. This worker has:

- No open file descriptors from the previous session.
- No knowledge of the guest's pre-snapshot hostfs state.
- A clean mapping to the `-mount` directory (if provided).

As the snapshot holds no hostfs descriptor and no hostfs operation in progress (§3.1), this fresh
worker matches the restored guest. If hostfs was mounted when the snapshot was taken, it stays
mounted after the restore, and the new worker serves it. Otherwise, the guest calls
`mount("", "/mnt", "hostfs", 0)` after the restore to use hostfs. Either way, the restoring
`nanvixd` must get `-mount` for hostfs operations to succeed.

### 3.4 Rule: One Snapshot Per VM Lifetime

The kernel grants exactly one snapshot opportunity per boot, gated by the `snapshot` kernel
argument. After the snapshot is taken, subsequent `snapshot()` calls return an error. A snapshot
that the VMM reports busy until `snapshot()` fails with `EBUSY` does not use it up (§3.1).

## 4. Snapshot Workflow

### 4.1 Taking a Snapshot (Cold Boot Phase)

```text
nanvixd -snapshot bin/kernel.elf -- bin/snapshot-program.initrd
```

The guest program triggers the snapshot via:

```rust
::sys::kcall::pm::snapshot()?;
```

For C callers, the equivalent is:

```c
int ret = __kcall_snapshot();
assert(ret == 0);
```

This issues a kernel call that writes to I/O port `0x604` with the snapshot command. The VMM
intercepts the port-I/O exit, checks that no host I/O of the guest is live (§3.1), serializes guest
memory and CPU state to disk, and then ends the VM with exit status 0. While host I/O that settles
once the guest runs on is live, the VMM reports the snapshot busy instead, and the kernel requests
it again (§3.1).

**Prerequisites:**

- The kernel must be booted with the `"snapshot"` kernel argument.
- Standalone build mode is required.
- The guest holds no host file or socket open, and its other host I/O settles within a second
  (§3.1).

### 4.2 Restoring from a Snapshot (Warm Start)

```text
nanvixd -snapshot bin/kernel.elf -mount ./data -- bin/workload.initrd
```

When `-snapshot` points to an existing snapshot, the restore path:

1. Creates VM infrastructure (partition, virtual memory, vCPU).
2. **Skips** kernel, initrd, and RAMFS loading entirely.
3. Maps the `.vmem` file as guest physical memory (COW on WHP, `MAP_FIXED` on KVM).
4. Restores vCPU registers, interrupt controller, and timer state from the state file.
5. Refreshes the pvclock wall-clock offset using host UTC minus the restored monotonic time.
6. Advances the entropy generation in the control registers.
7. Sets `skip_next_snapshot = true` on KVM to prevent re-triggering.
8. Resumes execution from the instruction following the snapshot call.

The guest resumes as if `snapshot()` just returned `Ok(())`.

`CLOCK_MONOTONIC` reads pvclock nanoseconds since VM boot, without the wall-clock offset.
It resumes the snapshotted timeline without decreasing; time spent storing the snapshot is
not added to this clock. `CLOCK_REALTIME` adds the refreshed offset, so it reflects current
host UTC rather than the date at which the snapshot was taken. The same snapshot can therefore
be restored repeatedly without accumulating stale wall-clock time. Snapshots of older kernels
retain those kernels' clock semantics; create a new snapshot to use separate clocks.

On WHP, the offset is sampled again when the vCPU run-loop clock starts, so delays between
snapshot loading and execution (for example, profiler setup) do not leave UTC behind the host.

`getentropy()` draws from a kernel CSPRNG. When the entropy generation changes, the kernel requests
a fresh seed from the host before it serves the next request, and mixes it into the CSPRNG.
Restores of the same snapshot therefore draw different random bytes. Randomness that the guest
drew before the snapshot, such as the state of a user-space generator, is restored as is, so every
restore of the snapshot shares it.

### 4.3 The `skip_next_snapshot` Mechanism

On KVM, the vCPU's RIP remains on the `out` instruction that triggered the snapshot (KVM
does not advance RIP for I/O exits). On restore, KVM re-executes that instruction, generating
another snapshot command exit. The `skip_next_snapshot` flag causes the VMM to silently skip
this re-triggered request.

On WHP, RIP is advanced past the `out` instruction before the exit is delivered, so
re-triggering does not occur. The guard is present defensively.

## 5. Interaction with Host-Mounted Filesystem

### 5.1 Safe Patterns: Snapshot Before Mount, or With HostFS Idle

```text
[Cold boot]
  kernel boots → procd/memd/vfsd initialize → snapshot()

[Warm restore]
  resume → mount("", "/mnt", "hostfs", 0) → open/read/write on /mnt → umount → exit
```

In this pattern:

- The snapshot contains only kernel + daemon initialization state.
- HostFS is mounted fresh after each restore with a clean hostfsd worker.
- Each restore is deterministic regardless of host directory contents at snapshot time.

The guest may also mount and use hostfs before the snapshot, provided that hostfs is idle when it
requests the snapshot (§3.1):

```text
[Cold boot]
  kernel boots → mount hostfs → open/read/close on /mnt → snapshot()

[Warm restore]
  resume → open/read/write on /mnt (served by the new hostfsd worker) → exit
```

### 5.2 Refused Pattern: Snapshot With Host Files Open

```text
[Cold boot]
  kernel boots → mount hostfs → open files → snapshot()  ← REFUSED

[Warm restore]
  (no snapshot to restore: the VM ended with the error)
```

The VMM refuses this snapshot (§3.1), as its restore would break the guest:

- Guest FDs reference `remote_fd` values from the old hostfsd worker.
- The new hostfsd worker has no mapping for those remote FDs, and numbers the descriptors that it
  opens from 1 again, so a stale FD could reach a file that the restored guest opens later.
- Pending IKC operations in the queue will never receive responses: vfsd fails them with `EIO`
  after 30 seconds, and then declares hostfs lost until it is mounted again (see §5.3).

### 5.3 Future: Hostfs-Aware Snapshots

Snapshots with host files open, or with hostfs operations in progress, would need restore-time
recovery. On restore, the UserVM would tell vfsd that the host session changed, and vfsd would:

1. Declare hostfs lost at once, failing the operations in progress with `EIO`, as the stall
   watchdog of its pending queue does (`BACKEND_STALL_TIMEOUT` in
   `src/daemons/vfsd/src/pending.rs`) when callers get no reply from hostfsd for 30 seconds.
2. Invalidate the hostfs and socket FDs opened before the snapshot.
3. Require the guest to mount hostfs again, re-establishing the session.

None of this is implemented: the VMM refuses such snapshots instead (§3.1).

## 6. Warm-Start Benchmark Pattern

The canonical warm-start benchmark demonstrates the correct snapshot usage:

**Phase 1 — Create snapshot (once):**

```rust
UserVm::spawn(UserVmArgs {
    kernel_filename: "bin/kernel.elf",
    initrd_filename: Some("snapshot-rust-nostd.elf"),
    kernel_args: Some("snapshot"),  // grants one-shot permission
    snapshot_path: None,            // cold boot
    ramfs_filename: None,
    ..
});
// Guest calls snapshot(), VMM saves state, guest exits.
```

**Phase 2 — Measure restore latency (N iterations):**

```rust
let start = Instant::now();
UserVm::spawn(UserVmArgs {
    kernel_filename: "bin/kernel.elf",
    initrd_filename: None,                          // not needed
    kernel_args: None,                              // not needed
    snapshot_path: Some("bin/kernel.elf"),           // triggers restore
    mount_directory: Some("./data".to_string()),    // hostfs available post-restore
    ..
});
// Guest resumes, mounts hostfs, runs workload, exits.
latencies.push(start.elapsed());
```

## 7. Checklist for Deterministic Snapshots

- [ ] Build Nanvix.
- [ ] Pass `"snapshot"` as a kernel argument during the cold-boot phase.
- [ ] Take the snapshot before mounting hostfs, or once hostfs is idle (§3.1).
- [ ] Do not hold open hostfs file descriptors or sockets at snapshot time.
- [ ] Expect `snapshot()` to wait for the hostfs operations and network calls in progress, and to
      fail with `EBUSY` if they do not complete within a second (§3.1).
- [ ] On restore, provide `-mount <dir>` if hostfs access is needed post-restore.
- [ ] On restore, mount hostfs if it was not mounted when the snapshot was taken.
- [ ] RAMFS state from before the snapshot is available immediately on restore.
- [ ] Use `CLOCK_MONOTONIC` for elapsed guest time and `CLOCK_REALTIME` for current host UTC.
- [ ] Draw randomness that restores must not share with `getentropy()` after the restore.
