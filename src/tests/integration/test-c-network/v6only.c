/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the IPv4-mapped IPv6 address (::ffff:a.b.c.d) of the IPv4 address `addr` with the port
// `port`, in network byte order.
static struct sockaddr_in6 mapped6(struct in_addr addr, in_port_t port)
{
    struct sockaddr_in6 mapped;
    memset(&mapped, 0, sizeof(mapped));
    mapped.sin6_len = sizeof(mapped);
    mapped.sin6_family = AF_INET6;
    mapped.sin6_port = port;
    mapped.sin6_addr.s6_addr[10] = 0xff;
    mapped.sin6_addr.s6_addr[11] = 0xff;
    memcpy(&mapped.sin6_addr.s6_addr[12], &addr, sizeof(addr));
    return (mapped);
}

// Asserts that `addr`, of `len` bytes, is the IPv4-mapped IPv6 address of `ipv4` with `port`.
static void assert_mapped(const struct sockaddr_in6 *addr,
                          socklen_t len,
                          struct in_addr ipv4,
                          in_port_t port)
{
    assert(len == sizeof(*addr));
    assert(addr->sin6_len == sizeof(*addr));
    assert(addr->sin6_family == AF_INET6);
    assert(IN6_IS_ADDR_V4MAPPED(&addr->sin6_addr));
    assert(memcmp(&addr->sin6_addr.s6_addr[12], &ipv4, sizeof(ipv4)) == 0);
    assert(addr->sin6_port == port);
}

// Returns the value of IPV6_V6ONLY of the socket `sockfd`.
static int get_v6only(int sockfd)
{
    int value = -1;
    socklen_t len = sizeof(value);
    assert(getsockopt(sockfd, IPPROTO_IPV6, IPV6_V6ONLY, &value, &len) == 0);
    assert(len == sizeof(value));
    return (value);
}

// Returns a new IPv6 socket of `type`, made IPv6-only if `v6only` is set.
static int new_socket6(int type, int v6only)
{
    int sockfd = socket(AF_INET6, type, 0);
    assert(sockfd >= 0);
    if (v6only) {
        assert(setsockopt(sockfd, IPPROTO_IPV6, IPV6_V6ONLY, &v6only, sizeof(v6only)) == 0);
    }
    return (sockfd);
}

// Returns a new IPv4 socket of `type` bound to an ephemeral port of `addr`, and reports its address
// in `name`.
static int new_socket4(int type, struct in_addr addr, struct sockaddr_in *name)
{
    int sockfd = socket(AF_INET, type, 0);
    assert(sockfd >= 0);
    struct sockaddr_in bindaddr;
    memset(&bindaddr, 0, sizeof(bindaddr));
    bindaddr.sin_len = sizeof(bindaddr);
    bindaddr.sin_family = AF_INET;
    bindaddr.sin_addr = addr;
    assert(bind(sockfd, (const struct sockaddr *)&bindaddr, sizeof(bindaddr)) == 0);
    socklen_t len = sizeof(*name);
    assert(getsockname(sockfd, (struct sockaddr *)name, &len) == 0);
    assert(len == sizeof(*name));
    return (sockfd);
}

// Asserts that a call failed with `error`.
static void assert_fails(int result, int error)
{
    assert(result == -1);
    assert(errno == error);
    errno = 0;
}

// Tests that IPv6 TCP and UDP sockets are dual-stack by default, on every host.
static void test_default(void)
{
    const int types[] = {SOCK_STREAM, SOCK_DGRAM};
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        int sockfd = new_socket6(types[i], 0);
        assert(get_v6only(sockfd) == 0);
        assert(close(sockfd) == 0);
    }
}

// Tests that a dual-stack TCP socket connects to an IPv4 server through its IPv4-mapped address,
// which the client reports for its peer and for itself, while the server sees an IPv4 peer.
static void test_dual_stack_stream(struct in_addr sin_addr)
{
    struct sockaddr_in server;
    int listener = new_socket4(SOCK_STREAM, sin_addr, &server);
    assert(listen(listener, 1) == 0);

    int client = new_socket6(SOCK_STREAM, 0);
    struct sockaddr_in6 destination = mapped6(sin_addr, server.sin_port);
    assert(connect(client, (const struct sockaddr *)&destination, sizeof(destination)) == 0);
    struct sockaddr_in6 peer;
    socklen_t len = sizeof(peer);
    assert(getpeername(client, (struct sockaddr *)&peer, &len) == 0);
    assert_mapped(&peer, len, sin_addr, server.sin_port);
    struct sockaddr_in6 self;
    len = sizeof(self);
    assert(getsockname(client, (struct sockaddr *)&self, &len) == 0);
    assert_mapped(&self, len, sin_addr, self.sin6_port);

    struct sockaddr_in client4;
    len = sizeof(client4);
    int accepted = accept(listener, (struct sockaddr *)&client4, &len);
    assert(accepted >= 0);
    assert(len == sizeof(client4));
    assert(client4.sin_family == AF_INET);
    assert(client4.sin_addr.s_addr == sin_addr.s_addr);
    assert(client4.sin_port == self.sin6_port);

    char byte = 0;
    assert(send(client, "4", 1, 0) == 1);
    assert(recv(accepted, &byte, 1, 0) == 1 && byte == '4');
    assert(send(accepted, "6", 1, 0) == 1);
    assert(recv(client, &byte, 1, 0) == 1 && byte == '6');

    assert(close(accepted) == 0);
    assert(close(client) == 0);
    assert(close(listener) == 0);
}

// Tests that a dual-stack UDP socket sends to an IPv4 socket through its IPv4-mapped address, and
// receives its reply from that address, while the IPv4 socket sees an IPv4 source.
static void test_dual_stack_dgram(struct in_addr sin_addr)
{
    struct sockaddr_in server;
    int receiver = new_socket4(SOCK_DGRAM, sin_addr, &server);
    int sender = new_socket6(SOCK_DGRAM, 0);
    struct sockaddr_in6 destination = mapped6(sin_addr, server.sin_port);
    assert(sendto(sender, "p", 1, 0, (const struct sockaddr *)&destination, sizeof(destination)) ==
           1);

    char byte = 0;
    struct sockaddr_in source4;
    socklen_t len = sizeof(source4);
    assert(recvfrom(receiver, &byte, 1, 0, (struct sockaddr *)&source4, &len) == 1);
    assert(byte == 'p');
    assert(len == sizeof(source4));
    assert(source4.sin_family == AF_INET);
    assert(source4.sin_addr.s_addr == sin_addr.s_addr);
    assert(sendto(receiver, "r", 1, 0, (const struct sockaddr *)&source4, sizeof(source4)) == 1);

    struct sockaddr_in6 source;
    len = sizeof(source);
    assert(recvfrom(sender, &byte, 1, 0, (struct sockaddr *)&source, &len) == 1);
    assert(byte == 'r');
    assert_mapped(&source, len, sin_addr, server.sin_port);

    assert(close(sender) == 0);
    assert(close(receiver) == 0);
}

// Tests that an IPv6-only socket does not reach IPv4-mapped addresses, and fails as on Linux on
// every host: connect() and sendto() with ENETUNREACH, and bind() with EINVAL. Also tests that
// IPV6_V6ONLY does not change once the socket is bound.
static void test_v6only(struct in_addr sin_addr)
{
    struct sockaddr_in server;
    int listener = new_socket4(SOCK_STREAM, sin_addr, &server);
    assert(listen(listener, 1) == 0);
    const struct sockaddr_in6 destination = mapped6(sin_addr, server.sin_port);
    const struct sockaddr *to = (const struct sockaddr *)&destination;
    const struct sockaddr_in6 local = mapped6(sin_addr, 0);
    const struct sockaddr *at = (const struct sockaddr *)&local;

    errno = 0;
    const int types[] = {SOCK_STREAM, SOCK_DGRAM};
    for (size_t i = 0; i < sizeof(types) / sizeof(types[0]); i++) {
        int sockfd = new_socket6(types[i], 1);
        assert(get_v6only(sockfd) == 1);
        // A failed connect() may bind a datagram socket to a port, as Linux does, so that any
        // later bind() fails, so bind() goes first.
        assert_fails(bind(sockfd, at, sizeof(local)), EINVAL);
        assert_fails(connect(sockfd, to, sizeof(destination)), ENETUNREACH);
        if (types[i] == SOCK_DGRAM) {
            assert_fails((int)sendto(sockfd, "x", 1, 0, to, sizeof(destination)), ENETUNREACH);
        }
        assert(close(sockfd) == 0);
    }

    int sockfd = new_socket6(SOCK_DGRAM, 0);
    assert(bind(sockfd, at, sizeof(local)) == 0);
    const int on = 1;
    assert_fails(setsockopt(sockfd, IPPROTO_IPV6, IPV6_V6ONLY, &on, sizeof(on)), EINVAL);
    assert(get_v6only(sockfd) == 0);
    assert(close(sockfd) == 0);
    assert(close(listener) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests the default of IPV6_V6ONLY, and how dual-stack and IPv6-only sockets meet IPv4 peers
// through IPv4-mapped addresses, unless the host does not support IPv6.
void test_ipv6_dual_stack(struct in_addr sin_addr)
{
    fprintf(stderr, "testing IPv6 dual-stack sockets ... ");

    int probe = socket(AF_INET6, SOCK_STREAM, 0);
    if (probe < 0) {
        assert(errno == EAFNOSUPPORT);
        errno = 0;
        fprintf(stderr, "skipped (the host does not support IPv6)\n");
        return;
    }
    assert(close(probe) == 0);

    test_default();
    test_dual_stack_stream(sin_addr);
    test_dual_stack_dgram(sin_addr);
    test_v6only(sin_addr);

    fprintf(stderr, "passed\n");
}
