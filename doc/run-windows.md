# Running Nanvix (Windows)

> **Prerequisite:** You must build Nanvix before running it. See [build-windows.md](build-windows.md)
for instructions.

On Windows, `nanvixd` runs in **standalone single-tenant mode**. Both `nanvixd` and the UserVM
are built natively with the WHP (Windows Hypervisor Platform) backend. Standalone interactive
mode (stdio attached to the console) is the primary workflow; HTTP mode is also supported with
some limitations (see [HTTP Mode](#http-mode)).

## Quick Start

Run a guest application via `nanvixd` in standalone interactive mode:

```powershell
.\bin\nanvixd.exe -- .\bin\hello-rust-nostd.elf
```

`nanvixd` loads the guest kernel (`kernel.elf`) from the directory that contains the `nanvixd.exe`
executable, such as `bin\` in a build tree or in a sysroot, regardless of the current working
directory. Pass `-bin-dir <dir>` to load it from a different directory.

## Table of Contents

- [Quick Start](#quick-start)
- [Creating Multibinary Images](#creating-multibinary-images)
- [Using `z.ps1 run`](#using-zps1-run)
- [Running nanvixd Directly](#running-nanvixd-directly)
  - [Enabling Host Networking](#enabling-host-networking)
  - [Mounting Host Directories](#mounting-host-directories)
  - [Passing Kernel Arguments](#passing-kernel-arguments)
- [HTTP Mode](#http-mode)
  - [Limitations vs. Linux HTTP Mode](#limitations-vs-linux-http-mode)
- [Running Containers](#running-containers)
  - [Configuring the Shim](#configuring-the-shim)
  - [Unpacking a Nanvix Image](#unpacking-a-nanvix-image)
  - [Running a Task with `ctr`](#running-a-task-with-ctr)
  - [Image-Based Runs](#image-based-runs)
- [Configuration File](#configuration-file)
  - [Pinning nanvixd to CPUs](#pinning-nanvixd-to-cpus)
- [Logging](#logging)
- [Expert Mode: Direct UserVM](#expert-mode-direct-uservm)
  - [Recognised Kernel Arguments](#recognised-kernel-arguments)
- [Benchmarking](#benchmarking)
  - [Quick Start](#quick-start-1)

---

## Creating Multibinary Images

Guest applications run alongside system daemons (`procd`, `memd`, and `vfsd`) inside a single VM.
These components must be bundled into a **multibinary image** with `mkimage` before launch.

The `mkimage` tool takes an output path and a list of `<path>;<name>` pairs, where `<path>` is
the path to the ELF binary and `<name>` is the logical name the kernel uses to identify it at
boot:

```powershell
.\bin\mkimage.exe -o my-app.img `
    .\bin\procd.elf`;procd `
    .\bin\memd.elf`;memd `
    .\bin\vfsd.elf`;vfsd `
    .\bin\my-app.elf`;my-app
```

The three daemon binaries (`procd.elf`, `memd.elf`, `vfsd.elf`) are shipped in the release
archive under `bin/`. Your application binary must be compiled and linked against `libc.a`
using the `user.ld` linker script (both also in the release archive).

Once the image is created, pass it to `nanvixd` as the program argument:

```powershell
.\bin\nanvixd.exe -- .\my-app.img
```

> **Important:** The daemon order in the `mkimage` command line matters. Daemons are started in
> the order they appear, and `procd` must be listed first because other daemons depend on it.

## Using `z.ps1 run`

The simplest way to run on Windows:

```powershell
.\z.ps1 run
```

This launches `nanvixd.exe` with the default guest binary (`bin/hello-rust-nostd.elf`). You can
override it:

```powershell
.\z.ps1 run -- -program bin\hello-rust-nostd.elf
```

| Option            | Default                    | Description               |
| ----------------- | -------------------------- | ------------------------- |
| `-program <path>` | `bin/hello-rust-nostd.elf` | Path to the guest binary. |

## Running nanvixd Directly

You can also invoke `nanvixd.exe` directly:

```powershell
.\bin\nanvixd.exe -- .\bin\hello-rust-nostd.elf
```

### Enabling Host Networking

By default, networking system calls from the guest are blocked. To allow the guest to access the
host network stack, pass `-allow-host-networking`. This test suite also runs servers on loopback
addresses, which `-allow-ingress loopback` exposes to the host (see
[Exposing Guest Endpoints](#exposing-guest-endpoints)):

```powershell
.\bin\nanvixd.exe -allow-host-networking -allow-ingress loopback -- .\bin\test-rust-network.elf
```

#### Filtering Host Egress

With host networking enabled, `-allow-host <rule>` and `-block-host <rule>` restrict which IPv4 and
IPv6 destinations the guest may reach with `connect()`, `sendto()`, and `sendmsg()`. Both flags are
repeatable and can be combined. Every rule is validated up front: a malformed rule rejects the whole
command line instead of being ignored. Denied destinations fail with `EACCES`.

A rule has the form `[tcp:|udp:](<ipv4>[/<n>]|\[<ipv6>[/<n>]\]|host)[:<port>]`: a single IPv4
address (`a.b.c.d`) or CIDR block (`a.b.c.d/n`), a single IPv6 address or CIDR block in brackets
(`[2001:db8::1]`, `[2001:db8::/32]`), or `host` for `127.0.0.0/8`, `::1`, and the unicast IPv4 and
IPv6 addresses of the host's interfaces, optionally narrowed to a transport and to a port between 1
and 65535:

| Rule                 | Matches                                                                 |
| -------------------- | ----------------------------------------------------------------------- |
| `10.0.0.0/8`         | Every port, over every transport                                        |
| `tcp:10.0.0.0/8`     | Every TCP port                                                          |
| `tcp:127.0.0.1:8080` | TCP port 8080 only                                                      |
| `10.0.0.1:22`        | Port 22, over TCP and UDP                                               |
| `[2001:db8::/32]`    | Every port of an IPv6 block, over every transport                       |
| `tcp:[::1]:8080`     | TCP port 8080 of the IPv6 loopback address only                         |
| `tcp:host:8080`      | TCP port 8080 of `127.0.0.0/8`, `::1`, and the host's unicast addresses |

Sockets other than TCP and UDP ones, such as raw sockets, have no ports: an `-allow-host` rule
permits them only if it names neither a transport nor a port, and every `-block-host` rule that
covers their destination denies them.

An IPv4-mapped IPv6 destination (`::ffff:a.b.c.d`), through which a dual-stack IPv6 socket reaches
an IPv4 host, is checked as the IPv4 address that it maps: the rules for `a.b.c.d` cover it, and no
IPv6 rule does, not even `[::/0]`. A rule for an IPv4-mapped address or block, such as
`[::ffff:10.0.0.0/104]`, is the rule for the IPv4 one (`10.0.0.0/8`). Other IPv6 addresses that
embed an IPv4 one, such as NAT64 (`64:ff9b::/96`), 6to4 (`2002::/16`), and IPv4-compatible
(`::a.b.c.d`) addresses, are checked as IPv6 addresses: block them with IPv6 rules of their own.

Many addresses may lead to the local host: every address of `127.0.0.0/8`, `::1`, and every IPv4
and IPv6 address of the host's network interfaces, along with their IPv4-mapped forms. A host
service that listens on a wildcard address (`0.0.0.0` or `::`) may be reached through several of
them, so a rule that names one of them does not cover the others: with
`-block-host tcp:127.0.0.1:8080`, the guest still reaches such a service through `127.0.0.2:8080`,
`[::1]:8080`, or the LAN address of the host. To block a service of the host, use the `host` target,
as in `-block-host tcp:host:8080`. It matches every address of `127.0.0.0/8`, `::1`, and the unicast
IPv4 and IPv6 addresses that the interfaces of the host use (preferred or deprecated ones) when the
rule is checked: on `connect()`, and on each send to an explicit destination (`sendto()` and
`sendmsg()`), even on a connected socket. Sends without a destination, which go to the peer of a
connected socket, are not checked again, so a connection keeps its access if the host gains or loses
addresses later. If the host cannot list the addresses of its interfaces, a `-block-host` rule for
`host` denies every destination on its transport and port, and every destination of sockets without
ports, while an `-allow-host` rule for `host` permits only `127.0.0.0/8` and `::1` on its transport
and port. When it starts, the network daemon logs a warning for each `-block-host` rule that names a
single address that the local host has then. The `host` target matches no other address, even one
that reaches the local host, such as a broadcast, multicast, or anycast address outside of
`127.0.0.0/8`, or an address that the host routes to itself without assigning it to an interface:
block such destinations with rules of their own. Aliases do not widen an allowlist, which permits
only the addresses that it names, besides port 53 with `-allow-dns`. An `-allow-host` rule for
`host` never permits an IPv6 link-local address (`fe80::/10`), which names an interface of the host
only with its scope, which the rules ignore: a host of another link may have it. The network daemon
learns of a change of the addresses of the host shortly after it happens, so a check right after one
may still find the addresses from before it.

Each destination is evaluated with fixed precedence, independent of the order of the flags:

1. A destination matching any `-block-host` rule is denied.
2. Otherwise, a destination matching any `-allow-host` rule is permitted.
3. Otherwise, when `-allow-dns` is given along with any `-allow-host` rule, a destination on the DNS
   port (53) is permitted over TCP and UDP, so that name resolution works.
4. Otherwise, the default action applies: deny when any `-allow-host` rule is given, allow
   otherwise.

An allowlist denies DNS like any other destination, unless you pass `-allow-dns` or permit the
resolver with a rule, such as `udp:10.0.0.53:53`. Earlier versions of `nanvixd` permitted DNS to
every destination for any allowlist.

| Posture                | Flags                                                    |
| ---------------------- | -------------------------------------------------------- |
| Deny all               | omit `-allow-host-networking`                            |
| Allow all              | `-allow-host-networking`                                 |
| Allowlist              | `-allow-host-networking -allow-host ...`                 |
| Allowlist with DNS     | `-allow-host-networking -allow-host ... -allow-dns`      |
| Blocklist              | `-allow-host-networking -block-host ...`                 |
| Allowlist with denials | `-allow-host-networking -allow-host ... -block-host ...` |

For example, to permit `10.0.0.0/8` except `10.0.0.1`:

```powershell
.\bin\nanvixd.exe -allow-host-networking -allow-host 10.0.0.0/8 -block-host 10.0.0.1 -- .\bin\test-rust-network.elf
```

To permit only a proxy that listens on TCP port 8080 of the host:

```powershell
.\bin\nanvixd.exe -allow-host-networking -allow-host tcp:127.0.0.1:8080 -- .\bin\test-rust-network.elf
```

To block TCP port 8080 of `127.0.0.0/8`, `::1`, and the unicast addresses of the host's interfaces:

```powershell
.\bin\nanvixd.exe -allow-host-networking -allow-ingress loopback -block-host tcp:host:8080 -- .\bin\test-rust-network.initrd
```

While any filter is active, `AF_UNIX` sockets, destinations other than IPv4 and IPv6 ones, and the
unspecified addresses (`0.0.0.0`, `::`, and `::ffff:0.0.0.0`) are denied: name the destination
instead, such as `127.0.0.1` or `::1`. Earlier versions of `nanvixd` denied every IPv6 socket and
destination while any filter was active: to keep IPv6 destinations closed under a blocklist, add
`-block-host [::/0]`.

#### Exposing Guest Endpoints

Guest sockets are host sockets, so a guest server would be reachable from the host, and from the
local network if it listened on the wildcard address (`0.0.0.0`) or on a LAN address of the host.
So, even with host networking enabled, the guest exposes no endpoint by default: `listen()` fails
with `EACCES`, and so does `bind()` of a UDP socket to a port other than 0 or of a Unix socket.
Sockets that only connect or send keep working, including the replies that they receive, and TCP
sockets still bind to any address before they connect. `-allow-ingress <mode>` exposes endpoints:

| Mode       | Exposes                                                                            |
| ---------- | ---------------------------------------------------------------------------------- |
| `deny`     | No endpoint (the default)                                                          |
| `loopback` | TCP listeners and UDP sockets bound to a loopback address (`127.0.0.0/8` or `::1`) |
| `any`      | Every endpoint, including wildcard, LAN, and Unix ones, as without this option     |

Only the local host reaches a loopback address. Under `loopback`, bind a TCP socket to one before
it listens: listening on an unbound socket binds it to the wildcard address, which stays denied.
The example of [Enabling Host Networking](#enabling-host-networking) runs guest servers that
clients of the host reach on `127.0.0.1`.

A UDP socket on an ephemeral port, which a bind to port 0 or its first send gives it, receives the
datagrams that any host sends to that port. So, unless the mode is `any`, or it is `loopback` and
the guest bound the socket to a loopback address, the network daemon delivers to a UDP socket only
the replies to its traffic: datagrams from a destination to which it sent or connected, among its
64 most recent ones. It discards the others, even when the guest only peeks at them, including
replies from another address or port than the one sent to, such as answers to a broadcast or
multicast query, and `poll()` may report a socket readable for a datagram that it then discards.

#### IPv6 Sockets

IPv6 sockets take and return complete IPv6 addresses (`struct sockaddr_in6`, with their flow
information and scope identifier), and `getaddrinfo()` and `getnameinfo()` convert numeric IPv6
hosts, such as `::1` or `fe80::1%2`. IPv6 sockets are dual-stack by default on every host:
`IPV6_V6ONLY` is off, as RFC 3493 and Linux make it, so an IPv6 socket also reaches IPv4 peers
through their IPv4-mapped addresses (`::ffff:a.b.c.d`), which the calls that return an address
report for them, and an IPv6 socket bound to `::` also receives IPv4 traffic. Setting `IPV6_V6ONLY`
before `bind()` makes a socket IPv6-only: then, as on Linux, an initial `connect()` and a datagram
`sendto()` to an IPv4-mapped address fail with `ENETUNREACH`, and `bind()` to one with `EINVAL`.
Changing `IPV6_V6ONLY` after `bind()` fails with `EINVAL`.

#### Socket Options

`getsockopt()` and `setsockopt()` support `SO_BROADCAST`, `SO_ERROR`, `SO_KEEPALIVE`, `SO_LINGER`,
`SO_RCVBUF`, `SO_RCVTIMEO`, `SO_REUSEADDR`, `SO_SNDBUF`, `SO_SNDTIMEO`, and `SO_TYPE` at the
`SOL_SOCKET` level, `TCP_NODELAY` for TCP sockets, and `IPV6_V6ONLY` for IPv6 sockets, with the
same values and layouts on every host. Any other option fails with `ENOPROTOOPT`. The options
apply to the host socket, with these differences between hosts:

- A Linux host reports twice the size set with `SO_RCVBUF` or `SO_SNDBUF`, as Linux does.
- Reading `SO_ERROR` clears the pending error on a Linux host, while a Windows host keeps reporting
  the error of a failed connection.
- `SO_REUSEADDR` is reported back on every host, but applies on a Linux host only, and to a UDP
  socket only with `-allow-ingress any`, since a UDP socket that shares a port with a host socket
  takes the datagrams sent to that port. On Windows, it would let a socket take the port of another
  one, and Windows reuses the addresses of closed connections anyway.
- `SO_LINGER` turned on (nonzero `l_onoff`) with a zero `l_linger` makes the close of a socket
  abortive, which resets its connection. With a nonzero `l_linger`, the option is reported back,
  but the close stays graceful and completes in the background, as with `SO_LINGER` turned off,
  instead of making `close()` wait for unsent data.

`SO_RCVTIMEO` and `SO_SNDTIMEO` take a `struct timeval`, and bound how long a call on the socket
waits in all, the same way on every host: the receive timeout a call of `recv()`, `recvfrom()`,
`recvmsg()`, or `accept()`, and the send timeout one of `send()`, `sendto()`, `sendmsg()`, or
`connect()`. A call that waits that long without moving any data fails with `EAGAIN`, or with
`EINPROGRESS` for a `connect()`, whose connection goes on in the background, as on Linux, and one
that moved some data returns its count. No data is lost, and signals still interrupt the calls:
as on Linux, a call that has a timeout fails with `EINTR`, or returns its count, even if the
handler of the signal was installed with `SA_RESTART`, which restarts only the calls that have
none. A zero timeout, the default, lets the calls wait for as long as they need, and so does one
too long to represent, while a negative one, or one whose microseconds are not less than a second,
fails with `EINVAL`.

### Mounting Host Directories

To make a host directory accessible to the guest at `/mnt`, use the `-mount` flag:

```powershell
.\bin\nanvixd.exe -mount C:\path\to\shared\dir -- .\bin\test-rust-file.elf
```

The guest can then read and write files under `/mnt/` which map to the host directory.

To mount several host directories, each read-only (`ro`) or read-write (`rw`), at `/mnt` or at
directories beneath it, repeat the `-host-mount <rw|ro> <host-dir> <guest-dir>` option. `-mount
<host-dir>` is a shorthand for `-host-mount rw <host-dir> /mnt`, and the two options combine:

```powershell
.\bin\nanvixd.exe `
    -host-mount ro C:\path\to\datasets /mnt/datasets `
    -host-mount rw C:\path\to\output /mnt/output `
    -- .\bin\test-rust-file.elf
```

A guest path belongs to the mount with the longest guest directory that holds it. Every change to a
read-only mount fails with `EROFS`, whatever the permissions of the host directory, and a rename or
a link between two mounts fails with `EXDEV`. The directories between `/mnt` and a guest directory
that no host mount provides, such as `/mnt` itself in the example above, are read-only and list only
the mounts beneath them. No two host mounts may share a guest directory, and guest directories, like
the names of host files, compare without case: `/mnt/data` and `/mnt/DATA` are the same one.

To deny the guest a path in or above a host mount, repeat the `-host-deny <guest-path>` option, for
example `-host-deny /mnt/output/secrets`: the listing of its directory still shows it, but
accessing it, or a path beneath it, fails with `EACCES`, except in the host mounts beneath it.
See [host-mount.md](host-mount.md) for the design and protocol details.

### Passing Kernel Arguments

To pass kernel arguments (written to guest control registers), use the `-kernel-args` flag:

```powershell
.\bin\nanvixd.exe -kernel-args snapshot -- .\bin\snapshot-rust-nostd.elf
```

See [Recognised Kernel Arguments](#recognised-kernel-arguments) below for available tokens.

Everything after `--` is forwarded to the application as arguments:

```powershell
.\bin\nanvixd.exe -- .\bin\echo-rust-nostd.elf arg1 arg2
```

Arguments and environment variables are packed into a single string separated
by `;`. The format is `<app args>;<env vars>`:

- Everything before the first unescaped `;` becomes command-line arguments.
- Everything after the first unescaped `;` becomes environment variables as
  space-separated `KEY=VALUE` pairs.

Use an empty string when neither is needed. To pass only environment variables, start the string
with `;`:

```powershell
# Arguments and environment variables.
.\bin\nanvixd.exe -- .\bin\echo-rust-nostd.elf "arg1 arg2;VAR1=foo VAR2=bar"

# Environment variables only.
.\bin\nanvixd.exe -- .\bin\echo-rust-nostd.elf ";VAR1=foo"
```

To include a literal `;` in any section, escape it as `\;`:

```powershell
# Argument containing a literal semicolon.
.\bin\nanvixd.exe -- .\bin\echo-rust-nostd.elf "arg1 with\;semicolon arg2;VAR1=foo"
# args: ["arg1", "with;semicolon", "arg2"]   env: ["VAR1=foo"]
```

> **Note:** Kernel arguments can be passed via `-kernel-args` on `nanvixd` (see
> [Passing Kernel Arguments](#passing-kernel-arguments)) or directly on the UserVM (see
> [Expert Mode: Direct UserVM](#expert-mode-direct-uservm)). They are not embedded in
> the initrd arguments string.

## HTTP Mode

`nanvixd` can also expose its REST control plane over HTTP on Windows. Launch it with
`-http-addr <addr>:<port>`:

```powershell
.\bin\nanvixd.exe -http-addr 127.0.0.1:8080
```

Clients then create, drive, and tear down User VMs through the REST API (this is the mode the
`nanvix-test` HTTP executor uses). Guest stdio is bridged through a per-process **named pipe**
gateway (`\\.\pipe\nanvix-standalone-gw-<pid>`) rather than the Unix-domain socket used on Linux,
unless a `NEW` request names host endpoints for it instead: named pipes, which `nanvixd` opens as
a client, for reading only for `stdin` and for writing only for `stdout` and `stderr`, or files (see
the [HTTP API reference](run-linux.md#new--spawn-an-application)). As on Linux, `terminal` decides
whether the console of the guest is a terminal, or behaves as a pipe (the default).

### Limitations vs. Linux HTTP Mode

HTTP mode on Windows is intended for **single-tenant standalone** deployments. It differs from the
Linux implementation in the following ways:

- **Named-pipe gateway.** The guest stdio gateway is a Windows named pipe instead of a
  Unix-domain socket.
- **Emulated stdin half-close.** Unix-domain sockets half-close the write direction to signal
  end-of-input (EOF) to the guest's stdin while keeping the output direction open. Windows named
  pipes have no half-close primitive, so the gateway emulates one with a small in-band framing on
  the input (consumer → guest stdin) direction: each record is a little-endian `u32` length
  followed by that many payload bytes, and a zero-length record marks EOF. The daemon-side bridge
  closes the guest's stdin when it reads the EOF record, while the pipe stays open for guest
  output. Because the EOF record shares the pipe's FIFO ordering with the preceding data, stdin
  bytes always reach the guest first, so stdin-driven workloads (e.g. `echo`) behave the same as on
  Linux. The framing is internal to the gateway transport; the guest stdout direction remains a raw
  byte stream.

## Running Containers

The containerd shim (`containerd-shim-nanvix-v1.exe`) runs Nanvix OCI images (see
[Building Nanvix OCI Images](docker-images.md)) with containerd 2.0 or later on Windows too, in two
ways: from the image, which the `windows-lcow` snapshotter of containerd unpacks (see
[Image-Based Runs](#image-based-runs)), or from an image that you unpack yourself, with
`ctr run --config` and an OCI runtime spec whose `root.path` names the unpacked image.

Build the shim along with the rest of Nanvix, which places `containerd-shim-nanvix-v1.exe` in
`bin\`:

```powershell
.\z.ps1 build -- all all-nanvix-shim
```

containerd for Windows (`containerd.exe` and `ctr.exe`) comes in the
`containerd-<version>-windows-amd64.tar.gz` archives of the
[containerd releases](https://github.com/containerd/containerd/releases). The shim itself needs no
administrator rights.

### Configuring the Shim

The shim reads the keys of the [shim configuration](run-linux.md#shim-configuration) from
`/etc/nanvix/shim-config.toml`, which Windows resolves on the drive of the current directory. The
shim runs in the bundle of its task, which containerd creates in its state directory, so put the file
at `\etc\nanvix\shim-config.toml` on the drive of the state directory of containerd: for example,
`C:\etc\nanvix\shim-config.toml` for the default state directory,
`C:\ProgramData\containerd\state`. Set `kernel_path` and `mkramfs_path`, whose defaults name the
Linux executables, to absolute paths, written as TOML literal strings, in single quotes:

```toml
kernel_path = 'C:\nanvix\bin\nanvixd.exe'
mkramfs_path = 'C:\nanvix\bin\mkramfs.exe'
```

### Unpacking a Nanvix Image

An unpacked image is a directory that holds the files of the image: its layers, extracted in order.
To unpack an image, save it to an archive, for example with `docker save` on a host that builds it
(Docker Desktop builds Linux images on Windows too) or with
`ctr images export --platform linux/amd64` from containerd. Then extract the archive, and each of
its layers, bottom-most first as its `manifest.json` lists them, with the `tar` of Windows:

```powershell
docker save myapp:latest -o myapp.tar
New-Item -ItemType Directory myapp\image, myapp\rootfs | Out-Null
tar -xf myapp.tar -C myapp\image
$manifest = (Get-Content -Raw -Encoding UTF8 myapp\image\manifest.json | ConvertFrom-Json)[0]
foreach ($layer in $manifest.Layers) {
    if (tar -tf "myapp\image\$layer" | Select-String -Quiet '(^|/)\.wh\.') {
        throw "$layer deletes files of lower layers"
    }
    tar -xf "myapp\image\$layer" -C myapp\rootfs
}
```

This extraction cannot apply whiteouts, the entries (`.wh.<name>`) with which a layer deletes files
of lower layers, so it stops at a layer that holds any. The images of
[Building Nanvix OCI Images](docker-images.md) only add files.

### Running a Task with `ctr`

Write an OCI runtime spec whose `root.path` names the unpacked image, by its absolute path, and
whose `annotations` hold the `com.nanvix.*` labels of the image (see the
[annotation reference](nanvix-oci-image-spec.md#annotation-reference)). `ctr run --config` does not
read the image, so take the labels from the configuration of the image, which the archive holds.
Read and write these files as UTF-8, without a byte order mark: otherwise, Windows PowerShell 5.1
reads and writes them in the ANSI code page, which corrupts the non-ASCII characters of a label or of
`root.path`.

```powershell
$config = Get-Content -Raw -Encoding UTF8 "myapp\image\$($manifest.Config)" | ConvertFrom-Json
$labels = $config.config.Labels
$spec = @{
    ociVersion  = '1.1.0'
    process     = @{ args = @($labels.'com.nanvix.initrd.path'); cwd = '/' }
    root        = @{ path = (Resolve-Path myapp\rootfs).Path }
    annotations = $labels
}
$json = $spec | ConvertTo-Json -Depth 4
[IO.File]::WriteAllText((Join-Path (Resolve-Path myapp).Path spec.json), $json)
```

Then run the task with the shim, which `--runtime` names by its absolute path. It may also name the
`io.containerd.nanvix.v1` runtime, for which containerd looks for `containerd-shim-nanvix-v1.exe` in
its `PATH`:

```powershell
ctr run --rm --null-io --config myapp\spec.json `
    --runtime C:\nanvix\bin\containerd-shim-nanvix-v1.exe myapp
```

`--null-io` discards the standard streams of the task. Without it, containerd gives the task named
pipes, which the shim passes to `nanvixd` in its `NEW` request, so that the program of the guest
reads and writes the console of `ctr`. To keep the console output of the guest, which holds the
kernel log, make `nanvixd` write it to a file with the `extra_args` of the shim configuration, for
example `extra_args = ['-console-file', 'C:\nanvix\console.log']`: otherwise, the shim logs it at
the debug level. Apart from that, the task runs as on Linux (see
[Building and Running](docker-images.md#building-and-running)): `ctr run` exits with the exit status
of the guest, and `ctr task kill` and `ctr task delete` stop a task that runs in the background
(`ctr run -d --null-io`), with its `nanvixd`.

### Image-Based Runs

containerd runs a task from an image, as with `ctr run <image> <id>` or through the CRI plugin
(Kubernetes), with a snapshotter, which unpacks the image and gives the task a rootfs mount. Its
default snapshotter on Windows, `windows`, cannot unpack a Linux image such as a Nanvix one: use
`windows-lcow`, which unpacks each layer of the image into an ext4 file system for a Linux utility
VM, and gives the task an `lcow-layer` mount of them (the shim rejects any other rootfs mount). The
shim extracts the initrd binary and the ramfs directory of the task from these layers, as overlayfs
would stack them (whiteouts and opaque directories included), to the `lcow-rootfs` directory of the
bundle of the task, which it removes when containerd deletes the task. It extracts only regular
files and directories: a symbolic link or a special file in the ramfs directory, or on the path of
a file to extract, makes it fail (`mkramfs` follows symbolic links on Linux, and skips the others).

The snapshotter gives each container a scratch disk, a copy of `scratch.vhdx` in its root directory,
which it creates with `runhcs.exe create-scratch` and a Linux utility VM if missing. The shim never
uses it: on a host without such a VM, create an empty file instead if there is none, for example for
the default root directory of containerd:

```powershell
$scratch = 'C:\ProgramData\containerd\root\io.containerd.snapshotter.v1.windows-lcow\scratch.vhdx'
if (-not (Test-Path $scratch)) { New-Item -ItemType File -Force $scratch }
```

On Windows, `ctr run` passes neither the labels of the image nor its `--label` flags to the shim, so
pass the `com.nanvix.*` settings as environment variables of the task, which the shim reads from a
spec without `com.nanvix.*` annotations (an image that sets them with `ENV` needs no flag).
`ctr run` also resolves the image for the platform of the host, whatever its `--platform` flag says,
so it cannot pick the Linux manifest of an image index (as Docker builds with attestations): save
the image as a single manifest, and import it without unpacking it, which `ctr run` does:

```powershell
docker save --platform linux/amd64 myapp:latest -o myapp.tar
ctr images import --platform linux/amd64 --no-unpack myapp.tar
ctr run --rm --null-io --snapshotter windows-lcow --platform linux/amd64 `
    --runtime io.containerd.nanvix.v1 `
    --env com.nanvix.os=nanvix --env com.nanvix.arch=x86 `
    --env com.nanvix.initrd.path=/initrd/myapp.elf --env com.nanvix.ramfs.root=/ramfs `
    docker.io/library/myapp:latest myapp
```

For the CRI plugin, give the runtime of the shim the `windows-lcow` snapshotter, and pull its images
for `linux/amd64` with it. `pod_annotations` passes the `com.nanvix.*` annotations of a pod to its
containers; without them, the shim reads the environment of each container:

```toml
version = 3

[plugins.'io.containerd.cri.v1.images'.runtime_platforms.nanvix]
  platform = 'linux/amd64'
  snapshotter = 'windows-lcow'

[plugins.'io.containerd.cri.v1.runtime'.containerd.runtimes.nanvix]
  runtime_type = 'io.containerd.nanvix.v1'
  snapshotter = 'windows-lcow'
  pod_annotations = ['com.nanvix.*']
```

## Configuration File

Instead of passing every option on the command line, you can set options in a TOML file and pass
it to `nanvixd` with `-config <file>`:

```powershell
.\bin\nanvixd.exe -config C:\nanvix\nanvixd.toml -- .\bin\hello-rust-nostd.elf
```

Each key sets the command-line option of the same name, without the leading dash and with dashes
replaced by underscores. Every key is optional:

| Key                     | Type             | Command-Line Option                                            |
| ----------------------- | ---------------- | -------------------------------------------------------------- |
| `http_addr`             | String           | `-http-addr <addr>:<port>`                                     |
| `bin_dir`               | String (path)    | `-bin-dir <dir>`                                               |
| `console_file`          | String (path)    | `-console-file <file>`                                         |
| `ramfs`                 | String (path)    | `-ramfs <file>`                                                |
| `log_dir`               | String (path)    | `-log-dir <dir>`                                               |
| `log_to_stdout`         | Boolean          | `-log-to-stdout`                                               |
| `snapshot`              | String (path)    | `-snapshot <path>`                                             |
| `mount`                 | String (path)    | `-mount <host-dir>`                                            |
| `host_mounts`           | Array of tables  | `-host-mount`, once per entry (see below)                      |
| `kernel_args`           | String           | `-kernel-args <args>`                                          |
| `allow_host_networking` | Boolean          | `-allow-host-networking`                                       |
| `allow_hosts`           | Array of strings | `-allow-host`, once per entry                                  |
| `block_hosts`           | Array of strings | `-block-host`, once per entry                                  |
| `allow_dns`             | Boolean          | `-allow-dns`                                                   |
| `allow_ingress`         | String           | `-allow-ingress <mode>`                                        |
| `gateway_sockaddr`      | String           | `-gateway-sockaddr <path>`                                     |
| `hwloc`                 | String (path)    | None (see [Pinning nanvixd to CPUs](#pinning-nanvixd-to-cpus)) |

For example, the following file starts `nanvixd` in HTTP mode with an egress allowlist. Write
Windows paths as TOML literal strings, in single quotes, so that backslashes are not treated as
escape sequences:

```toml
http_addr = "127.0.0.1:8080"
log_dir = 'C:\nanvix\logs'
allow_host_networking = true
allow_hosts = ["10.0.0.0/8"]
block_hosts = ["10.0.0.1"]
```

Each entry of `host_mounts` is a table with the `access` (`"ro"` or `"rw"`), the `host_dir`, and
the `guest_dir` of a host mount, for example:

```toml
host_mounts = [
    { access = "ro", host_dir = 'datasets', guest_dir = "/mnt/datasets" },
    { access = "rw", host_dir = 'D:\output', guest_dir = "/mnt/output" },
]
```

`nanvixd` checks the whole file at startup. It fails with an error that names the file if the file
is not valid TOML, has an unknown key or a value of the wrong type, or sets an invalid option, such
as a snapshot that does not exist. Relative paths are resolved against the directory that contains
the configuration file, not against the current working directory. The exception is
`gateway_sockaddr`, which must be a named pipe path, such as `\\.\pipe\nanvix-gw`, and is used as
is.

Options given on the command line take precedence over the configuration file, so you can refine a
shared file for each run:

- The operation mode and the log destination each count as one option. For example,
  `-- <program>` runs the program in interactive mode even if the file sets `http_addr`, and
  `-log-to-stdout` overrides a `log_dir` that the file sets.
- Host rules accumulate: the `allow_hosts` and `block_hosts` rules of the file apply together with
  the `-allow-host` and `-block-host` rules given on the command line.
- Host mounts accumulate as well: the `host_mounts` of the file apply together with the
  `-host-mount` options given on the command line. `-mount` is one option though, which overrides
  the `mount` key of the file.
- Flags that the file turns on, such as `allow_host_networking`, cannot be turned off on the
  command line.

### Pinning nanvixd to CPUs

The `hwloc` key names a hardware locality file (`hwloc.json`), whose `nanvixd_core_str` entry lists
the CPUs to which `nanvixd` pins itself on Linux:

```json
{
    "nanvixd_core_str": "10-19"
}
```

CPU pinning is not supported on Windows. `nanvixd` still checks the file and fails to start if it
has no `nanvixd_core_str` entry or if its CPU mask is malformed, but otherwise it logs a warning
and runs unpinned. See the Linux guide ([run-linux.md](run-linux.md#pinning-nanvixd-to-cpus)) for
the format of the file.

## Logging

`nanvixd` uses the `RUST_LOG` environment variable to set the level of its daemon-level logs:

```powershell
$env:RUST_LOG = "debug"
.\bin\nanvixd.exe -- .\bin\hello-rust-nostd.elf
```

By default, `nanvixd`'s own structured (`logrus`) records are written to an auto-named file
(`nanvixd_<timestamp>.log`) inside the log directory (overridable via `-log-dir <dir>`). Pass
`-log-to-stdout` to route those records to stdout instead:

```powershell
.\bin\nanvixd.exe -log-to-stdout -- .\bin\hello-rust-nostd.elf
```

This is useful when a parent process captures `nanvixd`'s stdout and forwards it to its own
log sink. `-log-to-stdout` and `-log-dir` are mutually exclusive.

In interactive mode, the stdout of `nanvixd` also carries the output of the guest, so the records
are interleaved with it. In HTTP mode, the output of the guest goes through the gateway instead.

## Expert Mode: Direct UserVM

> **Warning:** This is an expert-level feature intended for low-level debugging and kernel
> development. Most users should use `nanvixd` instead (see [Running nanvixd Directly](#running-nanvixd-directly)).

For low-level debugging, you can bypass `nanvixd` and run the UserVM directly:

```powershell
.\bin\uservm.exe -kernel .\bin\kernel.elf -initrd .\bin\hello-rust-nostd.elf
```

To debug the UserVM in Visual Studio Code, use the debug configurations described in
[setup-windows.md](setup-windows.md#debugging).

Optional flags:

| Flag                  | Description                                                      |
| --------------------- | ---------------------------------------------------------------- |
| `-stderr <file>`      | Redirect guest stderr to a file instead of host stderr.          |
| `-initrd-args <args>` | Arguments forwarded to the initrd payload (see below).           |
| `-kernel-args <args>` | Kernel arguments written to guest control registers (see below). |
| `-ramfs <file>`       | Path to a RAM filesystem image exposed to the guest.             |
| `-user-vm-id <id>`    | VM identifier (defaults to `0`).                                 |
| `-log-to-file`        | Write logs to files instead of stdout.                           |
| `-log-dir <dir>`      | Directory for log files (used with `-log-to-file`).              |

### Initrd Arguments

`-initrd-args "args;ENV=value"` supplies application arguments and environment variables.
The legacy spelling `-initrd_args` remains an alias. A literal semicolon is escaped as `\;`.
The initrd filename is prepended as `argv[0]`, as for single-binary ELF images.
Semicolons in the filename are escaped automatically before packing the command line.
Basenames containing ASCII spaces are rejected when a command line is packed; spaces in parent
directories are allowed. The boot parser uses single ASCII spaces between tokens, without quoting.

For multibinary (NVMB) images, an explicit value replaces the **last entry's** baked arguments
and environment; earlier entries (normally daemons) are unchanged. Omitting the flag retains all
baked command lines. An explicit empty value clears the application's baked arguments and
environment, leaving only `argv[0]`.

The VMM writes a `[u16 LE length][UTF-8 command line]` sidecar after the page-rounded image without
patching or rebuilding the image, including when it is file-backed on Windows. The kernel keeps
the sidecar mapped until the application is spawned. A zero length means no override.
The complete command line, including the prepended filename, must fit in 4092 bytes; malformed
lengths, out-of-bounds payloads, and invalid UTF-8 are rejected.

### Recognised Kernel Arguments

The `-kernel-args` flag accepts a space-separated list of tokens:

| Token      | Description                                                                     |
| ---------- | ------------------------------------------------------------------------------- |
| `snapshot` | Allow the guest to take exactly one VM snapshot via the `snapshot` kernel call. |

Example:

```powershell
.\bin\uservm.exe -kernel .\bin\kernel.elf `
  -initrd .\bin\snapshot-rust-nostd.elf `
    -kernel-args snapshot
```

Enable verbose logging with `RUST_LOG`:

```powershell
$env:RUST_LOG="trace"; .\bin\uservm.exe -kernel .\bin\kernel.elf -initrd .\bin\hello-rust-nostd.elf
```

## Benchmarking

Nanvix ships with `nanvix-bench`, a benchmarking tool that measures system performance. On Windows,
it supports standalone-mode benchmarks. See [benchmark.md](benchmark.md) for full details.

### Quick Start

```powershell
# Build with release settings.
.\z.ps1 build -- all RELEASE=yes LOG_LEVEL=panic

# Run the cold-start benchmark.
.\z.ps1 bench -- -benchmark cold-start -iterations 10

# Run the boot-time benchmark.
.\z.ps1 bench -- -benchmark boot-time -iterations 100

# See all options.
.\bin\nanvix-bench.exe -help
```
