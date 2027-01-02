# Design Document: Host Directory Mounting on the Nanvix Guest

This document describes the design of the host directory mounting feature that allows users to mount
a host directory into a Nanvix guest VM.

## 1. Problem Statement

Users need the ability to mount a host directory into a Nanvix guest VM so that guest applications
can read and write files from the host filesystem. Today, the only way to provide files to a guest
is via a pre-built RAMFS image passed with the `-ramfs` CLI flag. There is no mechanism to:

- Dynamically make a host directory available to the guest at launch time.
- Support multiple filesystem images simultaneously (e.g., a root RAMFS and a host-mounted
  directory).
- Synchronize guest-side modifications back to the host.

### User Interface

The feature is exposed through three CLI options of `nanvixd`, which combine:

- `-mount <host-dir>` makes the contents of a host directory appear under `/mnt` inside the guest,
  read-write.
- `-host-mount <rw|ro> <host-dir> <guest-dir>`, which may be repeated, makes the contents of a host
  directory appear under `<guest-dir>`, which is `/mnt` or a directory beneath it, read-only (`ro`)
  or read-write (`rw`). `-mount <host-dir>` is a shorthand for `-host-mount rw <host-dir> /mnt`.
- `-host-deny <guest-path>`, which may be repeated, denies the guest a path in or above a host
  mount (see [Denied Paths](#denied-paths)).

```shell
nanvixd -kernel K -initrd I -mount /path/to/host/dir -- guest.elf
nanvixd -host-mount ro /path/to/datasets /mnt/datasets -host-mount rw /path/to/out /mnt/out -- guest.elf
```

The `host_mounts` key of a configuration file sets host mounts as well (see
[run-linux.md](run-linux.md#configuration-file)).

Guest applications access host files through the standard VFS path (`/mnt/...`) using ordinary file
operations.

---

## 2. Requirements

### Goals

- Provide transparent access to a host directory from inside the Nanvix guest.
- Integrate with the existing VFS mount infrastructure inside the guest.
- Maintain backward compatibility: when `-mount` is absent, behavior is unchanged.

### Non-Goals

- General host integration. The mount feature covers only filesystem access to specific host directories,
  not the full POSIX syscall surface.
- Supporting network-remote filesystems (NFS, SMB). The host directory is always local to the
  `nanvixd` host.
- POSIX permission or ownership fidelity. The guest operates under a single effective user;
  host-side permissions are those of the `nanvixd` process.

---

## 3. Design — Live Host Filesystem Forwarding (hostfsd)

The host directory is accessed live through the `hostfsd` daemon using IKC (Inter-Kernel
Communication). Guest file operations on `/mnt` are forwarded in real-time to the host process,
which performs the actual I/O on the host filesystem. There is no boot-time image packaging or
shutdown-time extraction step.

### 3.1 High-Level Design

```text
┌─ Launch ─────────────────────────────────────────────────────────┐
│                                                                  │
│  nanvixd -mount <host-dir> -- <guest.initrd>                     │
│       │                                                          │
│       ├─► UserVM spawns with hostfsd worker thread               │
│       │     (worker holds a reference to <host-dir>)             │
│       │                                                          │
│       └─► Guest boots, vfsd waits for explicit mount() syscall   │
│                                                                  │
├─ Runtime ────────────────────────────────────────────────────────┤
│                                                                  │
│  Guest app calls: mount("", "/mnt", "hostfs", 0)                 │
│       │                                                          │
│       ▼                                                          │
│  vfsd enables hostfs path routing for /mnt                       │
│       │                                                          │
│       ▼                                                          │
│  Guest file ops on /mnt ──► vfsd ──► IKC ──► hostfsd worker      │
│                                                ──► host std::fs  │
│                                                                  │
├─ Shutdown ───────────────────────────────────────────────────────┤
│                                                                  │
│  Guest calls: umount("/mnt")                                     │
│  (or VM exits — no extraction needed, host dir already updated)  │
│                                                                  │
└──────────────────────────────────────────────────────────────────┘
```

### 3.2 Components

| Component                       | Location                                          | Role                                                                                  |
| ------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------- |
| `mount()` / `umount()` syscalls | `src/libs/syscall/src/sys/mount/`                 | User-space API for mounting/unmounting hostfs                                         |
| vfsd mount handler              | `src/daemons/vfsd/src/handler/mount_handler.rs`   | Validates mount requests and enables/disables hostfs routing                          |
| vfsd hostfs module              | `src/daemons/vfsd/src/hostfs.rs`                  | Routes `/mnt` paths to IKC messages for hostfsd                                       |
| vfsd hostfs handlers            | `src/daemons/vfsd/src/handler/hostfs_handlers.rs` | Intercepts FD-based operations on hostfs-backed descriptors and forwards them via IKC |
| hostfs-api wire format          | `src/libs/hostfs-api/`                            | Defines the binary protocol between vfsd and hostfsd (request/response encoding)      |
| hostfsd daemon                  | `src/daemons/hostfsd/`                            | Host-side daemon that processes IKC requests using the host filesystem                |
| hostfsd worker                  | `src/uservm/src/standalone.rs`                    | Host-side thread that runs the hostfsd event loop                                     |

### 3.3 Architecture

#### Wire Protocol (`hostfs-api`)

All communication between vfsd (guest) and hostfsd (host) uses the `hostfs-api` wire format
encoded into the fixed-size IPC message payload. Each message carries:

- A 2-byte `SystemCallMessageKind` discriminant identifying the operation (request or response).
- A 4-byte operation identifier (`op_id`) assigned by vfsd and echoed by hostfsd to correlate
  asynchronous responses with pending operations.
- 42 bytes of operation-specific data.

Each path of a multi-part request follows its base: the remote descriptor of the directory that the
path is relative to, as for the directory descriptor of an `*at()` call, or `HOSTFS_NO_BASE` for a
path relative to the hostfs mount point, as the paths of single-message requests are. hostfsd looks
a path with a base up from the hostfs mount point, below the current path of the directory, which
follows the directory wherever a rename takes it, so that the rules of the mounts and of the denied
paths still apply, `..` included. The lookup walks the path of the directory, checks that it reached
the directory itself, and that each directory that it holds on the way is still the entry that its
name names, and goes on from there, so that no directory that takes that path meanwhile serves it,
nor one that a host process moves or renames meanwhile, out of the root or to a denied name. Such a
path fails with `ENOENT` once its directory no longer lies in the root of its mount, or once its
path leads elsewhere, for example because a mount point hides it, or because a host process put a
file in place of the directory. vfsd sends the relative path of an `*at()` call on a hostfs
directory descriptor with the remote descriptor of the directory as its base, so the call follows
the directory; an absolute path, or one relative to the working directory, has no base. For
`fchdir()` on such a descriptor, vfsd asks hostfsd for the current path of the directory
(`HostFsDirectoryPathRequest`, answered as a `readlink()` request), which fails as such paths do,
and with `EACCES` for a directory that a denied path now holds, and makes it the working directory.
As hostfsd checks these paths by walking the path of the directory from the root of its mount, they
need search permission on the ancestors of the directory, unlike native `*at()` calls and
`fchdir()`: they fail with `EACCES` once that permission is revoked while the descriptor is open.

#### Asynchronous Request/Response Model

vfsd uses a non-blocking send model:

1. vfsd encodes the request, assigns an `op_id`, and sends an IKC message to hostfsd.
2. A `PendingOp` record is pushed onto a pending queue keyed by `op_id`.
3. vfsd continues processing other events.
4. When the IKC response arrives in the main event loop, vfsd matches it to the pending operation
   via `op_id` and completes the original guest syscall.

#### Path Routing

vfsd routes file operations to hostfsd based on path prefix:

- Paths matching `/mnt` or `/mnt/...` are forwarded to hostfsd when hostfs is enabled.
- FD-based operations (read, write, close, seek, stat, truncate, flush) check whether the FD
  is hostfs-backed and forward accordingly; non-hostfs FDs delegate to the standard FAT32 handlers.

#### Security — Path Sandbox

hostfsd constrains all guest-requested paths to configured root directories (the host directories of
its mounts, see [Host Mounts](#host-mounts)). It treats both the guest, which controls every path,
and other host processes with write access below a root, which may replace any entry at any time
(for example with a link), as untrusted. The sandbox of each root:

- Opens the root once, when hostfsd starts, and keeps the handle: every lookup starts from that
  directory, even if the root is moved or replaced afterwards.
- Opens each path component relative to the handle of its directory, by a single name, without the
  host following it (`openat()` with `O_NOFOLLOW` on Linux, `NtCreateFile()` with
  `FILE_OPEN_REPARSE_POINT` on Windows). Windows junctions and other name-surrogate reparse points
  are links, as Unix symbolic links are.
- Expands links itself. A relative target continues from the link's directory; an absolute target
  must spell the canonical or the configured root path, and restarts from the pinned root. Any other
  target, such as another alias of the root or another root, is rejected.
- Resolves `..` by returning to a directory handle that the lookup already holds, and rejects it at
  the root.
- Never inspects anything outside the root, so an escaping path fails with a permission error
  whether or not its target exists.
- Performs each operation (`open`, creation, `stat`, `statvfs`, `readlink`, `readdir`, `mkdir`,
  `rmdir`, `unlink`, `rename`, `link`, `symlink`, `chmod`, `chown`, `utimes`) relative to the
  handles that its lookup holds, so a component replaced after the lookup cannot redirect it outside
  the root. On Windows, a reparse point that is not a link, such as a cloud file placeholder, is
  opened through its file system filter by reopening the object that the lookup found, not its name.
  That reopen follows no link or junction that a host process makes of the object in place.

Hard links below the root are the files that they link to, and the sandbox cannot tell them apart.
On Linux, hostfsd needs `/proc` (`/proc/self/fd`) to list directories and to change metadata
through descriptors.

#### Host Mounts

hostfsd serves all the host mounts of a VM through one namespace that mirrors their guest
directories below `/mnt`, so vfsd still routes `/mnt` and the paths below it to a single hostfs, and
the wire protocol carries no mount identifier:

- Each mount has the pinned root of its host directory, its access, and its normalized guest
  directory. Two mounts cannot share a guest directory.
- A path belongs to the mount with the longest guest directory that holds it, compared component by
  component: `/mnt/data/x` belongs to a mount at `/mnt/data`, not to one at `/mnt/dat`, and a mount
  at `/mnt/data/sub` hides the `sub` entry of a mount at `/mnt/data`. Names compare as the host
  compares them: on Windows, which ignores case, `/mnt/DATA/x` belongs to the mount at `/mnt/data`
  too, and so do the short name and the stream names of the `data` entry that it hides, and two
  guest directories that differ only in case are the same one. On Windows, hostfsd tells the other
  names of a mount point apart from the records of the host directory that holds it, so the host
  must let hostfsd list that directory: otherwise, a lookup there of a name that spells no mount
  point fails with `EACCES`. `..` at the root of a mount returns to the directory that holds its
  mount point, and so do the relative targets of links. An absolute
  link target must still spell the host directory of the link's own mount, and its `..` components
  never leave that directory, nor do those of the relative links within it.
- The directories between `/mnt` and the guest directory of a mount that no other mount provides
  are synthetic. They list only the mounts and the synthetic directories beneath them, and report
  mode `0700`, size zero, and the FAT epoch as their timestamps, as the guest's own `/dev` does.
  Creating an entry in one fails with `EROFS`, and `statvfs()` reports a read-only file system.
- Mount points and synthetic directories keep their names: removing or renaming one fails with
  `EBUSY` (`unlink()` with `EISDIR`), and creating one with `EEXIST`. In the listing of the
  directory that holds it, a mount point replaces any host entry of the same name, or, on Windows,
  of the same short name, which the records of the listing hold.
- A read-only mount may be read, listed, searched, and synced, but hostfsd rejects every change to
  it with `EROFS`, whatever the permissions of the host directory: an open for writing, truncation,
  or creation, `mkdir()`, `symlink()`, `link()`, `unlink()`, `rmdir()`, `rename()`, `chmod()`,
  `chown()`, and `utimensat()`, and `access()` with `W_OK`. As on Linux, an entry to create that
  exists fails with `EEXIST` and a missing entry to update with `ENOENT` first. `statvfs()` reports
  the mount as read-only.
- `rename()` and `link()` succeed only within one mount: between two mounts, or between a mount and
  a synthetic directory, they fail with `EXDEV`.
- A path that ends with a slash, `.`, or `..` must name a directory, whatever its base: `unlink()`
  of a file named so, and `rename()` of a file from or to such a path, fail with `ENOTDIR`, and
  `unlink()` of a directory named so, or `rename()` of a file onto one, with `EISDIR`. The sandbox
  drops a trailing slash when it looks a path up, so hostfsd checks it itself (on Windows hosts, a
  backslash also ends a name), and such a rename moves its source only if the host finds a
  directory there.
- Each remote descriptor records its mount and access when hostfsd opens it, and keeps them, so
  descriptors that the guest duplicates, inherits through `fork()`, uses as the directory of an
  `*at()` call, or reuses after a close keep them too. Truncation, `fchmod()`, `fchown()`, and
  `futimens()` through a descriptor of a read-only mount or of a synthetic directory fail with
  `EROFS`. Such a descriptor is only open for reading, so its writes fail with `EBADF`, which vfsd
  reports before they reach hostfsd, as for any descriptor that is not open for writing.
- Reads and writes go directly to the host directories, without staging copies: a change that a
  mount or a host process makes is visible at once through every mount of the same directory,
  subject only to the directory listing cache of each descriptor.

#### Denied Paths

hostfsd denies the guest the paths that `-host-deny` names, each of which must lie in or above a host
mount: nanvixd refuses to start otherwise, as no host entry would give the path a type.

- The listing of the directory that holds a denied path shows its name and type, as the host lists
  them, or as a directory above a mount, with a size of zero; hostfsd reads nothing else of it.
- Every operation on a denied path, or on a path beneath it, fails with `EACCES`, even one that would
  create it: `stat()`, `lstat()`, `open()`, `readlink()`, listing it, and every change. So does
  `rename()` of a directory from or to a path that a denied path extends.
- hostfsd checks each path that a walk reaches, after the `..` and the links met so far, so no link,
  junction, or other alias of a denied entry reaches it, nor, on Windows, its short name or the name
  of one of its streams. Names compare as for host mounts. As for mount points, hostfsd tells the
  other names of a denied path apart from the records of the directory that holds it, which it
  must therefore be able to list, unless a name spells all the denied paths and mount points there.
- A host mount beneath a denied path carves an allowed subtree out of it: the guest may pass through
  the denied directory to that mount, and to nothing else. A denied path at the guest directory of a
  mount denies the mount, whatever the order of the options. On Windows, hostfsd does not read a
  denied directory to tell the names of its entries apart, so each denied path through it applies
  through every mount point there, whichever name it spells there.

#### File Descriptor Management

hostfsd maintains a remote file descriptor table that maps guest-visible FDs to host-side file
handles. The table:

- Allocates integer FDs starting at 1 (0 is reserved).
- Enforces a maximum number of simultaneously open descriptors per guest.
- Tracks whether each FD refers to a file or directory.
- Caches directory listings for readdir operations (rebuilt whenever a listing starts at its first
  entry, so a rewound directory lists its current contents). A listing reads the open directory
  through its handle, and so does `fstat()`, so both follow the directory when the guest or a host
  process renames it, even if another directory then takes its old path. A listing that starts
  once the directory no longer lies in the root of its mount, because it was removed or a host
  process moved it out of the root, fails with `ENOENT`, so that no listing shows entries outside
  the root; hostfsd checks the current path of the directory once it has listed it. A listing that
  started before goes on from its cache, which holds only entries that it read in the root.
  `fstat()` still reports such a directory, as reads and writes still reach an open file that a
  host process moves out of the root: a descriptor exposes the object that the guest opened, while
  a listing would show names that the guest never opened. `*at()` calls and `fchdir()` on a hostfs
  directory descriptor follow the directory too (see [Wire Protocol](#wire-protocol-hostfs-api)).
- Invalidates directory caches when mutating operations (mkdir, rmdir, unlink, rename) occur.

### 3.4 Mount Lifecycle

1. **Guest boot:** vfsd initializes but does NOT enable hostfs forwarding.
2. **Explicit mount:** Guest application calls `mount("", "/mnt", "hostfs", 0)` which sends an
   IPC message to vfsd. The mount handler validates the request (only "hostfs" type at "/mnt" is
   accepted) and enables the hostfs path routing.
3. **File operations:** Any VFS operation on paths under `/mnt` is intercepted by vfsd and
   forwarded via IKC to the hostfsd worker on the host, which performs the operation on the actual
   host directory.
4. **Unmount:** Guest calls `umount("/mnt")` to disable hostfs forwarding. All changes are
   already persisted on the host filesystem (no extraction needed).

### 3.5 Advantages Over Snapshot-Based Approach

| Property           | hostfsd (current)                  | Snapshot-based (removed)         |
| ------------------ | ---------------------------------- | -------------------------------- |
| Boot latency       | Constant (no image packing)        | O(n) proportional to dir size    |
| Size limit         | Unbounded (host filesystem)        | Limited by guest memory (16 MiB) |
| Host→guest sync    | Live (reads see latest host state) | Stale after boot                 |
| Guest→host sync    | Immediate (writes go to host)      | Only on shutdown                 |
| Guest memory usage | Zero (no in-memory copy)           | Full directory size              |

### 3.6 Supported Operations

The following file operations are supported on hostfs-mounted paths (`/mnt/...`):

| Operation      | Syscall                  | Notes                                                                                      |
| -------------- | ------------------------ | ------------------------------------------------------------------------------------------ |
| Open/Create    | `openat()`               | Supports read/write, execute/search, creation, directory, append, and no-follow flags (see below) |
| Close          | `close()`                | Releases local and remote FD                                                               |
| Read           | `read()` / `pread()`     | Positional reads supported; data clamped per IKC round-trip; `read()` fills up to EOF      |
| Write          | `write()` / `pwrite()`   | Positional writes supported; data clamped per IKC round-trip; caller handles short writes  |
| Seek           | `lseek()`                | `SEEK_SET`, `SEEK_CUR`, `SEEK_END`; vfsd serves directory seeks, and `SEEK_SET` 0 rewinds  |
| Stat           | `fstat()`                | Returns size, mode (POSIX permissions on Unix, synthetic on Windows), and type             |
| Statistics     | `statvfs()`/`fstatvfs()` | Block counts of the host volume; file-node counts on Unix hosts, zero on Windows hosts     |
| Truncate       | `ftruncate()`            | Truncates to specified length; rejected on directories                                     |
| Sync           | `fsync()`                | Flushes host-side file buffers                                                             |
| Memory Map     | `mmap()`                 | `mmap()` copies the file with `pread()`; shared mappings write their changes back with `pwrite()` |
| Read Directory | `getdents()`             | Offset-based iteration via cached directory listing                                        |
| Mkdir          | `mkdirat()`              | Creates directory on host                                                                  |
| Rmdir          | `unlinkat(AT_REMOVEDIR)` | Removes empty directory on host                                                            |
| Unlink         | `unlinkat()`             | Removes file on host                                                                       |
| Rename         | `renameat()`             | Both paths must resolve within one host mount (`EXDEV` otherwise)                          |

A write through a descriptor with `O_APPEND`, which `open()` or `fcntl(F_SETFL)` set, appends at
the end of the file, wherever the file offset is, and leaves the offset past the bytes that it
wrote, while `pwrite()` writes at its offset and leaves the file offset unchanged, as POSIX
requires: `vfsd` sends such a write without an offset, and `hostfsd`, which opens host files
without append mode, appends each write without an offset itself, atomically (with `pwritev2()` and
`RWF_APPEND` on Linux, or, before Linux 4.16, with `O_APPEND` set on the host descriptor for the
write only, and at the end-of-file offset of `WriteFile()` on Windows). `O_APPEND` may come with
`O_TRUNC`.

`statvfs()` and `fstatvfs()` report the statistics of the host volume that holds a file: on Unix
hosts, those of the host's `statvfs()`; on Windows hosts, the cluster size as the block size, the
clusters that `GetDiskSpaceInformationW()` reports (the total and free clusters of the volume,
whatever the quota of the daemon, and the clusters that it may still use as the available ones), the
maximum name length of the volume, and zero file-node counts, as Windows does not count file nodes.
They set `ST_NOSUID`, and `ST_RDONLY` for a read-only host volume or host mount, and `f_fsid` is the
`st_dev` of hostfs files. A synthetic directory reports no blocks or file nodes. A missing path
fails with `ENOENT`.

`O_NOFOLLOW` rejects a final symbolic link with `ELOOP`, including dangling links.
Intermediate links are still followed, and a trailing slash requires directory traversal.
`O_CREAT | O_EXCL` takes precedence and reports `EEXIST` for an existing final link.
These checks apply to both inline and multipart requests. The guest VFS forwards these flags
unchanged to hostfsd; local FAT filesystems have no symbolic links.
The sandbox expands intermediate links itself, and every open acts relative to the handles of the
directories that its lookup reached, so a component replaced in the meantime is never followed.

`O_EXEC` and `O_SEARCH` share an access-mode value, included in `O_ACCMODE`. They open files for
execution or directories for searching, not for reading, writing, or directory enumeration.
`F_GETFL`, `F_SETFL`, and descriptor duplication preserve this mode. Search-only directories can
be used by `fchdir()` and descriptor-relative operations such as `openat()`.
Hostfs `fchdir()` support is limited to these search-only handles.
Linux metadata updates on these handles use `/proc/self/fd` to retain inode identity after renames;
they require procfs, not read permission on the opened file.
Execute-only seeks maintain a virtual offset and use the pinned inode for `SEEK_END`;
failed negative or overflowing seeks leave the offset unchanged.

The existing permission model is unchanged: Linux hostfs checks the owner's execute/search bit
and does not require read permission. Windows hostfs and local FAT report no execute bits on
regular files, so opening existing regular files with `O_EXEC` fails with `EACCES` there; directory
search is supported. Host filesystem access remains constrained by the daemon's native permissions
and the handle-relative path sandbox. `O_EXEC | O_TRUNC` and combinations with another nonzero
access mode are rejected with `EINVAL`. As with other access modes, `O_CREAT` may create a new file
without requiring its resulting permissions to allow reopening it; the returned execute-only
descriptor still rejects data I/O.

`O_SYNC`, `O_DSYNC`, and `O_RSYNC` are currently advisory no-ops on both local FAT and hostfs.
The three names share a bit that is retained by `F_GETFL` and cannot be changed by `F_SETFL`.
They do **not** make writes or reads durable, flush host caches, or enable POSIX synchronized-I/O
completion; applications must not infer storage durability from a successful open or write.

`O_TTY_INIT` is defined as zero: the shared terminal state is initialized with conforming defaults,
so no extra initialization occurs on open. `O_NOCTTY` is satisfied by design because open never
assigns a controlling terminal. `O_NONBLOCK` remains effective for guest pipes and terminals;
ordinary file opens accept it without changing their I/O behavior.

`O_CLOEXEC` sets `FD_CLOEXEC` on the guest descriptor, which is then closed when the process
replaces its image, and `O_CLOFORK` sets `FD_CLOFORK`, which keeps a child of `fork()` from
inheriting it, as for local files. hostfsd does not use them.

#### Not Supported

| Operation                   | Reason                                              |
| --------------------------- | --------------------------------------------------- |
| `fstatat()` on `/mnt` paths | Requires path-based stat without pre-opened FD      |
| `link()` / `symlink()`      | Not applicable to hostfs                            |
| `chmod()` / `fchmod()`      | Host permissions are those of the `nanvixd` process |
| `fallocate()`               | Not forwarded to hostfsd                            |

### 3.7 C Bindings

C-compatible bindings are provided for `mount()` and `umount()`:

```c
int mount(const char *source, const char *target, const char *fstype, unsigned long flags);
int umount(const char *target);
```

These are defined in `src/libs/syscall/src/sys/mount/bindings/` and follow the same pattern as
other syscall C bindings (validate pointers, convert to Rust strings, call safe implementation,
set errno on error, return -1 on failure / 0 on success).

### 3.8 Edge Cases

1. **No host mount** — When no host mount is configured (no `-mount` or `-host-mount` option, and
   no `mount` or `host_mounts` key in the configuration file), no hostfsd worker is spawned. Guest
   `mount("hostfs")` still succeeds (vfsd enables path routing unconditionally), but subsequent
   file operations on `/mnt` paths will fail because the host-side handler is absent and the IKC
   channel has no receiver.
2. **Mount before calling `mount()`** — File operations on `/mnt` fail with an error since
   hostfs routing is not enabled.
3. **Double mount** — Rejected with `ResourceBusy` error.
4. **Umount without mount** — Rejected with `InvalidArgument` error.
5. **VM exit without umount** — No data loss; all writes were already committed to the host.
6. **Path traversal** — Paths resolving outside the sandbox root are rejected with a permission
   error, including through links whose targets do not exist, and absolute link targets that
   spell the root through another alias.
7. **FD table exhaustion** — Opening more files than the maximum limit returns an I/O error.
8. **hostfsd stops replying** — If callers wait on hostfsd for 30 seconds without any reply, vfsd
   fails them with `EIO` and marks the mount dead. Path operations on `/mnt` then fail with `EIO`
   until the guest calls `umount("/mnt")`, and operations on hostfs descriptors until it mounts
   hostfs again; vfsd never reconnects by itself.

---

## 4. Testing

### Integration Test: `mount-test`

The `mount-test` binary (`src/tests/integration/mount-test/`) is a comprehensive guest-side integration test
that exercises the full hostfs feature set in standalone mode. It is structured into phases:

1. **Mount lifecycle** — mount, double-mount rejection, umount, double-umount rejection, re-mount.
2. **Filesystem operations** — mkdir/rmdir, create/unlink, rename on `/mnt` paths.
3. **File operations** — write/read, positional reads and writes (`pread()`/`pwrite()`, which leave
   the file offset unchanged, also through `O_APPEND` descriptors, whose `write()` appends, also
   once `fcntl(F_SETFL)` set `O_APPEND`), reads and writes that the access mode of a descriptor or
   of its duplicate does not permit (`EBADF`, with the file and its offset unchanged), seek (from
   start/end), fstat (size verification), ftruncate, fsync, and private mappings (`mmap()`) on
   `/mnt` paths.
4. **Cross-filesystem consistency** — performs identical operations on both RAMFS and hostfs,
   verifying that results and error codes are consistent.

The test is run via:

```bash
nanvixd -mount ./bin/mount-test-data -- mount-test.initrd
```

The `mount-test-data/` directory is reset to pristine state before each test run by the build
system.

### Test Configuration

The test entry in [test-standalone.toml](../test/test-standalone.toml), shared by both hosts:

```toml
[[tests]]
build_modes = ["debug", "release"]
executor = "terminal"
program = "./bin/test-rust-mount-test.initrd"
extra_nanvixd_args = "-ramfs ./bin/standalone-rootfs.img -mount ./bin/mount-test-data"
expected_output = "ok"
expected_exit_code = 0
runs_on = ["microvm"]
```

### Integration Test: `test-rust-host-mounts`

The `test-rust-host-mounts` binary (`src/tests/integration/test-rust-host-mounts/`) runs with four
host mounts of directories that the build system resets before each test run, as it does
`mount-test-data/`: the legacy `-mount` at `/mnt`, a read-only mount at `/mnt/ro`, a read-write
mount at `/mnt/a/b` below the synthetic `/mnt/a`, and a read-only view of that same directory at
`/mnt/ro/view`. It checks that files with the same name never cross mounts, that nested mounts take
precedence, that synthetic directories list the mounts beneath them and reject changes, that every
change to a read-only mount fails with `EROFS`, and a write through one of its descriptors, which
are only open for reading, with `EBADF`, that moves and links between mounts fail with
`EXDEV`, that a change through one mount is visible at once through another, and that descriptors
keep their access across `dup()`, `fork()`, `*at()` calls, and descriptor reuse. The `mounts_test`
tests of hostfsd check the same rules through the wire protocol.
