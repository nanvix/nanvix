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
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Byte that fills the buffers of the tests, to tell the bytes that a call writes.
#define CANARY 0xa5

// Size of a buffer that is larger than an IPv6 address.
#define BUFFER_SIZE (sizeof(struct sockaddr_in6) + 4)

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the IPv6 loopback address (::1) with the port `port`, in network byte order.
static struct sockaddr_in6 loopback6(in_port_t port)
{
    struct sockaddr_in6 addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin6_len = sizeof(addr);
    addr.sin6_family = AF_INET6;
    addr.sin6_port = port;
    addr.sin6_addr.s6_addr[15] = 1;
    return (addr);
}

// Returns whether the host has an IPv6 loopback address that the guest can bind to.
static int has_ipv6_loopback(void)
{
    int sockfd = socket(AF_INET6, SOCK_DGRAM, 0);
    if (sockfd < 0) {
        assert(errno == EAFNOSUPPORT);
        errno = 0;
        return (0);
    }
    struct sockaddr_in6 addr = loopback6(0);
    int ret = bind(sockfd, (const struct sockaddr *)&addr, sizeof(addr));
    int error = errno;
    assert(close(sockfd) == 0);
    if (ret != 0) {
        assert(error == EADDRNOTAVAIL);
        errno = 0;
        return (0);
    }
    return (1);
}

// Asserts that `addr` is a complete IPv6 address of the loopback address, with a port.
static void assert_loopback6(const struct sockaddr_in6 *addr)
{
    const struct sockaddr_in6 loopback = loopback6(0);
    assert(addr->sin6_len == sizeof(*addr));
    assert(addr->sin6_family == AF_INET6);
    assert(addr->sin6_port != 0);
    assert(memcmp(&addr->sin6_addr, &loopback.sin6_addr, sizeof(loopback.sin6_addr)) == 0);
}

// Asserts that the IPv6 addresses `a` and `b` are the same, in every field.
static void assert_same6(const struct sockaddr_in6 *a, const struct sockaddr_in6 *b)
{
    assert(a->sin6_len == b->sin6_len);
    assert(a->sin6_family == b->sin6_family);
    assert(a->sin6_port == b->sin6_port);
    assert(a->sin6_flowinfo == b->sin6_flowinfo);
    assert(memcmp(&a->sin6_addr, &b->sin6_addr, sizeof(a->sin6_addr)) == 0);
    assert(a->sin6_scope_id == b->sin6_scope_id);
}

// Asserts that the bytes of `buffer` from `start` on are the canary, which no call wrote.
static void assert_canary(const unsigned char *buffer, size_t start, size_t size)
{
    for (size_t i = start; i < size; i++) {
        assert(buffer[i] == CANARY);
    }
}

// Returns the address of the socket `sockfd`, which getsockname() reports as a complete IPv6
// address of the loopback address.
static struct sockaddr_in6 get_name6(int sockfd)
{
    struct sockaddr_in6 addr;
    memset(&addr, CANARY, sizeof(addr));
    socklen_t len = sizeof(addr);
    assert(getsockname(sockfd, (struct sockaddr *)&addr, &len) == 0);
    assert(len == sizeof(addr));
    assert_loopback6(&addr);
    return (addr);
}

// Creates a socket of `type` bound to an ephemeral port of the IPv6 loopback address, and reports
// its address in `name`.
static int new_bound_socket6(int type, struct sockaddr_in6 *name)
{
    int sockfd = socket(AF_INET6, type, 0);
    assert(sockfd >= 0);
    struct sockaddr_in6 addr = loopback6(0);
    assert(bind(sockfd, (const struct sockaddr *)&addr, sizeof(addr)) == 0);
    *name = get_name6(sockfd);
    return (sockfd);
}

// Connects a new client to the listening socket `listener`, whose address is `server`, accepts the
// connection, and reports the address of the client in `client_name`. Returns the client, and the
// accepted socket in `accepted`.
static int connect6(int listener,
                    const struct sockaddr_in6 *server,
                    int *accepted,
                    struct sockaddr_in6 *client_name)
{
    int client = socket(AF_INET6, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect(client, (const struct sockaddr *)server, sizeof(*server)) == 0);
    *client_name = get_name6(client);
    *accepted = accept(listener, NULL, NULL);
    assert(*accepted >= 0);
    return (client);
}

// Sends `message` on the connected socket `from`, and receives it whole on `to`.
static void transfer(int from, int to, const char *message)
{
    const size_t len = strlen(message);
    char buffer[32];
    assert(len <= sizeof(buffer));
    memset(buffer, 0, sizeof(buffer));
    assert(send(from, message, len, 0) == (ssize_t)len);
    assert(recv(to, buffer, len, MSG_WAITALL) == (ssize_t)len);
    assert(memcmp(buffer, message, len) == 0);
}

// Tests that a TCP connection over the IPv6 loopback address carries data both ways, and that
// accept(), getsockname(), and getpeername() return the complete addresses of its sockets.
static void test_inet6_stream(void)
{
    struct sockaddr_in6 server;
    int listener = new_bound_socket6(SOCK_STREAM, &server);
    assert(listen(listener, 1) == 0);

    int client = socket(AF_INET6, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect(client, (const struct sockaddr *)&server, sizeof(server)) == 0);
    struct sockaddr_in6 client_name = get_name6(client);

    // The accepted socket is connected to the client.
    struct sockaddr_in6 peer;
    memset(&peer, CANARY, sizeof(peer));
    socklen_t len = sizeof(peer);
    int accepted = accept(listener, (struct sockaddr *)&peer, &len);
    assert(accepted >= 0);
    assert(len == sizeof(peer));
    assert_same6(&peer, &client_name);
    memset(&peer, CANARY, sizeof(peer));
    len = sizeof(peer);
    assert(getpeername(accepted, (struct sockaddr *)&peer, &len) == 0);
    assert(len == sizeof(peer));
    assert_same6(&peer, &client_name);
    struct sockaddr_in6 accepted_name = get_name6(accepted);
    assert(accepted_name.sin6_port == server.sin6_port);

    // The client is connected to the server.
    memset(&peer, CANARY, sizeof(peer));
    len = sizeof(peer);
    assert(getpeername(client, (struct sockaddr *)&peer, &len) == 0);
    assert(len == sizeof(peer));
    assert_same6(&peer, &accepted_name);

    // Data flows both ways.
    transfer(client, accepted, "hello, server");
    transfer(accepted, client, "hello, client");

    assert(close(accepted) == 0);
    assert(close(client) == 0);
    assert(close(listener) == 0);
}

// Tests that datagrams over the IPv6 loopback address report the complete address of their source,
// with sendto() and recvfrom(), and with sendmsg() and recvmsg(), into a buffer that can hold any
// address, past which the address leaves the buffer unchanged.
static void test_inet6_dgram(void)
{
    struct sockaddr_in6 a_name;
    struct sockaddr_in6 b_name;
    int a = new_bound_socket6(SOCK_DGRAM, &a_name);
    int b = new_bound_socket6(SOCK_DGRAM, &b_name);
    char buffer[16];

    // A sends to B with sendto(), and B receives with recvfrom().
    assert(sendto(a, "ping", 4, 0, (const struct sockaddr *)&b_name, sizeof(b_name)) == 4);
    struct sockaddr_storage source;
    memset(&source, CANARY, sizeof(source));
    socklen_t source_len = sizeof(source);
    memset(buffer, 0, sizeof(buffer));
    assert(recvfrom(b, buffer, sizeof(buffer), 0, (struct sockaddr *)&source, &source_len) == 4);
    assert(memcmp(buffer, "ping", 4) == 0);
    assert(source_len == sizeof(struct sockaddr_in6));
    assert_same6((const struct sockaddr_in6 *)&source, &a_name);
    assert_canary((const unsigned char *)&source, sizeof(struct sockaddr_in6), sizeof(source));

    // B replies to A with sendmsg(), and A receives with recvmsg().
    struct iovec send_iov = {.iov_base = (void *)"pong", .iov_len = 4};
    struct msghdr send_msg;
    memset(&send_msg, 0, sizeof(send_msg));
    send_msg.msg_name = &source;
    send_msg.msg_namelen = source_len;
    send_msg.msg_iov = &send_iov;
    send_msg.msg_iovlen = 1;
    assert(sendmsg(b, &send_msg, 0) == 4);
    struct iovec recv_iov = {.iov_base = buffer, .iov_len = sizeof(buffer)};
    struct msghdr recv_msg;
    memset(&recv_msg, 0, sizeof(recv_msg));
    memset(&source, CANARY, sizeof(source));
    recv_msg.msg_name = &source;
    recv_msg.msg_namelen = sizeof(source);
    recv_msg.msg_iov = &recv_iov;
    recv_msg.msg_iovlen = 1;
    memset(buffer, 0, sizeof(buffer));
    assert(recvmsg(a, &recv_msg, 0) == 4);
    assert(memcmp(buffer, "pong", 4) == 0);
    assert(recv_msg.msg_namelen == sizeof(struct sockaddr_in6));
    assert_same6((const struct sockaddr_in6 *)&source, &b_name);
    assert_canary((const unsigned char *)&source, sizeof(struct sockaddr_in6), sizeof(source));

    assert(close(a) == 0);
    assert(close(b) == 0);
}

// Tests that the calls that return an IPv6 address truncate it to the size of the buffer of the
// caller, past which they leave the buffer unchanged, and report the complete length of the
// address, for buffers that cannot hold it.
static void test_inet6_truncation(void)
{
    struct sockaddr_in6 server;
    int listener = new_bound_socket6(SOCK_STREAM, &server);
    assert(listen(listener, 2) == 0);
    struct sockaddr_in6 a_name;
    struct sockaddr_in6 b_name;
    int a = new_bound_socket6(SOCK_DGRAM, &a_name);
    int b = new_bound_socket6(SOCK_DGRAM, &b_name);
    unsigned char buffer[BUFFER_SIZE];
    const socklen_t sizes[] = {0, 1, sizeof(struct sockaddr), sizeof(struct sockaddr_in6) - 1};

    int accepted = -1;
    struct sockaddr_in6 client_name;
    int client = connect6(listener, &server, &accepted, &client_name);
    for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
        socklen_t len = sizes[i];
        memset(buffer, CANARY, sizeof(buffer));
        assert(getsockname(listener, (struct sockaddr *)buffer, &len) == 0);
        assert(len == sizeof(struct sockaddr_in6));
        assert(memcmp(buffer, &server, sizes[i]) == 0);
        assert_canary(buffer, sizes[i], sizeof(buffer));

        len = sizes[i];
        memset(buffer, CANARY, sizeof(buffer));
        assert(getpeername(client, (struct sockaddr *)buffer, &len) == 0);
        assert(len == sizeof(struct sockaddr_in6));
        assert(memcmp(buffer, &server, sizes[i]) == 0);
        assert_canary(buffer, sizes[i], sizeof(buffer));

        len = sizes[i];
        memset(buffer, CANARY, sizeof(buffer));
        assert(sendto(a, "x", 1, 0, (const struct sockaddr *)&b_name, sizeof(b_name)) == 1);
        char byte = 0;
        assert(recvfrom(b, &byte, 1, 0, (struct sockaddr *)buffer, &len) == 1);
        assert(byte == 'x');
        assert(len == sizeof(struct sockaddr_in6));
        assert(memcmp(buffer, &a_name, sizes[i]) == 0);
        assert_canary(buffer, sizes[i], sizeof(buffer));

        memset(buffer, CANARY, sizeof(buffer));
        assert(sendto(a, "y", 1, 0, (const struct sockaddr *)&b_name, sizeof(b_name)) == 1);
        struct iovec iov = {.iov_base = &byte, .iov_len = 1};
        struct msghdr msg;
        memset(&msg, 0, sizeof(msg));
        msg.msg_name = buffer;
        msg.msg_namelen = sizes[i];
        msg.msg_iov = &iov;
        msg.msg_iovlen = 1;
        assert(recvmsg(b, &msg, 0) == 1);
        assert(byte == 'y');
        assert(msg.msg_namelen == sizeof(struct sockaddr_in6));
        assert(memcmp(buffer, &a_name, sizes[i]) == 0);
        assert_canary(buffer, sizes[i], sizeof(buffer));
    }
    assert(close(accepted) == 0);
    assert(close(client) == 0);

    // accept() truncates the address of the peer as well, into a generic socket address.
    client = socket(AF_INET6, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect(client, (const struct sockaddr *)&server, sizeof(server)) == 0);
    client_name = get_name6(client);
    socklen_t len = sizeof(struct sockaddr);
    memset(buffer, CANARY, sizeof(buffer));
    accepted = accept(listener, (struct sockaddr *)buffer, &len);
    assert(accepted >= 0);
    assert(len == sizeof(struct sockaddr_in6));
    assert(memcmp(buffer, &client_name, sizeof(struct sockaddr)) == 0);
    assert_canary(buffer, sizeof(struct sockaddr), sizeof(buffer));

    assert(close(accepted) == 0);
    assert(close(client) == 0);
    assert(close(a) == 0);
    assert(close(b) == 0);
    assert(close(listener) == 0);
}

// Tests that accept() and accept4() with an address but no length fail with EINVAL before they
// accept a connection, which leaves the address unchanged and the connection queued.
static void test_inet6_accept_without_length(void)
{
    struct sockaddr_in6 server;
    int listener = new_bound_socket6(SOCK_STREAM, &server);
    assert(listen(listener, 1) == 0);
    int client = socket(AF_INET6, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect(client, (const struct sockaddr *)&server, sizeof(server)) == 0);
    struct sockaddr_in6 client_name = get_name6(client);

    unsigned char buffer[BUFFER_SIZE];
    memset(buffer, CANARY, sizeof(buffer));
    errno = 0;
    assert(accept(listener, (struct sockaddr *)buffer, NULL) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(accept4(listener, (struct sockaddr *)buffer, NULL, SOCK_CLOEXEC) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert_canary(buffer, 0, sizeof(buffer));

    socklen_t len = sizeof(buffer);
    int accepted = accept(listener, (struct sockaddr *)buffer, &len);
    assert(accepted >= 0);
    assert(len == sizeof(struct sockaddr_in6));
    assert(memcmp(buffer, &client_name, sizeof(client_name)) == 0);
    assert_canary(buffer, sizeof(struct sockaddr_in6), sizeof(buffer));
    transfer(client, accepted, "queued");

    assert(close(accepted) == 0);
    assert(close(client) == 0);
    assert(close(listener) == 0);
}

// Tests that bind(), connect(), and sendto() fail with EINVAL on an IPv6 address too short for the
// members that they read, ignore its length member, and take one without its scope identifier, of
// the size that RFC 2133 defined, or one in a buffer that can hold any address.
static void test_inet6_address_lengths(void)
{
    int sockfd = socket(AF_INET6, SOCK_DGRAM, 0);
    assert(sockfd >= 0);
    struct sockaddr_in6 addr = loopback6(0);
    addr.sin6_len = 0xff;
    const socklen_t short_len = offsetof(struct sockaddr_in6, sin6_scope_id) - 1;

    errno = 0;
    assert(bind(sockfd, (const struct sockaddr *)&addr, short_len) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(connect(sockfd, (const struct sockaddr *)&addr, short_len) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(sendto(sockfd, "x", 1, 0, (const struct sockaddr *)&addr, short_len) == -1);
    assert(errno == EINVAL);
    errno = 0;

    assert(bind(sockfd, (const struct sockaddr *)&addr, short_len + 1) == 0);
    struct sockaddr_in6 name = get_name6(sockfd);
    struct sockaddr_storage storage;
    memset(&storage, 0, sizeof(storage));
    memcpy(&storage, &name, sizeof(name));
    assert(connect(sockfd, (const struct sockaddr *)&storage, sizeof(storage)) == 0);
    assert(send(sockfd, "z", 1, 0) == 1);
    char byte = 0;
    assert(recv(sockfd, &byte, 1, 0) == 1);
    assert(byte == 'z');

    assert(close(sockfd) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests IPv6 sockets over the IPv6 loopback address, unless the host has none.
void test_inet6_sockets(void)
{
    fprintf(stderr, "testing IPv6 sockets ... ");

    if (!has_ipv6_loopback()) {
        fprintf(stderr, "skipped (the host has no IPv6 loopback address)\n");
        return;
    }

    test_inet6_stream();
    test_inet6_dgram();
    test_inet6_truncation();
    test_inet6_accept_without_length();
    test_inet6_address_lengths();

    fprintf(stderr, "passed\n");
}
