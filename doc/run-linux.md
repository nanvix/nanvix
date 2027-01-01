# Running Nanvix (Linux)

> **Prerequisite:** You must build Nanvix before running it. See [build-linux.md](build-linux.md)
for instructions.

On Linux, Nanvix instances are launched and managed through `nanvixd`, which operates in one of
two mutually exclusive modes:

- **Interactive Mode**: runs a single application, waits for it to exit, and forwards its exit code.
- **HTTP Mode**: starts a REST server that spawns and kills applications on demand.

## Quick Start

Run a hello-world application and see its output on the terminal:

```bash
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/hello-rust-nostd.elf
```

`nanvixd` loads the guest kernel (`kernel.elf`) from the directory that contains the `nanvixd`
executable, such as `bin/` in a build tree or in a sysroot, regardless of the current working
directory. Pass `-bin-dir <dir>` to load it from a different directory.

## Table of Contents

- [Quick Start](#quick-start)
- [Creating Multibinary Images](#creating-multibinary-images)
- [Interactive Mode](#interactive-mode)
  - [Shim Configuration](#shim-configuration)
- [Running Containers](#running-containers)
  - [Building a Nanvix OCI image](#building-a-nanvix-oci-image)
  - [Importing and running with `ctr`](#importing-and-running-with-ctr)
  - [Enabling Host Networking](#enabling-host-networking)
  - [Mounting Host Directories](#mounting-host-directories)
  - [Passing Kernel Arguments](#passing-kernel-arguments)
- [HTTP Mode](#http-mode)
  - [Starting the Server](#starting-the-server)
  - [Spawning an Application (NEW)](#spawning-an-application-new)
  - [Communicating with an Application](#communicating-with-an-application)
  - [Waiting for an Application (WAIT)](#waiting-for-an-application-wait)
  - [Killing an Application (KILL)](#killing-an-application-kill)
  - [Shutting Down the Server](#shutting-down-the-server)
  - [HTTP API Reference](#http-api-reference)
  - [HTTP Error Codes](#http-error-codes)
- [Configuration File](#configuration-file)
  - [Pinning nanvixd to CPUs](#pinning-nanvixd-to-cpus)
- [Logging](#logging)
- [Expert Mode: Direct User VM](#expert-mode-direct-user-vm)
  - [Recognised Kernel Arguments](#recognised-kernel-arguments)

---

## Creating Multibinary Images

Guest applications run alongside system daemons (`procd`, `memd`, and `vfsd`) inside a single VM.
These components must be bundled into a **multibinary image** with `mkimage` before launch.

The `mkimage` tool takes an output path and a list of `<path>;<name>` pairs, where `<path>` is
the path to the ELF binary and `<name>` is the logical name the kernel uses to identify it at
boot:

```bash
./bin/mkimage.elf -o my-app.img \
    ./bin/procd.elf\;procd \
    ./bin/memd.elf\;memd \
    ./bin/vfsd.elf\;vfsd \
    ./bin/my-app.elf\;my-app
```

The three daemon binaries (`procd.elf`, `memd.elf`, `vfsd.elf`) are shipped in the release
archive under `bin/`. Your application binary must be compiled and linked against `libc.a`
using the `user.ld` linker script (both also in the release archive).

Once the image is created, pass it to `nanvixd` as the program argument:

```bash
./bin/nanvixd.elf -console-file /dev/stdout -- ./my-app.img
```

> **Important:** The daemon order in the `mkimage` command line matters. Daemons are started in
> the order they appear, and `procd` must be listed first because other daemons depend on it.

## Interactive Mode

Interactive mode runs a single application, waits for it to exit, and forwards its exit code.

### Shim Configuration

| Key            | Description                               | Default         |
| -------------- | ----------------------------------------- | --------------- |
| `kernel_path`  | Path to `nanvixd.elf` on the host.        | `nanvixd.elf`   |
| `mkramfs_path` | Path to `mkramfs.elf` on the host.        | `mkramfs.elf`   |
| `temp_dir`     | Directory for generated ramfs images.     | System temp dir |
| `extra_args`   | Additional arguments passed to `nanvixd`. | `[]`            |

Example:

```toml
kernel_path = "/opt/nanvix/bin/nanvixd.elf"
mkramfs_path = "/opt/nanvix/bin/mkramfs.elf"
temp_dir = "/tmp"
extra_args = ["-console-file", "/dev/null"]
```

> **Note:** The shim passes the standard streams that containerd gives a task (FIFOs) to nanvixd in
> its `NEW` request (see [NEW](#new--spawn-an-application)), so that they are those of the program
> of the guest. A task without them (`ctr run --null-io`) gets the null device for all three. The
> guest console, which holds the kernel log, goes wherever `extra_args` sends it
> (`-console-file`), or else to the standard error of nanvixd, which the shim logs at the debug
> level as it comes.

The shim runs in the bundle of its task, where relative paths would name files of the bundle, so use
absolute paths. A bare name, such as the default `nanvixd.elf`, is looked up in `PATH`, and nanvixd
then loads `kernel.elf` from its own directory; otherwise, the shim passes the directory of
`kernel_path` to nanvixd with `-bin-dir`.

## Running Containers

### Building a Nanvix OCI image

See [Building Nanvix OCI Images](docker-images.md) for Dockerfile patterns, annotation
conventions, and step-by-step build instructions.

### Importing and running with `ctr`

Once you have a Docker image, import it into containerd and run it with the Nanvix runtime:

```bash
./bin/nanvixd.elf -- ./bin/hello-rust-nostd.elf
```

By default, console output goes to a log file under `logs/`. Use `-console-file /dev/stdout` to
print it to the terminal instead:

```bash
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/hello-rust-nostd.elf
```

### Enabling Host Networking

By default, networking system calls from the guest are blocked. To allow the guest to access the
host network stack, pass `-allow-host-networking`. This test suite also runs servers on loopback
addresses, which `-allow-ingress loopback` exposes to the host (see
[Exposing Guest Endpoints](#exposing-guest-endpoints)):

```bash
./bin/nanvixd.elf -allow-host-networking -allow-ingress loopback -console-file /dev/stdout -- ./bin/test-rust-network.elf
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
IPv4 and IPv6 addresses of the interfaces of the host when the rule is checked: on `connect()`, and
on each send to an explicit destination (`sendto()` and `sendmsg()`), even on a connected socket.
Sends without a destination, which go to the peer of a connected socket, are not checked again, so a
connection keeps its access if the host gains or loses addresses later. If the host cannot list the
addresses of its interfaces, a `-block-host` rule for `host` denies every destination on its
transport and port, and every destination of sockets without ports, while an `-allow-host` rule for
`host` permits only `127.0.0.0/8` and `::1` on its transport and port. When it starts, the network
daemon logs a warning for each `-block-host` rule that names a single address that the local host
has then. The `host` target matches no other address, even one that reaches the local host, such as
a broadcast or multicast address outside of `127.0.0.0/8`, or an address that the host routes to
itself without assigning it to an interface: block such destinations with rules of their own.
Aliases do not widen an allowlist, which permits only the addresses that it names, besides port 53
with `-allow-dns`. An `-allow-host` rule for `host` permits an address of an interface other than
`127.0.0.0/8` and `::1` only if the routes of the host deliver the traffic of the network daemon to
it, on its transport and port, to the host itself, which they do not on a host with VRFs for an
address of an interface of another VRF, and not if the host cannot tell. The check ignores the
routing rules of the host that match the source address or port of the traffic, which the host
picks when a socket connects or sends, and its destination NAT, so such a rule may still permit
traffic that leaves the host. It never permits an IPv6 link-local address (`fe80::/10`), which names
an interface of the host only with its scope, which the rules ignore: a host of another link may
have it.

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

```bash
./bin/nanvixd.elf -allow-host-networking -allow-host 10.0.0.0/8 -block-host 10.0.0.1 -console-file /dev/stdout -- ./bin/test-rust-network.elf
```

To permit only a proxy that listens on TCP port 8080 of the host:

```bash
./bin/nanvixd.elf -allow-host-networking -allow-host tcp:127.0.0.1:8080 -console-file /dev/stdout -- ./bin/test-rust-network.elf
```

To block TCP port 8080 of `127.0.0.0/8`, `::1`, and the unicast addresses of the host's interfaces:

```bash
./bin/nanvixd.elf -allow-host-networking -allow-ingress loopback -block-host tcp:host:8080 -console-file /dev/stdout -- ./bin/test-rust-network.initrd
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

```bash
./bin/nanvixd.elf -mount /path/to/shared/dir -console-file /dev/stdout -- ./bin/test-rust-file.elf
```

The guest can then read and write files under `/mnt/` which map to the host directory.

To mount several host directories, each read-only (`ro`) or read-write (`rw`), at `/mnt` or at
directories beneath it, repeat the `-host-mount <rw|ro> <host-dir> <guest-dir>` option. `-mount
<host-dir>` is a shorthand for `-host-mount rw <host-dir> /mnt`, and the two options combine:

```bash
./bin/nanvixd.elf \
    -host-mount ro /path/to/datasets /mnt/datasets \
    -host-mount rw /path/to/output /mnt/output \
    -console-file /dev/stdout -- ./bin/test-rust-file.elf
```

A guest path belongs to the mount with the longest guest directory that holds it. Every change to a
read-only mount fails with `EROFS`, whatever the permissions of the host directory, and a rename or
a link between two mounts fails with `EXDEV`. The directories between `/mnt` and a guest directory
that no host mount provides, such as `/mnt` itself in the example above, are read-only and list only
the mounts beneath them. No two host mounts may share a guest directory.

To deny the guest a path in or above a host mount, repeat the `-host-deny <guest-path>` option, for
example `-host-deny /mnt/output/secrets`: the listing of its directory still shows it, but
accessing it, or a path beneath it, fails with `EACCES`, except in the host mounts beneath it.
See [host-mount.md](host-mount.md) for the design and protocol details.

### Passing Kernel Arguments

To pass kernel arguments (written to guest control registers), use the `-kernel-args` flag:

```bash
./bin/nanvixd.elf -kernel-args snapshot -console-file /dev/stdout -- ./bin/snapshot-rust-nostd.elf
```

See [Recognised Kernel Arguments](#recognised-kernel-arguments) below for available tokens.

Everything after `--` is forwarded to the application as arguments:

```bash
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/echo-rust-nostd.elf arg1 arg2
```

Arguments and environment variables are packed into a single string separated by `;`. The format
is `<app args>;<env vars>`:

- Everything before the first unescaped `;` becomes command-line arguments.
- Everything after the first unescaped `;` becomes environment variables as space-separated
  `KEY=VALUE` pairs.

Use an empty string when neither is needed. To pass only environment variables, start the string
with `;`:

```bash
# Arguments and environment variables.
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/echo-rust-nostd.elf "arg1 arg2;VAR1=foo VAR2=bar"

# Environment variables only.
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/echo-rust-nostd.elf ";VAR1=foo"
```

To include a literal `;` in any section, escape it as `\;`:

```bash
# Argument containing a literal semicolon.
./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/echo-rust-nostd.elf "arg1 with\;semicolon arg2;VAR1=foo"
# args: ["arg1", "with;semicolon", "arg2"]   env: ["VAR1=foo"]
```

> **Note:** Kernel arguments can be passed via `-kernel-args` on `nanvixd` (see
> [Passing Kernel Arguments](#passing-kernel-arguments)) or directly on the UserVM (see
> [Expert Mode: Direct User VM](#expert-mode-direct-user-vm)). They are not embedded in
> the initrd arguments string.

## HTTP Mode

HTTP mode starts `nanvixd` as a long-running server that exposes a RESTful API for spawning and
killing applications.

> **Required tools:** `curl` and `jq` (for the examples below).

### Starting the Server

```bash
NANVIX_HTTP_ADDR=127.0.0.1:8080
./bin/nanvixd.elf -http-addr $NANVIX_HTTP_ADDR
```

### Spawning an Application (NEW)

In a **second terminal**, send a `POST` request with `X-NVX-Message-Type: NEW`:

```bash
NANVIX_HTTP_ADDR=127.0.0.1:8080

NEW_JSON=$(jq -n \
    --arg tenant_id "foo" \
    --arg app_name "bar" \
    --arg program "./bin/hello-rust-nostd.elf" \
    --arg program_args "" \
    '{tenant_id: $tenant_id, app_name: $app_name, program: $program, program_args: $program_args}'
)

NEW_RESPONSE=$(curl \
    --silent \
    --header "Content-Type: application/json" \
    --header "X-NVX-Message-Type: NEW" \
    --request POST \
    --data "${NEW_JSON}" \
    http://${NANVIX_HTTP_ADDR})

APP_ID=$(echo ${NEW_RESPONSE} | jq -r '.user_vm_id')
GATEWAY_SOCKADDR=$(echo ${NEW_RESPONSE} | jq -r '.gateway_sockaddr')
```

### Communicating with an Application

Use the gateway socket to interact with the application's stdin/stdout via `netcat`:

```bash
nc -U ${GATEWAY_SOCKADDR}
```

```bash
echo "Hello World!" | nc -U -q 0 ${GATEWAY_SOCKADDR}
```

A `NEW` request may name files for the standard streams of the application instead (see
[NEW](#new--spawn-an-application)), for example to append its output and errors to one file:

```bash
NEW_JSON=$(jq -n --arg program "./bin/hello-rust-nostd.elf" --arg log "${PWD}/app.log" \
    '{tenant_id: "foo", app_name: "bar", program: $program, program_args: "",
      stdout: $log, stderr: $log}')
```

### Waiting for an Application (WAIT)

Send a `POST` request with `X-NVX-Message-Type: WAIT` to wait for an application to exit, without
stopping it. `nanvixd` replies once the application exits, with its exit status:

```bash
WAIT_JSON=$(jq -n \
    --argjson user_vm_id "${APP_ID}" \
    '{user_vm_id: $user_vm_id}'
)
curl \
    --silent \
    --header "Content-Type: application/json" \
    --header "X-NVX-Message-Type: WAIT" \
    --request POST \
    --data "${WAIT_JSON}" \
    http://${NANVIX_HTTP_ADDR}
```

`nanvixd` serves connections concurrently, so it keeps serving other requests while a `WAIT` request
waits.

### Killing an Application (KILL)

Send a `POST` request with `X-NVX-Message-Type: KILL` to signal an application. For `SIGKILL`, or
if the request names no signal, `nanvixd` stops the application at once, and replies with exit
status `137` (128 + the signal). It delivers any other signal to the application, which may handle
it, and replies once the application got it, as `kill(2)` returns: send a `WAIT` request to learn
its exit status, and a `SIGKILL` if it does not exit in time. For example, to deliver `SIGTERM`:

```bash
KILL_JSON=$(jq -n \
    --argjson user_vm_id "${APP_ID}" \
    '{user_vm_id: $user_vm_id, signal: 15}'
)
curl \
    --silent \
    --header "Content-Type: application/json" \
    --header "X-NVX-Message-Type: KILL" \
    --request POST \
    --data "${KILL_JSON}" \
    http://${NANVIX_HTTP_ADDR}
```

### Shutting Down the Server

Press `Ctrl-C` in the terminal where `nanvixd` is running, or send it `SIGTERM` (for instance, with
`kill <pid>`). `nanvixd` shuts down gracefully on `SIGINT`, `SIGTERM`, `SIGHUP`, and `SIGQUIT`: it
closes the connections that it serves, which cancels their in-flight requests, and tears down the
running application and removes its gateway socket before it exits. Avoid `SIGKILL`
(`kill -9`), which cannot be handled, and leaves the gateway socket behind.

### HTTP API Reference

All requests are `POST` to `http://<host:port>/`. The message type is specified via the
`X-NVX-Message-Type` header.

#### NEW — Spawn an Application

**Request header:** `X-NVX-Message-Type: NEW`

**Request body:**

| Field          | Type   | Required | Description                               |
| -------------- | ------ | -------- | ----------------------------------------- |
| `tenant_id`    | string | yes      | Tenant identifier for resource isolation. |
| `app_name`     | string | yes      | Application name for identification.      |
| `program`      | string | yes      | Path to the program binary to execute.    |
| `program_args` | string | yes      | Arguments and environment variables.      |
| `stdin`        | string | no       | Host endpoint of the standard input.      |
| `stdout`       | string | no       | Host endpoint of the standard output.     |
| `stderr`       | string | no       | Host endpoint of the standard error.      |
| `terminal`     | bool   | no       | Whether the console is a terminal.        |

Arguments and environment variables are packed into a single string separated by `;`. The format
is `<app args>;<env vars>`. Everything before the first unescaped semicolon becomes command-line
arguments; everything after the first unescaped semicolon becomes environment variables as
space-separated `KEY=VALUE` pairs (e.g., `"arg1 arg2;VAR1=foo VAR2=bar"`).
Use an empty string when neither is needed. To pass only environment variables, start the string
with `;`. To include a literal `;` in any section, escape it as `\;`.

`stdin`, `stdout`, and `stderr` name host endpoints for the standard streams of the application,
instead of the gateway socket: FIFOs or files (named pipes or files on Windows), which `nanvixd`
opens before it starts the application, and an absent or empty field names none. A `NEW` request
that names any endpoint gets no gateway socket, and a stream that it does not name behaves as
`/dev/null`. The application reads `stdin` to its end, and `nanvixd` passes each write of the
application to `stdout` or `stderr` as it is, without buffering. It opens a FIFO for writing
(`stdout`, `stderr`) once a reader opens it, and a file for reading from its start, or for
appending, creating it if missing. `stdout` and `stderr` may name the same endpoint, even through
two paths of the same file, which then gets both streams, in the order in which the application
wrote them. The request fails (`NEW_REQUEST_FAILED`) and starts no application if an endpoint does
not open within 10 seconds.

`nanvixd` opens a FIFO for reading (`stdin`) at once, without waiting for a writer, as the client
may have closed its write end before: `ctr run` does so when its own standard input is empty. A
writer may open the FIFO until 10 seconds after the request: the application then reads what it
writes, until every writer closed the FIFO. If no writer opens it by then, the standard input of
the application ends.

The application does not notice the reader of an output endpoint going away. `nanvixd` holds a read
end of each output FIFO, which it must be allowed to read (a request whose output FIFO it may only
write fails), so that the writes of the application wait until a reader opens the FIFO again, which
then gets the rest. An endpoint that fails, such as a named pipe whose server went away on Windows,
gets no more output: `nanvixd` logs it once, and discards the rest of the stream.

`terminal` tells whether the console of the application is a terminal, as containerd's `terminal`
(`ctr run -t`): with line editing, echo, and terminal-generated signals (`^C`). Without one (the
default), with endpoints as with the gateway socket, the console behaves as a pipe: every byte of
the standard input reaches the application as it is, without echo, and only the end of the standard
input ends it. Only its input processing changes: the console stays a terminal (`isatty()`), whose
attributes and job control (`SIGTTIN`, `SIGTTOU`) the application may still use. The mode takes
effect through `vfsd`: an application that runs without it, such as a bare ELF program, reads the
console as it is either way. The guest must come from the build of `nanvixd`: an older `vfsd` keeps
a terminal, and so does a newer one with an older host, which sends it no mode, if that host speaks
the console protocol of `vfsd` and answers its console poll at its startup: else, `vfsd` may wait
there. A VM restored from a snapshot (`-snapshot`) keeps the mode that its console had in the
snapshot, unless the snapshot predates the console subscription of `vfsd`: the restoring request
then sets it. A terminal takes its input from the host only as the application reads its console, or
polls it for input (`POLLIN`, even with a zero timeout), so that a `^C` raises its signal only then,
and only once a foreground process group is set (`tcsetpgrp()`), as a shell does: to signal an
application otherwise, send it the signal in a `KILL` request.

**Success response (200):**

| Field              | Type   | Description                                                      |
| ------------------ | ------ | ---------------------------------------------------------------- |
| `user_vm_id`       | object | Identifier of the application, such as `{"value": 1}`.           |
| `gateway_sockaddr` | string | Socket address for the application's I/O (empty, for endpoints). |

`nanvixd` runs one application at a time: a `NEW` request fails while an application runs, and it
replaces an application that exited. `WAIT` and `KILL` requests name the application with the
`user_vm_id` object that `NEW` returns, and they fail for any other identifier. Each `NEW` request
returns a new identifier, so that a late request for an application that another one replaced
fails, instead of reaching its replacement.

#### WAIT — Wait for an Application

**Request header:** `X-NVX-Message-Type: WAIT`

**Request body:**

| Field        | Type   | Required | Description                                         |
| ------------ | ------ | -------- | --------------------------------------------------- |
| `user_vm_id` | object | yes      | Identifier of the application, as `NEW` returns it. |

**Success response (200):** sent once the application exits.

| Field       | Type    | Description                                                |
| ----------- | ------- | ---------------------------------------------------------- |
| `exit_code` | integer | Exit status of the application, as for `KILL` (see below). |

Any number of `WAIT` requests may wait for an application at the same time. Once the application
exited, `nanvixd` keeps its exit status until a `NEW` request replaces it, so later `WAIT` and `KILL`
requests reply with it at once. A `WAIT` request leaves the gateway socket of the application in
place, so that a consumer can still read the output of the application. For an application whose
`NEW` request named endpoints, `nanvixd` replies once it wrote the last output of the application
to them and closed them, so that a file is complete when `WAIT` replies: it then also waits for a
reader of an output FIFO to take the rest of the output, unless a `KILL` request drops it.

#### KILL — Terminate an Application

**Request header:** `X-NVX-Message-Type: KILL`

**Request body:**

| Field        | Type    | Required | Description                                         |
| ------------ | ------- | -------- | --------------------------------------------------- |
| `user_vm_id` | object  | yes      | Identifier of the application, as `NEW` returns it. |
| `signal`     | integer | no       | Signal from 1 to 64 (default `9`, `SIGKILL`).       |

**Success response (200):**

| Field       | Type    | Description                                                         |
| ----------- | ------- | ------------------------------------------------------------------- |
| `exit_code` | integer | Exit status of the application (see below), absent for a delivery.  |

For `SIGKILL`, or no signal, `KILL` is a hard stop: `nanvixd` stops the User VM at once and waits
for it to exit. If the User VM does not stop within 10 seconds, `nanvixd` aborts it, even if the
client closed the connection meanwhile, and every `KILL` request for it fails, as the abort does not
confirm that the User VM stopped (`WAIT` requests reply with `-1`). `nanvixd` removes the gateway
socket of the application before it replies, or closes its endpoints, dropping the output that they
did not get yet.

`nanvixd` delivers any other signal to the application, the program that `NEW` started, as `kill(2)`
does: the application may catch it, ignore it, or take its default action. `SIGSTOP` and `SIGCONT`
stop and resume it. `nanvixd` replies once the guest got the signal, without an exit status, and
leaves the gateway socket in place, as the application may still run. The request fails
(`KILL_REQUEST_FAILED`) if the guest cannot deliver the signal, or does not acknowledge it within 10
seconds. `nanvixd` does not escalate to `SIGKILL` by itself: a client that wants a bounded stop
sends a `SIGKILL` once its own grace period expires, as containerd does.

The exit status of an application is 128 + the signal of the `KILL` request that stopped it (`137`
for `SIGKILL`), the exit status that the application chose if it exited on its own, 128 + the signal
if the default action of a signal terminated it in the guest (`143` for a `SIGTERM` that it did not
handle, `139` if a fault raised `SIGSEGV`), or `-1` if its User VM failed. A `KILL` request for an
application that already exited replies with its exit status, whatever its signal, and removes the
gateway socket of the application.

### HTTP Error Codes

All error responses use the `ErrorResponse` schema with a machine-readable `code` and a
human-readable `message`. Callers should branch on `code` and relay `message` for diagnostics.

| Code                   | HTTP Status | Cause                              |
| ---------------------- | ----------- | ---------------------------------- |
| `MISSING_MESSAGE_TYPE` | 400         | Missing or invalid message type.   |
| `BODY_READ_FAILED`     | 500         | Could not read the request body.   |
| `INVALID_NEW_PAYLOAD`  | 400         | Invalid JSON for a `NEW` request.  |
| `NEW_REQUEST_FAILED`   | 500         | Application creation failed.       |
| `INVALID_WAIT_PAYLOAD` | 400         | Invalid JSON for a `WAIT` request. |
| `WAIT_REQUEST_FAILED`  | 500         | No application to wait for.        |
| `INVALID_KILL_PAYLOAD` | 400         | Invalid JSON or signal for `KILL`. |
| `KILL_REQUEST_FAILED`  | 500         | Application termination failed.    |

**Example error response:**

```json
{
  "code": "INVALID_NEW_PAYLOAD",
  "message": "failed to deserialize request body: missing field `program`"
}
```

## Configuration File

Instead of passing every option on the command line, you can set options in a TOML file and pass
it to `nanvixd` with `-config <file>`:

```bash
./bin/nanvixd.elf -config /etc/nanvix/nanvixd.toml -- ./bin/hello-rust-nostd.elf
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
| `gdb_port`              | Integer          | `-gdb-port <port>` (builds with the `gdb` feature)             |
| `allow_host_networking` | Boolean          | `-allow-host-networking`                                       |
| `allow_hosts`           | Array of strings | `-allow-host`, once per entry                                  |
| `block_hosts`           | Array of strings | `-block-host`, once per entry                                  |
| `allow_dns`             | Boolean          | `-allow-dns`                                                   |
| `allow_ingress`         | String           | `-allow-ingress <mode>`                                        |
| `gateway_sockaddr`      | String (path)    | `-gateway-sockaddr <path>`                                     |
| `hwloc`                 | String (path)    | None (see [Pinning nanvixd to CPUs](#pinning-nanvixd-to-cpus)) |

For example, the following file starts `nanvixd` in HTTP mode with an egress allowlist:

```toml
http_addr = "127.0.0.1:8080"
log_dir = "/var/log/nanvix"
allow_host_networking = true
allow_hosts = ["10.0.0.0/8"]
block_hosts = ["10.0.0.1"]
```

Each entry of `host_mounts` is a table with the `access` (`"ro"` or `"rw"`), the `host_dir`, and
the `guest_dir` of a host mount, for example:

```toml
host_mounts = [
    { access = "ro", host_dir = "datasets", guest_dir = "/mnt/datasets" },
    { access = "rw", host_dir = "/srv/output", guest_dir = "/mnt/output" },
]
```

`nanvixd` checks the whole file at startup. It fails with an error that names the file if the file
is not valid TOML, has an unknown key or a value of the wrong type, or sets an invalid option, such
as a snapshot that does not exist. Relative paths are resolved against the directory that contains
the configuration file, not against the current working directory.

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

The containerd shim can pass a configuration file to `nanvixd` through `extra_args` (see
[Shim Configuration](#shim-configuration)), for example
`extra_args = ["-config", "/etc/nanvix/nanvixd.toml"]`. The options that the shim sets itself,
such as `-http-addr` and `-console-file`, take precedence over the file.

### Pinning nanvixd to CPUs

The `hwloc` key names a hardware locality file (`hwloc.json`), the JSON file that
`nanvix-bench -hwloc` also reads. `nanvixd` pins itself to the CPUs that the `nanvixd_core_str`
entry of this file lists, so all threads of `nanvixd`, including those that run User VMs, run on
these CPUs:

```json
{
    "client_core_str": "0-9",
    "nanvixd_core_str": "10-19"
}
```

Each entry is a CPU mask: a comma-separated list of CPU indices and inclusive ranges of CPU
indices, such as `0-3,5`, where each index is less than 1024. Each component reads its own entry
and ignores the others: `nanvix-bench` pins itself to the CPUs of `client_core_str`, and `nanvixd`
to those of `nanvixd_core_str`. `nanvixd` fails to start if the file has no `nanvixd_core_str`
entry or if its CPU mask is malformed.

## Logging

`nanvixd` uses the `RUST_LOG` environment variable to set the level of its daemon-level logs.
This applies to both interactive and HTTP modes:

```bash
RUST_LOG=debug ./bin/nanvixd.elf -console-file /dev/stdout -- ./bin/hello-rust-nostd.elf
RUST_LOG=trace ./bin/nanvixd.elf -http-addr 127.0.0.1:8080
```

By default, `nanvixd`'s own structured (`logrus`) records are written to an auto-named file
(`nanvixd_<timestamp>.log`) inside the log directory (overridable via `-log-dir <dir>`). Pass
`-log-to-stdout` to route those records to stdout instead:

```bash
./bin/nanvixd.elf -log-to-stdout -- ./bin/hello-rust-nostd.elf
```

This is useful when a parent process (for example, the Nanvix containerd shim) captures
`nanvixd`'s stdout and forwards it to its own log sink. `-log-to-stdout` and `-log-dir` are
mutually exclusive.

In interactive mode, the stdout of `nanvixd` also carries the output of the guest, so the records
are interleaved with it. In HTTP mode, the output of the guest goes through the gateway instead.

## Expert Mode: Direct User VM

> **Warning:** This is an expert-level feature intended for low-level debugging and kernel
> development. Most users should use `nanvixd` instead (see [Interactive Mode](#interactive-mode)).

The `uservm.elf` binary can be launched directly, bypassing `nanvixd`. The guest kernel boots,
runs the initrd payload, and exits.

```bash
./bin/uservm.elf -kernel ./bin/kernel.elf -initrd ./bin/hello-rust-nostd.elf
```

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
patching or rebuilding the image. The kernel keeps the sidecar mapped until the application is
spawned. A zero length means no override. The complete command line, including the prepended
filename, must fit in 4092 bytes; malformed lengths, out-of-bounds payloads, and invalid UTF-8
are rejected.

### Recognised Kernel Arguments

The `-kernel-args` flag accepts a space-separated list of tokens:

| Token      | Description                                                                     |
| ---------- | ------------------------------------------------------------------------------- |
| `snapshot` | Allow the guest to take exactly one VM snapshot via the `snapshot` kernel call. |

Example:

```bash
./bin/uservm.elf -kernel ./bin/kernel.elf \
  -initrd ./bin/snapshot-rust-nostd.elf \
    -kernel-args snapshot
```

Enable verbose logging with `RUST_LOG`:

```bash
RUST_LOG=debug ./bin/uservm.elf -kernel ./bin/kernel.elf \
  -initrd ./bin/hello-rust-nostd.elf
```
