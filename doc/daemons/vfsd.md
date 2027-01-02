# Virtual Filesystem Daemon (vfsd)

The virtual filesystem daemon (`vfsd`) is the guest-side authority for filesystem process state.
It owns the mapping from each process to its file descriptors and current working directory, runs
local VFS operations, forwards host filesystem operations, and coordinates blocking console and
pipe I/O without blocking its main receive loop.

This document describes the implementation in
[`src/daemons/vfsd`](../../src/daemons/vfsd/src/main.rs). It focuses on the daemon architecture,
the protocols used at its boundaries, and the state machines observed by clients.

## Responsibilities

`vfsd` is responsible for:

- Initializing the in-guest VFS and mounting the root filesystem image at `/`.
- Maintaining per-process file descriptor, working-directory, and creation-mask state.
- Serving local filesystem, descriptor, pipe, terminal, and readiness operations.
- Routing `/mnt` and paths below it to the host filesystem daemon (`hostfsd`) once it is
  explicitly mounted.
- Tracking deferred HostFS requests until their IKC responses arrive.
- Parking and reviving blocking console and pipe operations.
- Keeping the namespace of POSIX named semaphores and parking blocked `sem_wait()` calls.
- Keeping the POSIX message queues and parking blocked `mq_send()` and `mq_receive()` calls.
- Keeping the `flock()` locks of open file descriptions and parking blocked `flock()` calls.
- Keeping the record locks of `fcntl()` and parking blocked `F_SETLKW` requests.
- Keeping the namespace of POSIX shared-memory objects and owning the kernel memory objects that
  hold their memory.
- Cloning and reclaiming filesystem state on fork, exec, and process exit.
- Reclaiming the requests of client threads that terminate while their siblings keep running.
- Tracking socket descriptors in the flat descriptor table and forwarding final endpoint closes to
  `networkd`.

Normal socket I/O is handled directly by `networkd`. Standard output and standard error writes are
normally sent directly to the kernel host-I/O path. These data paths bypass `vfsd`, although their
descriptors are still represented in its descriptor table.

## Architecture

```mermaid
flowchart LR
    app[Guest process]
    syscall[syscall and libposix]
    procd[procd]
    networkd[networkd]
    kernel[Kernel IPC and IKC]
    hostfsd[UserVM hostfsd worker]
    hostfs[Host directory]

    subgraph daemon[vfsd - one event-loop thread]
        loop[Message dispatcher]
        retry[HostFS retry timer]
        asm[Request assemblers]
        pending[HostFS pending queue]
        waits[Console and pipe wait tables]
    end

    vfs[In-guest VFS and process FD tables]

    app --> syscall
    syscall <-->|Filesystem IPC and bulk transfer| loop
    syscall <-->|Socket IKC| networkd
    syscall -->|stdout and stderr IKC| kernel
    procd <-->|Process-management IPC| loop
    kernel -->|Console availability IKC| loop
    kernel -->|Thread-termination events| loop
    loop <--> vfs
    loop --- asm
    loop --- pending
    retry -->|Due retry IPC| loop
    retry --- pending
    loop --- waits
    loop -->|HostFs requests over IKC| kernel
    kernel <-->|HostFs responses| hostfsd
    hostfsd <--> hostfs
    loop -->|Final socket close over IKC| networkd
```

The event loop is deliberately single-threaded. This makes the VFS current-process selector and
the daemon's static bulk-transfer buffers safe to use without locks. A helper thread owns only the
HostFS read-retry deadline map and sends due retries to the event-loop thread; it never receives
process IPC or accesses VFS state. HostFS operations and blocked device operations are recorded as
state and completed by later messages instead of waiting in a nested receive loop.

## Startup and Event Loop

Startup in [`main.rs`](../../src/daemons/vfsd/src/main.rs) proceeds as follows:

1. Read the daemon PID and attempt to initialize the VFS.
2. Acquire the I/O-management capability long enough to map the `RAMFS   ` MMIO region.
3. Attempt to mount either the `ROOTFS` entry of a multi-image or a legacy single image at `/`. The
   `ROOTFS` entry is mounted read-only if it carries the `FLAG_READONLY` flag, which lets the host
   choose the root semantics of each VM when it builds the multi-image. A legacy single image is
   always mounted writable.
4. Send a signup request to `procd`.
5. Wait for `SignupResponse`, buffering guest IPC and thread-termination events that arrive before
   signup completes.
6. Send a `ConsoleInputSubscribe` IKC request, which the host replies to with `ConsoleMode`.
7. Start the HostFS read-retry timer thread.
8. Create the request assemblers, HostFS pending queue, and console and pipe wait tables.
9. Poll the console (a `PollInputRequest` of no byte), and wait for the reply of the host
   (`PollInputResponse`), which comes after its `ConsoleMode`, if it sends one, to apply the mode
   (a terminal, or a pipe: `vfs_console_device_set_pipe_mode()`) before serving any request, so
   that no input is cooked in another mode. A `ConsoleInputAvailable` that arrives meanwhile is
   kept, guest IPC and thread-termination events are buffered, as during signup, and other messages
   are logged and discarded. A shutdown request of `procd` ends the wait too.
10. Dispatch the buffered messages, in arrival order, and enter the main receive loop.

Root-image initialization failures are logged and startup continues. Failure to send the console
subscription or the poll, or to receive a message while waiting for the reply, is fatal. A host that
sends no `ConsoleMode` (one of an older Nanvix version) expects a terminal, which `vfsd` keeps, with
a warning: as the host serves the subscription and the poll in order, no mode comes after the reply.
That host must speak the console protocol of `vfsd` and answer the poll: else, `vfsd` may wait.

The main loop receives every message through `__kcall_recv()` and dispatches by transport:

- `MessageType::Ipc` carries guest system calls and trusted process-management messages.
- `MessageType::Ikc` carries HostFS responses, console notifications, and acknowledgements for
  fire-and-forget I/O.
- `MessageType::ThreadTerminationEvent` reports a terminated thread (see
  [Thread Termination](#thread-termination)).
- Other message types are unexpected and are logged and ignored.

Only a `Shutdown` process-management message from `procd` terminates the loop. HostFS and console
work is completed in this same loop, so no operation may wait synchronously for a HostFS response
or for terminal or pipe readiness.

## Module Map

| Module            | Responsibility                                                     |
| :---------------- | :----------------------------------------------------------------- |
| `main.rs`         | Startup, state allocation, and the IPC/IKC event loop.             |
| `init.rs`         | VFS initialization and root image mounting.                        |
| `ipc.rs`          | Sender identity, protocol parsing, dispatch, and process events.   |
| `assembler.rs`    | Assembly and dispatch of multipart guest requests.                 |
| `handler/`        | Local operations and routing to pipes, consoles, HostFS, and poll. |
| `hostfs.rs`       | HostFS path classification and IKC request encoding.               |
| `pending.rs`      | HostFS operation correlation and response completion.              |
| `console_wait.rs` | FIFO of parked console readers and retry state.                    |
| `pipe_wait.rs`    | Per-pipe FIFOs of parked readers and writers.                      |
| `thread_exit.rs`  | Reclamation of the requests of terminated client threads.          |
| `networkd.rs`     | Best-effort forwarding of final socket endpoint closes.            |
| `error.rs`        | VFS error translation and response construction.                   |

## State Ownership

The daemon keeps protocol state separate from filesystem object state:

| State                 | Key               | Contents and purpose                                    |
| :-------------------- | :---------------- | :------------------------------------------------------ |
| VFS process registry  | PID               | Descriptor slots and limits, cwd, umask, generation.    |
| Request assemblers    | `(PID, TID, header, request ID)` | One multipart guest request.                |
| HostFS pending queue  | `OperationId`     | Caller PID/TID, operation kind, and its buffered state. |
| Pipe wait table       | Stable pipe ID    | FIFO readers, FIFO writers, and read-retry marker.      |
| Console wait table    | Global FIFO       | Blocked reads, input token, and delivery-retry marker.  |
| Long HostFS responses | One slot per kind | In-progress readlink or readdir response stream.        |
| Named semaphores      | Name, or PID and `sem_t` address | Value, FIFO waiters, and references.        |
| Message queues        | Name, or PID and descriptor | Messages, FIFO senders and receivers.            |
| `flock()` locks       | File identity, host file ID, or device and inode | Lock of each description, FIFO waiters. |
| Record locks          | Same as the `flock()` locks | Locked ranges of each process, FIFO waiters.          |
| Shared-memory objects | Name, or PID and descriptor | Mode, size, open descriptions, memory object.    |

Pipe bytes and endpoint reference counts live in the VFS library, not in the wait table. File
descriptor slots reference shared open-file descriptions, so duplicated and inherited descriptors
share offsets and backend objects. The caller PID selects the process table; the caller TID selects
the exact thread mailbox and bulk-transfer endpoint.

The pipe, console, named semaphore, message queue, and `flock()` wait tables each hold at most four
requests of a thread (`MAX_ACTIVE_REQUESTS`), each under its own request ID, so a process parks at
most four requests per thread in each of them, whatever it sends. The C library keeps at most that
many requests of a thread active, one for each blocking call nested through signal handlers, and a
parked request keeps its ID active until `vfsd` answers or withdraws it, so the bound never refuses
a request of the C library. A request beyond the bound of its table, or with the PID, TID, and
request ID of one that the table holds, fails with `ResourceBusy` (`ENOLCK` for `flock()`). As for
any failed read, a caller that waits in a tagged pull is released with a deferred empty push before
the response, while a pipe writer, which waits for the response, gets it at once. Refusals are not
logged, and neither are deferred empty pushes that the kernel refuses because the thread holds as
many unpulled ones as it allows, so that a client cannot flood the log.

Before dispatching most guest requests, `vfsd` binds the VFS library to the kernel-stamped caller
PID. Deferred HostFS completions and parked console or pipe revivals restore their saved PID because
another client's request may have changed the selector. `ResolveFdRequest` is the payload-PID
exception described below.

## Common Message Protocol

### Envelope and Addressing

Every exchange starts with a fixed-size `Message` from the `sys` crate. Its important fields are:

- `message_type`: selects IPC, IKC, or another kernel message path.
- `source`: a `(PID, TID)` identity.
- `destination`: the destination process and, for replies, the destination thread.
- `status`: zero on success or an `ErrorCode` on failure.
- `payload`: a fixed-size protocol payload.

For guest IPC, the kernel stamps `source` while sending. `vfsd` normally treats the source PID as
the authoritative process-state key and the source TID as the reply target. `ResolveFdRequest` is
an exception: it carries a PID in its payload, and its handler selects that PID's descriptor table
for the route-cache query.

Guest filesystem payloads contain a `SystemCallMessage`:

```text
+-------------------------+----------------+------------------------+
| Operation kind          | Request ID     | Operation payload      |
+-------------------------+----------------+------------------------+
```

The header determines how the remainder is decoded. The 32-bit request ID is allocated
monotonically per client thread and echoed in every response part. Unknown headers and malformed
messages receive `InvalidMessage`. Successful and error replies copy the requesting PID and TID;
the exact TID controls mailbox routing.

Client receive helpers wait for the active request ID and expected daemon source. A response for
another active request is placed in a bounded per-thread stash, while an inactive ID is logged and
dropped as stale. This permits a signal handler to run a nested RPC without consuming the response
that belongs to the interrupted call. The helpers wait with a guarded receive, which the kernel does
not let wait while the stash holds a response for the request, so that a response that a handler
stashes after the helper checked the stash, or while the kernel restarts a receive that a handler
installed with `SA_RESTART` interrupted, ends the wait instead of being waited for.

### Single-Message RPC

Most descriptor operations fit in one request and one response. Examples include `close`, `dup2`,
`lseek`, `fsync`, `ftruncate`, `fcntl`, descriptor metadata changes, pipe creation, and socket
registration. A handler either returns a response immediately or records deferred state and returns
no message.

Positioned reads and writes (`pread` and `pwrite`) are also single-message exchanges: their data
travels inline in the message payload rather than through a bulk transfer, so they are bounded by
the fixed payload size. On a HostFS descriptor, `vfsd` forwards them to `hostfsd` at their own
offset and replies once `hostfsd` answers, so they neither use nor change the file offset.

Operations with a larger response, including `fstat`, `fstatvfs`, `getcwd`, and `getdents`, still
use a single-message request but return response parts.

### Multipart RPC

Variable-length requests use `SystemCallMessagePart` framing:

```text
+-------------+-------------+--------------+----------------------+
| total_parts | part_number | payload_size | part payload         |
+-------------+-------------+--------------+----------------------+
```

The client sends parts numbered from zero. `vfsd` stores them in an assembler keyed by caller PID,
caller TID, request header, and request ID. Once complete, it deserializes and dispatches the
logical request. Assembly errors discard that stream and return `InvalidMessage`.

Multipart guest requests cover:

- Path operations: `openat`, `renameat`, `unlinkat`, `mkdirat`, `chdir`, `faccessat`, `symlinkat`,
  `linkat`, and `readlinkat`.
- Path metadata operations: `fstatat`, `statvfs`, `utimensat`, `fchownat`, and `fchmodat`.
- `mount`, `umount`, and `poll`.
- `sem_open` and `sem_unlink`.
- `shm_open` and `shm_unlink`.

Multipart responses use the same framing for `fstat`, `fstatat`, `fstatvfs`, `statvfs`, `getcwd`,
`getdents`, `readlinkat`, and `poll`. A client sends all request parts before waiting and receives
response parts until the declared `total_parts` is complete.

Incomplete assemblers have no timeout, but their count is bounded. At capacity, `vfsd` evicts one
incomplete stream and answers it with `NoBufferSpace`; exec and process exit purge streams owned by
the affected process, and thread termination purges those of the terminated thread.

### Bulk Read and Write

Read and write data is transferred separately from metadata so it can span the fixed message
payload. Reads and writes use scatter/gather-bounded chunks, and each chunk performs one protocol
exchange. A read stops after an exchange unless its `ReadResponse` sets the `MORE` flag: a regular
file sets it when it filled its reply up to its per-request limit (64 KiB for the local file system,
the inline read capacity for HostFS), so a `read()` returns every byte that fits in its buffer up to
the end of the file. Pipes, terminals, and the console never set it, so a `read()` of a stream makes
a single exchange and returns the bytes available. A read that fails after it transferred bytes
returns them instead of the error. Writes continue after positive short writes, and HostFS caps each
write exchange to its inline write capacity. Likewise, a write that fails after it wrote bytes
returns their count instead of the error, whatever the error, so that a caller that retries does not
write them twice. An error that persists is reported by the next write.

Every read and write checks the access mode of the open file description of its descriptor before
any data moves: `read()` and `pread()` through a descriptor that is not open for reading, and
`write()` and `pwrite()` through one that is not open for writing, fail with `EBADF`, as POSIX
requires, on every file system, whatever the offset and the size of the file, and change neither the
file nor the offset. So do `readv()` and `writev()`, which libposix carries out as reads and writes.
Pipes, terminals, the console, and the null device also fail with `EBADF` through a descriptor that
does not permit the transfer.

Guest-vfsd bulk rendezvous carry the same request ID as their metadata message. The kernel matches
on source TID, destination TID, and request ID, so a signal handler's nested transfer cannot consume
the interrupted operation's data. Clients block catchable signals between sending metadata and
registering the tagged transfer; the kernel atomically restores the previous signal mask after the
transfer becomes visible to vfsd. Initial daemon handshakes are bounded, and deferred deliveries
use nonblocking probes so an interrupted caller cannot stall the daemon event loop.

Direct host-I/O and socket transfers carry the request ID through `GuestSgBulkHeader` and
`HostBulkTransferHeader`. UserVM retains metadata requests in a bounded queue and matches an
arriving bulk frame by source PID, source TID, and request ID instead of assuming frame adjacency.
Ordinary unmatched metadata expires after five seconds; counted console polls are trusted VFSD
traffic and retain reserved queue capacity.
UserVM gives each pull from the host a transfer identifier, which it writes into the
`GuestSgBulkHeader` of the pull. The completion of the pull carries it, and the kernel wakes the
puller by it. A pull that ends before its reply arrives, because its timeout expires or a signal
interrupts it, cancels its transfer with a `GuestSgBulkCancel` vmbus message before it returns, so
the host never writes the buffer of the pull afterwards: UserVM discards the data of the reply, and
still delivers its completion, which matches no pull.

A read exchange is ordered as follows:

1. Client sends `ReadRequest(fd, count)`.
2. Client calls `__kcall_pull_tagged()` and waits for `vfsd` to push bytes.
3. `vfsd` pushes data, EOF as an empty transfer, or an empty transfer before an error.
4. Client receives `ReadResponse` and verifies that its count matches the bytes pulled. If the
   response sets `MORE`, the client starts another exchange for the rest of its buffer.

A write exchange reverses the bulk direction:

1. Client sends `WriteRequest(fd, count)`.
2. Client calls `__kcall_push_tagged()` and `vfsd` performs the matching tagged pull.
3. `vfsd` writes or parks the operation.
4. Client receives `WriteResponse`.

`vfsd` waits at most 100 ms for the payload of a write. When that pull times out, because the
client abandoned the request, registered its push too late, or stopped pushing before `vfsd` reached
the request, `vfsd` logs the request (PID, TID, descriptor, and request ID) and drops it without a
response, so a missing payload cannot stall the event loop. A push that no pull consumes times out
after one second. Every write handler pulls the payload before it touches the descriptor, and the
pull is tagged with the request ID, so a timed-out push means that `vfsd` accepted none of its
bytes, and never will. The client therefore submits the chunk again with a new request ID, up to
three times, before `write()` fails with `ETIMEDOUT`, or returns the count of the bytes that earlier
chunks wrote. As between chunks, a caught signal delivered meanwhile ends the operation instead.

For an accepted exchange, the data transfer precedes the metadata response. In particular, every
read error must first push an empty buffer; otherwise the client would remain blocked in
`__kcall_pull()` and never see the error response.

Terminal control (`tcgetattr`, `tcsetattr`, and window-size queries) uses the same bulk mechanism
to move the `termios` and `winsize` structures, and follows the same ordering rule: a failed *get*
releases the caller with an empty push before its error response.

## Protocol Families

### Local VFS Protocol

Local path and descriptor operations are executed against the in-guest VFS selected by the caller
PID. The handler layer translates VFS errors to `ErrorCode`, constructs the operation-specific
response, and sends it to the caller TID. The root process's standard console descriptors are
seeded lazily before its first VFS-visible operation; children inherit those slots during fork.

`ResolveFdRequest` exposes the route, backend descriptor, and descriptor-table epoch used by the
client-side route cache. Descriptor-table mutations update the epoch so clients can invalidate
stale routes. Unlike ordinary dispatch, this handler selects the process table using the PID in the
request payload.

An `openat` with `O_CLOEXEC` sets `FD_CLOEXEC` on the new descriptor, and one with `O_CLOFORK` sets
`FD_CLOFORK`, whatever the file, including a HostFS file once `hostfsd` opened it. `vfsd` creates
the slot with these flags in place, so no fork or exec can observe the descriptor without them.

The open file description of a file records the status flags `O_APPEND`, `O_NONBLOCK`, and `O_SYNC`
that `openat` was given, which `F_GETFL` reports, and of which `F_SETFL` sets and clears `O_APPEND`
and `O_NONBLOCK`. Each `write` through a description with `O_APPEND` writes at the end of the file,
so that it appends, wherever the offset was, and moves the offset to the end of the write only once
it succeeds: `vfsd` serves one request at a time, so no other write comes in between. A `pwrite`
writes at its offset either way. On a HostFS file, `hostfsd` performs the append (see
[HostFS Protocol](#hostfs-protocol)). The open file descriptions of a RAMFS file share one FAT
handle of it, so that each sees what the others write and appends after it, with its own offset and
access mode; one that only reads a file of a permanent mount, such as the root file system, may read
it in place, up to its size at the open. A RAMFS file renamed while open, or whose directory is,
stays open under its new path; one unlinked while open, or that a rename replaces, keeps its data
for its descriptions under a hidden name in the root of its mount, unlisted, until they are closed.

A `PipeRequest` carries the per-descriptor flags (`FD_CLOEXEC` and `FD_CLOFORK`) of both new
descriptors and the open file status flags (`O_NONBLOCK`) of both new open file descriptions, which
libposix derives from the `O_CLOEXEC`, `O_CLOFORK`, and `O_NONBLOCK` flags of `pipe2()`. A
`Dup2Request` carries the per-descriptor flags of the target descriptor, which libposix derives from
the `O_CLOEXEC` and `O_CLOFORK` flags of `dup3()`, and which `dup2()` leaves clear. `vfsd` creates
or re-points the slots with these flags in place, and rejects unknown flags with `EINVAL`. libposix
rejects a `dup3()` of a descriptor onto itself with `EINVAL` before it sends a request.

A `ResourceLimitRequest` gets the soft and hard limits of the caller on a resource, and sets them if
it carries new ones. `vfsd` keeps the limits on open files (`RLIMIT_NOFILE`) of each process; the C
library answers for the other resources, whose limits are fixed. A soft limit above the hard limit
fails with `EINVAL`, and raising the hard limit with `EPERM`. Either limit may be lowered, also
below descriptors that are open, which stay usable. Allocating a descriptor at or above the soft
limit fails with `EMFILE`, `dup2()` and `dup3()` onto one with `EBADF`, and `F_DUPFD` from one with
`EINVAL`. A child of `fork()` gets the limits of its parent, and `exec()` keeps them.

`/dev/stdin`, `/dev/stdout`, and `/dev/stderr` name the caller's descriptors `0`, `1`, and `2`.
Opening one duplicates the named descriptor as if by `dup`, rather than reopening the underlying
file as Linux does: the new descriptor shares the open file description, so the file offset and
status flags are shared, a `dup2` redirection of the standard descriptor is followed, and
`O_TRUNC`, `O_APPEND`, and `O_NONBLOCK` have no effect. Only `O_CLOEXEC` and `O_CLOFORK` take
effect, as flags of the new descriptor. The open fails with `EACCES` if it requests access that the
description does not permit, with `EEXIST` for `O_CREAT | O_EXCL`, and with `ENOENT` if the named
descriptor is closed. `OpenAtResponse` reports the duplicate's route and backend descriptor, so a
console, socket, or HostFS target keeps its routing. `stat` and `access` follow the named
descriptor, and `stat` of an alias whose descriptor is open on HostFS is forwarded to `hostfsd`.
`getdents` reports the aliases as `DT_UNKNOWN`. They cannot be created, removed, renamed, or used
as a working directory, and their timestamps cannot be changed.

`statvfs` and `fstatvfs` report the statistics of the file system that holds a file, with 64-bit
fields that the C library fits into `struct statvfs`. A FAT mount reports its clusters as blocks,
all free blocks as available, and no file nodes. Devices, pipes, sockets, and console streams report
4096-byte blocks and zero counts. Every file system sets `ST_NOSUID`, a read-only mount also
`ST_RDONLY`, and `f_fsid` is the `st_dev` that `stat` reports. Paths routed to HostFS, HostFS
descriptors, and aliases of HostFS descriptors report the statistics of the host file system, which
`vfsd` asks `hostfsd` for.

### Pseudo-Terminals

Opening `/dev/ptmx` allocates a pseudo-terminal pair at the lowest free index `n`, below 64, and
returns its master. Its slave is `/dev/pts/<n>`, which `/dev/pts` lists while the master is open.
The slave is locked until a `TIOCSPTLCK` request on the master unlocks it (`unlockpt()`), and
opening it while it is locked fails with `EIO`. `TIOCGPTN` on the master returns `n` (`ptsname()`).
Both ends resolve to the pseudo-terminal route, which makes them terminals for `isatty()`, and
`fstat` reports them as character devices: `/dev/ptmx` with the device number `makedev(5, 2)`, and
`/dev/pts/<n>` with `makedev(136, n)`, from which `ttyname_r()` names the slave.

Each pair has a line discipline of its own, which starts with the terminal attributes of the console
and an empty window size. `TCGETS`, `TCSETS`, `TIOCGWINSZ`, and `TIOCSWINSZ` on either end reach it.
The bytes written to the master are the input of the slave: the line discipline cooks them, echoes
them to the master, and a read of the slave returns them. The bytes written to the slave, and the
echo, are read from the master, with each newline preceded by a carriage return while `OPOST` and
`ONLCR` are set. Each direction is a queue of 4096 bytes. The pipe handlers serve the reads and the
writes of both ends, and park the callers that would block on the wait channel of the queue, as on
the identity of a pipe, so `O_NONBLOCK`, `poll`, and signal cancellation behave as for a pipe. Each
pair has two channels, which never take the identity of a pipe, and the callers parked on both are
revived together, as a write to the master adds echo to the other queue. A write that does not fit
is partial, echo that does not fit is dropped, and the bytes that would make a canonical line longer
than the input queue are dropped, though echoed. As on the console, `VMIN` and `VTIME` only matter
when both are zero, where a read of an empty slave in non-canonical mode returns 0 at once;
otherwise such a read returns once a byte is queued, and `poll` reports the slave readable once a
read returns a byte or end-of-file.

Closing the master hangs the slave up: the slave leaves `/dev/pts`, a read of it returns the input
left and then end-of-file, a write to it fails with `EIO`, and `poll` reports `POLLHUP`. Once every
slave that was opened is closed, a read of the master returns the output left and then fails with
`EIO`, and `poll` reports `POLLHUP`, until the slave is opened again. The master can still write,
as on Linux: its input waits for the next slave. A pair, and its index, are reclaimed once its
master and every slave are closed, by `close`, `dup2`, `exec`, or the exit of their processes. A
parked request finds its descriptor again by number, so closing a descriptor, or replacing it with
`dup2`, fails the reads and the writes that its process parked on it with `EBADF`. A parked write
that fails after it transferred part of its bytes returns their count instead.

The pairs carry data only: a slave is never a controlling terminal. `TIOCSCTTY` fails on either end
with `EPERM`, and `TIOCGPGRP`/`TIOCSPGRP` with `ENOTTY`. The characters that `ISIG` enables flush
the input of the slave but signal no process, and closing the master sends no `SIGHUP`.

### HostFS Protocol

HostFS forwarding is disabled at boot. A client enables it with
`mount("", "/mnt", "hostfs", 0)`. While enabled, `/mnt` and paths below it are routed to
`hostfsd`; other paths remain local. `umount("/mnt")` disables new path routing.

HostFS requests use `MessageType::Ikc` and the `hostfs-api` encoding. A single-message request has
this logical layout:

```text
+-------------------------+----------------+------------------------+
| HostFs request header   | OperationId    | Operation payload      |
+-------------------------+----------------+------------------------+
```

The forwarding flow is:

1. Check that the pending queue admits the operation: it has capacity, and the backend is not lost.
2. Allocate an `OperationId` and encode it into the request.
3. Send the IKC request and retain a `PendingOp` before returning to the event loop.
4. Match the IKC response by `OperationId`.
5. Rebind the VFS to the saved PID when required, apply descriptor-state changes, and reply to the
  saved TID.

Most handlers send first and insert the pending record immediately afterward. This is race-free
only because the event loop is single-threaded and cannot process the response until the handler
returns. Close and positioned reads and writes reserve their pending entry before sending and remove
it if the send fails.

The protocol supports open, close, read, write, seek, flush, truncate, timestamp and ownership
updates, permission and access checks, hard links, mkdir, rmdir, unlink, rename, stat variants,
file-system statistics, symlink, readlink, and directory iteration. Variable-length HostFS path
requests use the same multipart framing as guest long messages, with the operation ID at the start
of the assembled body.

A successful stat answers with two messages: its metadata, then a continuation with its timestamps.
File-system statistics also answer with two messages: the block counts, then a continuation with the
file-node counts, flags, and maximum name length. Windows hosts report no file-node counts, so they
report zero, as FAT does.

`getdents` is a multi-round-trip operation. `hostfsd` returns one directory entry for each
`HostFsReadDirRequest`; `vfsd` retains the pending operation, appends the entry, and sends another
request with the same operation ID until the requested count or end-of-directory is reached.
Long readlink targets and long directory-entry names arrive as multipart response streams.
The listing cursor of a HostFS directory lives in its open file description in `vfsd`, so `vfsd`
serves seeks of a HostFS directory without forwarding them. Seeking a directory to offset zero
rewinds its listing, which is how `rewinddir()` resets a directory stream on every file system;
`hostfsd` lists the directory again when a listing restarts at its first entry.

Single-message responses are checked against the operation kind stored in `PendingOp`. Long
readdir responses also require a pending `Getdents` operation. Long readlink responses are matched
by operation ID only, and their completion path asserts that the pending kind is `Readlink`.

Read, write, and seek requests on one remote open-file description are serialized so asynchronous
HostFS completion cannot reorder shared-offset updates. Reads and writes use explicit positional
requests; the local shared offset advances only after successful data delivery or write completion.
The writes of a descriptor whose open file description has `O_APPEND`, which `openat` or `F_SETFL`
set, are the exception: `vfsd` sends them without an offset, `hostfsd` appends them to the end of
the host file, and the shared offset then moves to the end of the file that `hostfsd` reports.
A completed read whose caller has not registered its pull is retained and retried with bounded
backoff by the helper timer thread. A request that arrives while an earlier one, live or abandoned,
is still outstanding is rejected with `OperationAlreadyInProgress`. Clients yield and retry it for
at most five seconds, then fail it with `OperationTimedOut`, so a late response that never arrives
cannot stall later I/O on the descriptor forever. Positioned reads and writes are not serialized:
they carry their own offset, and their completion leaves the shared offset unchanged. Because
`hostfsd` reports the `EBADF` of an I/O through a host handle that does not permit it as a generic
failure, which maps to `EPERM`, vfsd checks the access mode of every read and write, positional or
not, before it forwards it: a `read()` or `pread()` of a descriptor that is not open for reading, or
a `write()` or `pwrite()` of one that is not open for writing, fails with `EBADF` in vfsd, as on the
local file systems, also on a read-only mount, for which `hostfsd` would report `EROFS`. For the
same reason, a `pread()` of a hostfs directory fails with `EISDIR` in vfsd.

The pending queue holds at most 64 operations and tombstones. Operation ID zero is reserved for
`FIRE_AND_FORGET`, which is used for cleanup closes that have no waiting client. Responses for that
ID are discarded. Exec, process exit, thread termination, and interrupted HostFS reads turn pending
operations into tombstones, which keep their IDs reserved for 30 seconds so that late responses
cannot complete other operations. A successful late open is closed remotely; other late responses
are discarded. An expired tombstone is reclaimed when the queue needs its slot, and a response that
arrives afterward is dropped.

A watchdog guards the host-side worker. If callers wait on `hostfsd` for 30 seconds while no HostFS
response arrives, `vfsd` declares the backend lost: the waiting operations fail with `IoErr`, their
IDs become tombstones, and the mount is dead. While it is dead, path operations under a mounted
`/mnt` and operations on HostFS descriptors fail with `IoErr` without being forwarded, and closing a
HostFS descriptor releases it locally and sends a best-effort remote close. `umount` works on a dead
mount, and only a later successful `mount` accepts HostFS operations again. Descriptors opened
before the loss then work again, because the host-side worker is the same. `vfsd` never reconnects
by itself.

### Console Protocol

At startup, `vfsd` sends a console-input subscription, which the host answers with `ConsoleMode`
before any input notification: whether the console is a terminal (line editing, echo, and
terminal-generated signals), or a pipe, which passes every input byte as it is
(see [Startup and Event Loop](#startup-and-event-loop)). The console-input broker of the host then
sends `ConsoleInputAvailable` over IKC whenever input awaits, after `ConsoleMode`. Both reach `vfsd`
from the kernel sender, the only sender from which it accepts them. A VM
restored from a snapshot keeps the subscription, which the snapshot holds (see
[Snapshotting](../snapshotting.md), §3.1), so `vfsd` does not send it again.
It keeps its mode too, as the host sends no `ConsoleMode`, unless the snapshot predates the
subscription: `vfsd` then subscribes, and gets the mode of the restoring request. A snapshot that a
build before Nanvix 0.24.472 took after the subscription does not hold it, so the host of the
restored VM never notifies `vfsd` of input: recreate such a snapshot with a newer build.

A console read follows this service-side protocol:

1. Queue the reader by caller PID/TID, descriptor, and requested byte count.
2. If cooked input or EOF is already buffered, try to serve the FIFO head immediately.
3. Otherwise leave the client blocked in its bulk pull and return to the event loop.
4. On an input notification, send `PollInputRequest` to fetch an immediate raw-input snapshot.
5. Run the terminal line discipline, echo bytes through host I/O, and forward generated terminal
   signals to `procd`.
6. Push cooked bytes or EOF to the reader, then send `ReadResponse`.

Nonblocking reads receive `TryAgain` when no cooked data is ready. A revive uses a zero-duration
push so a client that has not registered its pull cannot stall the event loop. In that race,
`vfsd` sends itself `ConsoleReadRetry` and tries again after yielding.

If a signal interrupts the client's pull, the client sends `ConsoleReadCancelRequest`. `vfsd`
removes reads for that PID/TID and returns `ConsoleReadCancelResponse`, which the client drains
before reporting interruption. If it removed a read, `vfsd` first serves the reads that now head the
queue, as after a thread termination, so that one with a queued error or `TryAgain` gets it at once.

### Pipe Protocol

Pipe contents and endpoint counts live in the VFS. `PipeWaitTable` adds the suspend/revive state
needed for blocking I/O and is keyed by a stable, non-recycled pipe ID.

- An empty blocking read with writers still open is queued in the pipe's reader FIFO.
- A full blocking write is queued in the writer FIFO after `vfsd` has pulled and retained its data.
- A complementary read or write runs `rebalance`, alternating writer and reader wakeups until no
  further progress is possible.
- Closing the last writer drains buffered data and then wakes readers with EOF.
- Closing the last reader fails parked writers with `BrokenPipe`.
- `O_NONBLOCK` returns `TryAgain` instead of parking.

Reader revival uses a zero-duration push and peeks before consuming pipe bytes. If the reader has
not registered its pull yet, `vfsd` preserves the bytes, sends itself `PipeReadRetry`, and retries
through the event loop.

A parked request names its descriptor by number, which each wakeup resolves again, so it could reach
another file once its process closed the descriptor, or replaced it with `dup2` or `dup3`. `vfsd`
therefore completes the requests that the process parked on the descriptor at once, even if their
callers run signal handlers: a read, or a write that wrote nothing, fails with `EBADF`, and a write
that wrote some of its bytes returns their count. POSIX leaves this case unspecified, and Linux lets
such a request go on. The requests of other processes, and those through other descriptors of the
pipe, keep waiting in order, and proceed if only a failed one held them up. A descriptor that is
replaced with a duplicate of it keeps its open file description, so its requests go on, too. Each
request of a `write()` larger than a page resolves the descriptor, though: if it is replaced between
two of them, while none is parked, the rest of the bytes still goes to the new file.

When a signal interrupts a parked pipe operation, the client sends `PipeOpCancelRequest`. The
daemon removes operations matching the kernel-attested PID/TID and request ID, then returns
`PipeOpCancelResponse`, including the number of write bytes already accepted. It then rebalances
the pipe of the removed operation, so that a request queued behind it, such as a write that fits in
the free space, proceeds at once. A normal completion may race with cancellation, so the client
drains matching `ReadResponse` or `WriteResponse` messages until it receives the cancellation
acknowledgement.

### Named Semaphore Protocol

`vfsd` keeps POSIX named semaphores in the `SemaphoreTable` of the VFS library. A semaphore has a
value, a FIFO of parked waiters, and the processes that have it open. It persists, even while no
process has it open, until `sem_unlink()` removes its name and no process has it open.

`sem_open()` and `sem_unlink()` send the name, without its leading slashes, in multipart requests.
`sem_open()` also sends `O_CREAT` and `O_EXCL`, the initial value, and the address of a `sem_t` that
the client allocated. If the process has the semaphore open already, `vfsd` adds a reference and
returns the address of the earlier `sem_t`, and the client frees the new one. Otherwise the process
gets the semaphore under the new address. The other requests (`sem_close()`, `sem_post()`,
`sem_wait()`, `sem_trywait()`, and `sem_getvalue()`) name the semaphore by that address, which
`vfsd` resolves for the kernel-attested caller PID. The `sem_t` of a named semaphore only holds the
mark that routes these calls to `vfsd`: 0 in `__lock`, which `sem_init()` sets to
`PTHREAD_MUTEX_INITIALIZER` for an unnamed semaphore. The C library thus keeps no table of its own.

A `sem_wait()` follows the pipe-style parking:

1. Client blocks catchable signals, sends `SemaphoreWaitRequest`, and calls a tagged pull that
   restores its signal mask, bounded by the deadline of `sem_timedwait()`.
2. `vfsd` decrements a positive value at once, or queues the caller.
3. A post hands the semaphore to the first queued waiter instead of incrementing the value: `vfsd`
   registers a deferred empty push for the waiter, then sends `SemaphoreWaitResponse`. A waiter
   whose thread is gone is skipped.
4. Client completes its pull and receives the response.

If a signal or the deadline ends the pull, the client sends `SemaphoreWaitCancelRequest`. If `vfsd`
still has the wait queued, it removes it and the call fails with `EINTR` or `ETIMEDOUT`. Otherwise
the semaphore was granted first: the client completes its pull and takes the response.

`fork()` gives the child the references of the parent under the same addresses. The fork clone
comes after the kernel duplicated the parent, so the C library keeps the other threads of the
parent from opening or closing named semaphores until `vfsd` acknowledged it. `exec()` and
process exit close every semaphore that the process has open and drop its queued waits. A thread
that terminates while its siblings keep running only loses its queued wait (see Thread
Termination). A thread that still waits for a semaphore when it is destroyed fails with `EINVAL`.

### Message Queue Protocol

`vfsd` keeps POSIX message queues in the `MessageQueueTable` of the VFS library. A queue holds its
messages by priority, oldest first, and FIFOs of the sends that wait for room and of the receives
that wait for a message. It persists until `mq_unlink()` removes its name and no open description
refers to it. Each `mq_open()` creates an open message queue description, which holds the access
mode and `O_NONBLOCK`, and gives the process the lowest free descriptor below `MQ_OPEN_MAX` for it.
The other requests name the queue by that descriptor, which `vfsd` resolves for the kernel-attested
caller PID, so the C library keeps no table of its own. A queue holds at most 256 messages of at
most 64 KiB. At most 256 queues exist, and each reserves room for its maximum number of messages of
the maximum size, within 1 MiB for all queues; beyond, creating one fails with `ENOSPC`. A full
queue keeps as many waiting sends as it holds messages, so that their messages, which `vfsd` holds,
take at most the room that it reserves; another send fails with `ENOMEM`.

`mq_open()` and `mq_unlink()` send the name, without its leading slashes, in multipart requests,
and `mq_open()` also sends its flags and the attributes of a queue that it creates. The other calls
send a single `MessageQueueRequest`. `mq_setattr()` sets only `O_NONBLOCK`. A send or a receive
follows the pipe-style parking:

1. The client blocks catchable signals and sends `MessageQueueSendRequest`, with the length and the
   priority of the message, or `MessageQueueReceiveRequest`, with the length of its buffer.
2. A send pushes its message, which `vfsd` pulls first, with the bounded wait of a pipe write: all
   of it if the queue can hold it, or a byte otherwise. `vfsd` drops a request whose message does
   not arrive in time, and the client submits it again.
3. `vfsd` queues the message, fails the send, or keeps it waiting for room, and it queues a receive
   until it gets a message. It answers a send with a deferred empty push and then
   `MessageQueueSendResponse`. It hands the next message to the first ready receive of those that
   a queued message is reserved for, with a zero-duration push, so that a receiver that has not
   registered its pull yet holds up no other; the message stays queued until a receive takes it,
   and `vfsd` retries through the event loop (`MessageQueueRetry`), as for pipe reads. Then it sends
   `MessageQueueReceiveResponse` with the length and the priority of the message. Each delivery
   makes room for the first waiting send. A waiter whose thread is gone is skipped.
4. The client waits for the transfer in a tagged pull that restores its signal mask, bounded by the
   deadline of `mq_timedsend()` or `mq_timedreceive()`, and receives the response.

If a signal or the deadline ends the pull, the client sends `MessageQueueCancelRequest`. If `vfsd`
still has the call waiting, it removes it, discarding the message of a send, and the call fails with
`EINTR` or `ETIMEDOUT`. Otherwise the call completes. A receive for which the queue holds a message,
as it comes before as many receives as the queue has messages, is not removed: it moves to the
front, so that it takes the next delivery once its thread pulls again. A receive thus never times
out while the queue has a message for it, even if its deadline passed before the call.

`fork()` gives the child the descriptors of its parent, which refer to the same descriptions.
`exec()` and process exit close the descriptors of the process and drop the waits of its threads,
and the termination of a thread drops its own waits and keeps the descriptors of its process open
(see [Thread Termination](#thread-termination)). A thread that still waits for a queue when it is
destroyed fails with `EBADF`. `mq_notify()` is not supported.

### File Lock Protocol

`vfsd` keeps the `flock()` locks in the `FileLockTable` of the VFS library. A lock belongs to an
open file description: the descriptors that `dup()` and `fork()` make share it, and it lasts until
the description gives it up or loses its last descriptor. Locks apply to files, which the VFS
library tells apart as follows. A pipe, socket, or device is known by the `(st_dev, st_ino)` that
`fstat()` reports. A file of a mount has no inode number to tell it by, so the VFS library gives
each named file that is open an identity, which the descriptions that open it by the same name share
until the last of them is dropped. Names are canonical: in upper case, as FAT names ignore case, and
with the long names of the entries that a path names by their short (8.3) names. `rename()` carries
the identity over to the new name, while `unlink()`, `rmdir()`, and a `rename()` that replaces its
destination detach it from the name. A file of the host mounts is known by the identifier that
`hostfsd` reports in its open response: the device and inode numbers of the file on a Linux host, or
its volume serial number and file identifier on a Windows host, which identify it whatever names
reach it, as it moves, for as long as it exists; a synthetic directory of the mount tree is known by
its node. A host file that the host cannot identify cannot be locked: `flock()` fails with
`EOPNOTSUPP`. Locks on `/mnt` files are taken in the guest only: other VMs and host processes do not
see them.

`flock()` sends a single `FileLockRequest` with the descriptor and the operation. A description
holds at most one lock, shared (`LOCK_SH`) or exclusive (`LOCK_EX`). `vfsd` grants a lock at once
unless it conflicts with the lock of another description, whatever requests wait, as Linux does. A
request for the other kind of lock than the one that its description holds gives that lock up
first, so a waiting request may get the file in between, and a request that fails leaves the
description without a lock. `LOCK_UN` gives the lock up. A request that conflicts fails with
`EWOULDBLOCK` if it has `LOCK_NB`, and otherwise follows the pipe-style parking:

1. The client blocks catchable signals, sends `FileLockRequest`, and calls a tagged pull that
   restores its signal mask.
2. `vfsd` grants the lock, fails the request, or queues the caller in the FIFO of the file.
3. Each time a lock is given up, by `LOCK_UN`, by a conversion, or by a description that loses its
   last descriptor to `close()`, `dup2()`, `exec()`, or exit, which the VFS library reports after
   the event that dropped it, `vfsd` grants the queued requests that no longer conflict, in arrival
   order: it registers a deferred empty push for the waiter, then sends `FileLockResponse`. A
   waiter whose thread is gone is skipped, and so is one whose thread terminates before the
   response reaches it: `vfsd` takes its lock back, as no thread would know of it.
4. The client completes its pull and receives the response.

`vfsd` also takes back a lock that it grants at once if the thread of the request terminates before
the response reaches it.

If a signal whose handler was installed without `SA_RESTART` ends the pull, the client sends
`FileLockCancelRequest`. If `vfsd` still has the request queued, it removes it and `flock()` fails
with `EINTR`. Otherwise the lock was granted first: the client completes its pull and takes the
response. A handler installed with `SA_RESTART` makes the kernel restart the pull. `exec()` and
process exit drop the queued requests of the process, and the termination of a thread drops its own
(see [Thread Termination](#thread-termination)). A request whose description loses its last
descriptor while it waits fails with `EBADF`, before `vfsd` grants any request a lock that the same
event gave up.

### Record Lock Protocol

`vfsd` keeps the record locks of `fcntl()` (`F_GETLK`, `F_SETLK`, and `F_SETLKW`) in the
`RecordLockTable` of the VFS library, by the same files as the `flock()` locks, of which they are
independent, as on Linux. A record lock locks a range of bytes of a file for a process. Read locks
(`F_RDLCK`) of different processes coexist, while a write lock (`F_WRLCK`) conflicts with every lock
of another process on its bytes. A lock replaces the locks of its process on its range, which it
splits at its ends, and merges with the locks of the same kind that it touches. A process gives its
locks on a file up once it closes any of its descriptors of the file, by `close()`, `dup2()`, or
`exec()`, and all of them once it exits; `exec()` keeps its other locks, and the child of `fork()`
gets none. `vfsd` holds at most 1024 record locks over every file: a request that would need more,
even to split a lock in two, fails with `ENOLCK`.

The C library sends a single `RecordLockRequest` with the descriptor, the command, and the
`struct flock`. Its range starts from the start of the file or from the offset of the descriptor:
the C library turns a range from the end of the file into one from its start, with the size that
`fstat()` reports. A read lock needs a descriptor open for reading, and a write lock one open for
writing (`EBADF`). `F_GETLK` reports the lock of another process that conflicts with the request and
starts first, with that process, or `F_UNLCK`. `F_SETLK` sets or removes a lock at once, and fails
with `EAGAIN` if the lock conflicts with the lock of another process. A request of `F_SETLKW` that
conflicts fails with `EDEADLK` if the process of a lock that it conflicts with waits, directly or
through other processes, for a lock of its own process, the threads of a process counting as one, as
on Linux. Otherwise it waits as a blocking `flock()` does (see
[File Lock Protocol](#file-lock-protocol)), with `RecordLockResponse` and
`RecordLockCancelRequest`, in a wait table bounded as the others are. Each time locks are given up,
by `F_UNLCK`, by a lock that replaces locks of its process, by a process that exits, or by a process
that closes a descriptor, which the VFS library reports after the event that closed it, `vfsd`
grants the queued requests that no longer conflict, in arrival order. A request that waits through
a descriptor that its process closes fails with `EBADF`, before `vfsd` grants any request a lock
that the close gave up. Whether a request waited or not, `vfsd` changes its locks only once the
response reaches its thread, as no thread would know of the change otherwise.

### Shared Memory Protocol

`vfsd` keeps POSIX shared-memory objects in the namespace of the VFS library (`vfs::shm`), which
holds the name, permission bits, size, and open descriptions of each object. The permission bits,
which the file mode creation mask of the creator restricts, are only reported by `fstat()`: Nanvix
has a single user, so they deny no process an object. The memory of an object lives in a kernel
memory object, which `vfsd` creates, owns, resizes, and destroys with kernel calls, and which other
processes map only with a grant from `vfsd`. `vfsd` needs no capability for this.

`shm_open()` and `shm_unlink()` send the name, without its leading slashes, in multipart requests,
and `shm_open()` also sends its flags and mode. `shm_open()` creates the object and its memory
object with `O_CREAT`, empties both with `O_TRUNC` on an object opened for reading and writing, and
answers with the lowest free descriptor of the caller, with `FD_CLOEXEC` set, for a new open file
description of the object, and with the generation of the descriptor table, which the client records
with the descriptor in its resolution cache, as for `open()`. It changes nothing if the caller has
no free descriptor (`EMFILE`). If the kernel rejects the answer, as when the thread of the caller
terminated, `vfsd` withdraws the descriptor, as no thread would know of it, and leaves the record
locks of the process in place, as no thread closed it. An answer that the kernel delivers but that
the thread terminates without reading leaves the descriptor open, as an answer of `open()` does,
until `exec()` or process exit closes it. The descriptor is an ordinary one: `dup()`, `fork()`,
`close()`, `dup2()`, `exec()`, and process exit share and drop it as they do the others, `fstat()`
reports `S_IFSHM` with the permission bits and the size, and `ftruncate()` resizes the memory
object, if the descriptor is open for writing. Shrinking an object does not unmap the pages wholly
past its new end from the mappings that hold them: they keep their frames, which the object
releases, so they raise no `SIGBUS` when touched, and once the object grows again, they no longer
share those pages with its new mappings. Seeks, and reads and writes of at least a byte, fail with
`ENOTSUP`, but such a write through a descriptor open for reading only fails with `EBADF`.

`mmap()` of a shared-memory descriptor sends a `SharedMemoryMapRequest`. `vfsd` grants the caller
the right to map the memory object, writable if the descriptor is open for writing, and answers with
the identifier of the memory object and whether the descriptor is open for writing; the client then
maps the memory object with a kernel call. The client enforces the access of the descriptor, as the
kernel enforces only that of the grant, which never narrows: a grant lasts, writable if any grant to
the process was, until the memory object is destroyed or the process exits. An object lives until
its name is unlinked and its last open description is dropped: the namespace then releases its
memory object, which `vfsd` destroys before it receives the next message. A grant does not keep the
memory object alive: if `vfsd` destroys it before the client maps it, as it does once another
thread closed the last descriptor of an unlinked object, the mapping fails, as it would have if
that `close()` had come first. The pages that map the memory object keep their frames, so mappings
outlive the object.

### Process-Management Protocol
Process-management messages are nested under `SystemMessageHeader::ProcessManagement`. Only IPC
whose kernel-stamped source PID is `PROCD` can enter the state-mutating handler.

| Message          | Effect in `vfsd`                                                                 |
| :--------------- | :------------------------------------------------------------------------------- |
| `SignupResponse` | Completes daemon registration during startup.                                    |
| `ForkClone`      | Clones cwd, umask, limits, and descriptors except `FD_CLOFORK`, then replies.    |
| `Exec`           | Purges old-image waits and closes `FD_CLOEXEC` descriptors, then acknowledges.   |
| `ProcessExit`    | Reclaims process state and backends, purges waits, then wakes peers.             |
| `Shutdown`       | Leaves the receive loop and exits the daemon.                                    |

Fork and exec acknowledgements are synchronization barriers. `procd` does not release the affected
processes until `vfsd` reports the outcome. A failed fork clone aborts the fork; an exec barrier
failure lets the already-replaced image continue on a best-effort basis. Last-reference HostFS and
socket descriptors found during exec or exit are closed with fire-and-forget messages. Pipe
endpoint closures trigger the same EOF and broken-pipe wakeups as an explicit close. The relay
request ID is echoed in each acknowledgement, so a stale acknowledgement cannot complete a newer
barrier for the same process.

Exec and process exit purge incomplete request assemblers, pending HostFS operations, and parked
console and pipe operations for the affected process. They also close its named semaphores and its
message queue descriptors and drop its queued file lock requests, exit gives up its record locks,
and a successful fork clone gives the child the semaphores and descriptors of its parent.

`vfsd` also sends fire-and-forget terminal-access and terminal-signal notifications to `procd` for
job-control policy and delivery.

### Thread Termination

A thread may terminate while a request that it sent is still retained by `vfsd`, for example when a
signal handler calls `pthread_exit()` before the C library cancels an interrupted read, or when
the kernel terminates the thread. Its siblings keep running, so no process-exit message follows.
Instead, the kernel binds `vfsd`, which it recognizes by name when it spawns it, as the thread-exit
observer: it delivers to `vfsd` a `ThreadTerminationEvent` for every thread that terminates, with
the same `ThreadTerminationInfo` payload and ordering guarantees that `procd` gets. The event follows
every message that the thread sent before it terminated, so `vfsd` has handled them all. Events are
accepted only from the kernel sender.

On such an event, `vfsd` drops what the terminated thread left behind: its incomplete multipart
requests, its parked console reads, its queued semaphore and file lock waits, its waiting message
queue sends and receives, its parked pipe reads, and its parked pipe writes, whose bytes that the
pipe did not accept yet are discarded as on cancellation, as is the message of a dropped send. Its
pending HostFS operations become tombstones, so a late reply completes no operation of another
thread, and a successful late open is closed remotely. The requests of sibling threads are kept, and
the pipes and the console queue that lost a request are serviced again, so that a request that
waited behind a dropped one proceeds as soon as it can. A dropped semaphore wait holds up no other
request: a semaphore that has waiters has the value zero. Neither does a dropped file lock wait, as
every waiting request conflicts with a lock, nor a dropped message queue send, which made no room,
and a message that was reserved for a dropped receive is already being retried, so that it goes to
the next receive.

### Network Descriptor Protocol

Socket creation and data I/O remain `networkd` operations. Once a socket endpoint exists, a
`RegisterSocketRequest` adds its backend descriptor to `vfsd`'s flat descriptor table so generic
operations such as `dup2`, fork, exec, and close have consistent lifetime semantics.

The request also carries the per-descriptor flags (`FD_CLOEXEC` and `FD_CLOFORK`) and the open file
status flags (`O_NONBLOCK`) of the new descriptor, which libposix derives from the `SOCK_CLOEXEC`,
`SOCK_CLOFORK`, and `SOCK_NONBLOCK` flags of `socket()`, `socketpair()`, and `accept4()`. `vfsd`
creates the slot with these flags in place, so no fork or exec can observe the descriptor without
them. It rejects unknown flags with `EINVAL`.

`vfsd` also answers `fstat` for a socket descriptor from its slot. It reports `S_IFSOCK` with no
size or blocks on a synthetic socket device, and the registration time for all three timestamps.
The inode number is allocated at registration and never recycled, rather than taken from the
`networkd` descriptor, which `networkd` reuses after a close. Descriptors duplicated from a socket
or inherited across fork share its open description, and therefore its identity and timestamps.

When the final reference disappears, `vfsd` sends an IKC `CloseRequest` to `networkd`. This close
is best effort and fire-and-forget; the event loop recognizes and discards the later
`CloseResponse`. It still takes effect before the calls that follow it: `vfsd` sends it before it
answers the `close()`, the `dup2()`, or the exec barrier that dropped the reference, and UserVM
handles a close, which never blocks, in the order in which the guest sent its messages, before the
next one. So once `close()` returns, a `bind()` to the address of the socket finds it free, unless
a request in flight still holds the endpoint (see below). The close of the sockets of an exited
process has no such order with the `waitpid()` of its parent.

`networkd` serves only the descriptors of the endpoints that it created, and a request on any other
descriptor fails with `EBADF`. Every request holds its endpoint until its host call returns. The
host sockets are non-blocking, and a request that cannot complete at once waits for its socket with
`poll()`, along with a cancellation that the final close of the endpoint triggers. So the final
close ends the requests in flight on the endpoint, such as a blocked `recv()` or `accept()` of
another thread, a `connect()` to a peer that does not answer, or a send to an `AF_UNIX` peer whose
queue is full, which then fail with `EBADF` on Linux and Windows hosts alike. `networkd` closes the
host socket, and frees its port, when the last of these requests returns, so that the host cannot
hand the descriptor out again while a request may still reach it.

A caught signal that interrupts an `accept()`, a `connect()`, or a `send()`, `sendto()`, or
`sendmsg()` while it waits for its response, without `SA_RESTART`, makes the client send
`SocketCancelRequest`, which names the call by its request ID. Each such call waits with a
cancellation of its own, so that `networkd` ends that call alone, and answers with
`SocketCancelResponse`, which tells whether the cancellation came before the call committed to its
result: an accepted connection, the outcome of the connection, or the first bytes that a send sent.
If it did, the call consumed nothing and is not answered, and the client fails with `EINTR`; an
interrupted connection goes on in the background, so a later `connect()` reports `EALREADY` or
`EISCONN`. Otherwise, the client drains the response of the call and returns its result: a send
that the cancellation stopped after its first bytes returns how many it sent, and a datagram is
sent whole or not at all. A send pushes its payload before it waits, with signals still blocked, so
that the payload precedes the cancellation. UserVM records these calls, a send once its payload
arrived, and handles cancellation requests, in the order in which the guest sent them, so that a
cancellation finds the call that it targets even before the call starts.

## Client State Machines

### Framed RPC Client

This state machine models ordinary, multipart, and bulk-transfer calls from the client thread's
point of view.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> SendingRequest: syscall starts
    SendingRequest --> SendingRequest: send another request part
    SendingRequest --> BulkTransfer: read, write, or tty data
    SendingRequest --> WaitingReply: request is complete
    BulkTransfer --> WaitingReply: bulk handshake completes
    BulkTransfer --> SendingRequest: vfsd dropped the write; bounded resubmission
    WaitingReply --> ReceivingParts: first response part
    ReceivingParts --> ReceivingParts: receive another part
    ReceivingParts --> Complete: final part
    WaitingReply --> Complete: single response
    WaitingReply --> SendingRequest: successful chunk; more buffer remains
    Complete --> [*]
```

An ordinary client thread has one synchronous operation, but a signal handler may nest another
operation on the same thread. Request IDs distinguish their responses, and the per-thread matcher
stashes an outer response while the nested operation waits. Whether `vfsd` completes locally,
waits for HostFS, or parks on a device is hidden behind `WaitingReply`.

### Service State for One Client Operation

This state machine expands the daemon states hidden by the client's wait.

```mermaid
stateDiagram-v2
    [*] --> Accepted
    Accepted --> Assembling: multipart request
    Assembling --> Assembling: more parts
    Assembling --> Dispatch: final part
    Accepted --> Dispatch: complete request
    Dispatch --> ReplyReady: local completion
    Dispatch --> HostPending: forwarded to hostfsd
    HostPending --> HostPending: next getdents round trip
    HostPending --> ReplyReady: matching response
    HostPending --> HostResponseAssembly: first long response part
    HostResponseAssembly --> HostResponseAssembly: more response parts
    HostResponseAssembly --> HostPending: readdir part complete and sweep continues
    HostResponseAssembly --> ReplyReady: long response complete
    Dispatch --> ConsoleParked: no cooked input
    ConsoleParked --> ReplyReady: input, EOF, or error
    Dispatch --> PipeParked: empty read or full write
    PipeParked --> ReplyReady: peer progress, EOF, broken pipe, or displaced descriptor
    ConsoleParked --> Cancelled: cancel request
    PipeParked --> Cancelled: cancel request
    Assembling --> Dropped: exec, process exit, or thread exit
    HostPending --> AbandonedHostPending: exec, exit, thread exit, or read cancellation
    HostPending --> ReplyReady: backend lost, IoErr
    ConsoleParked --> Dropped: process or thread exits
    PipeParked --> Dropped: exec, process exit, or thread exit
    AbandonedHostPending --> LateCompletion: matching response
    AbandonedHostPending --> Dropped: tombstone expires
    LateCompletion --> Dropped: discard or remote-close open
    ReplyReady --> Replied: response sent to caller TID
    Cancelled --> Replied: cancellation acknowledged
    Replied --> [*]
```

Only the assembler, HostFS pending queue, and wait tables retain client operations between
event-loop iterations. A local handler must either produce a response or deliberately transfer
ownership to one of those stores.

### Interruptible Console and Pipe I/O

```mermaid
stateDiagram-v2
    [*] --> RequestSent
    RequestSent --> BulkWait: read pull or write push
    BulkWait --> ResponseWait: bulk transfer completed
    ResponseWait --> Complete: operation response
    BulkWait --> ConsoleCancelling: signal interrupts console read
    BulkWait --> PipeCancelling: signal interrupts pipe read
    ResponseWait --> PipeCancelling: signal interrupts pipe write wait
    PipeCancelling --> PipeCancelling: drain racing operation response
    PipeCancelling --> Interrupted: PipeOpCancelResponse
    ConsoleCancelling --> Interrupted: ConsoleReadCancelResponse
    Complete --> [*]
    Interrupted --> [*]
```

The cancellation request is a second RPC on the same TID with its own request ID. Its receive loop
matches only the cancellation ID; a racing response for the original operation is stashed for the
outer token. Once cancellation resolves, the caller either returns interruption or drains the
original response. HostFS reads can also be marked abandoned by cancellation, while other deferred
HostFS operations currently have no cancellation protocol.

### Process Filesystem State

```mermaid
stateDiagram-v2
    [*] --> Running: first VFS use or fork child
    Running --> ForkBarrier: process calls fork
    ForkBarrier --> Running: parent state cloned and acknowledged
    ForkBarrier --> ChildRunning: inherited child state released
    ForkBarrier --> Running: clone fails and parent returns error
    ForkBarrier --> Exited: clone fails and child terminates
    ChildRunning --> Running
    Running --> ExecBarrier: process calls exec
    ExecBarrier --> Running: close-on-exec applied and acknowledged
    ExecBarrier --> Running: barrier fails and new image continues
    Running --> Exited: ProcessExit
    Exited --> [*]
```

Fork copies cwd, umask, limits, and descriptor slots except `FD_CLOFORK` ones, while sharing open
file descriptions. Exec preserves the process table but removes close-on-exec slots. Both exec and
exit drop parked console and pipe requests from threads that no longer exist; exit also removes the
process table and performs last-reference backend cleanup. Both paths purge multipart assemblers
and turn pending HostFS operations into tombstones until any late responses drain or the tombstones
expire.

## Error Handling and Invariants

The common protocol paths rely on the following invariants:

- IPC source PID and TID are kernel-attested; `ResolveFdRequest` is the payload-PID exception.
- Every guest request and response part carries the same request ID.
- Every guest-vfsd bulk transfer uses that request ID as its rendezvous tag.
- Multipart assembler identity includes PID, TID, header, and request ID.
- The event loop remains single-threaded; current-process selection and static buffers depend on it.
- Read data or an empty read transfer is delivered before its response metadata.
- Single-shot HostFS and parked-I/O completions restore the saved caller PID.
- HostFS responses carry an operation ID; single-message responses validate the recorded kind.
- A caller waits on `hostfsd` only while a watchdog period is scheduled. If `vfsd` cannot schedule
  one, it refuses a new HostFS wait with `ResourceBusy` and fails the unguarded waits with `IoErr`.
- Only `procd` may mutate process lifecycle state.
- Only the kernel may report the termination of a thread.
- Only `vfsd` may submit internal console, pipe, and HostFS read-retry and watchdog messages.

Malformed guest messages return `InvalidMessage`. Local VFS errors are translated to the nearest
`ErrorCode`. A mismatched single-message HostFS response fails that operation with `IoErr`; a
failed HostFS read also sends an empty bulk transfer to release the client. A full HostFS pending
queue rejects new work with `ResourceBusy`, and a lost HostFS backend fails it with `IoErr`. A wait
table refuses a request beyond its per-thread bound, or with the identity of a parked one, with
`ResourceBusy` too (see [State Ownership](#state-ownership)).

Most runtime failures are logged and isolated to one request so the daemon can continue. Startup
failures in essential identity, signup, or sending the console subscription and poll are fatal.

## Current Limits

- Incomplete guest multipart requests have no timeout, although they are bounded and purged on
  exec, process exit, and thread exit.
- A pending HostFS operation waits as long as `hostfsd` keeps answering other requests; only 30
  seconds without any HostFS response fail it. Operations other than `read()` have no signal
  cancellation. Abandoned operations retain queue capacity until their late responses drain or
  their tombstones expire. While a live or abandoned read, write, or seek is outstanding, later
  ones on the same open-file description fail with `OperationTimedOut` after five seconds.
- A HostFS mount can be enabled without proving that the host-side worker exists.
- IKC sends can block if the kernel queue is full, even though response waiting is asynchronous.
- UserVM bounds unmatched bulk metadata and rejects excess requests rather than buffering
  indefinitely.
- Parallelizing `vfsd` requires replacing the global VFS process selector and static bulk buffers.
- `/dev/stdin`, `/dev/stdout`, and `/dev/stderr` are not symbolic links, and `/proc/self/fd` does
  not exist.
- Pseudo-terminals carry data only: a slave never becomes a controlling terminal, so `forkpty()`,
  `login_tty()`, and job control on a pseudo-terminal are not available.

## Source Guide

- [Daemon startup and event loop](../../src/daemons/vfsd/src/main.rs)
- [IPC dispatch and process events](../../src/daemons/vfsd/src/ipc.rs)
- [Multipart request assembly](../../src/daemons/vfsd/src/assembler.rs)
- [HostFS request encoding](../../src/daemons/vfsd/src/hostfs.rs)
- [HostFS pending operations](../../src/daemons/vfsd/src/pending.rs)
- [HostFS operation table](../../src/libs/hostfs-api/src/table.rs)
- [Console wait state](../../src/daemons/vfsd/src/console_wait.rs)
- [Pipe wait state](../../src/daemons/vfsd/src/pipe_wait.rs)
- [Pseudo-terminal pairs](../../src/libs/vfs/src/pty.rs)
- [Bound on parked requests](../../src/libs/vfs/src/parking.rs)
- [Thread termination](../../src/daemons/vfsd/src/thread_exit.rs)
- [Read and write handlers](../../src/daemons/vfsd/src/handler/readwrite.rs)
- [Pipe handlers](../../src/daemons/vfsd/src/handler/pipe.rs)
- [Guest read client](../../src/libs/syscall/src/unistd/syscall/read.rs)
- [Guest write client](../../src/libs/syscall/src/unistd/syscall/write.rs)
- [HostFS wire types](../../src/libs/hostfs-api/src/lib.rs)
- [VFS implementation](../../src/libs/vfs/src/lib.rs)
