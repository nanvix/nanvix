/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size that the tests set the buffers of a socket to.
#define BUFFER_SIZE 16384

// Size that the host reports for a buffer of BUFFER_SIZE bytes: Linux doubles it.
#ifdef NANVIX_HOST_WINDOWS
#define REPORTED_BUFFER_SIZE BUFFER_SIZE
#else
#define REPORTED_BUFFER_SIZE (2 * BUFFER_SIZE)
#endif

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the value of the integer option `name` at `level` of the socket `sockfd`.
static int get_int(int sockfd, int level, int name)
{
    int value = -1;
    socklen_t len = sizeof(value);
    assert(getsockopt(sockfd, level, name, &value, &len) == 0);
    assert(len == sizeof(value));
    return (value);
}

// Sets the integer option `name` at `level` of the socket `sockfd` to `value`.
static void set_int(int sockfd, int level, int name, int value)
{
    assert(setsockopt(sockfd, level, name, &value, sizeof(value)) == 0);
}

// Asserts that a call failed with `error`.
static void assert_fails(int result, int error)
{
    assert(result == -1);
    assert(errno == error);
    errno = 0;
}

// Tests that the options of a socket report what was set, with flags turned into 0 or 1, and that
// the read-only ones report the type and the pending error of the socket.
static void test_values(void)
{
    int tcp = socket(AF_INET, SOCK_STREAM, 0);
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    assert(tcp >= 0 && udp >= 0);

    assert(get_int(tcp, SOL_SOCKET, SO_TYPE) == SOCK_STREAM);
    assert(get_int(udp, SOL_SOCKET, SO_TYPE) == SOCK_DGRAM);
    assert(get_int(tcp, SOL_SOCKET, SO_ERROR) == 0);

    const struct {
        int sockfd;
        int level;
        int name;
    } flags[] = {
        {tcp, SOL_SOCKET, SO_KEEPALIVE},
        {tcp, SOL_SOCKET, SO_REUSEADDR},
        {tcp, IPPROTO_TCP, TCP_NODELAY},
        {udp, SOL_SOCKET, SO_BROADCAST},
    };
    for (size_t i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        assert(get_int(flags[i].sockfd, flags[i].level, flags[i].name) == 0);
        set_int(flags[i].sockfd, flags[i].level, flags[i].name, 7);
        assert(get_int(flags[i].sockfd, flags[i].level, flags[i].name) == 1);
        set_int(flags[i].sockfd, flags[i].level, flags[i].name, 0);
        assert(get_int(flags[i].sockfd, flags[i].level, flags[i].name) == 0);
    }

    set_int(tcp, SOL_SOCKET, SO_RCVBUF, BUFFER_SIZE);
    assert(get_int(tcp, SOL_SOCKET, SO_RCVBUF) == REPORTED_BUFFER_SIZE);
    set_int(tcp, SOL_SOCKET, SO_SNDBUF, BUFFER_SIZE);
    assert(get_int(tcp, SOL_SOCKET, SO_SNDBUF) == REPORTED_BUFFER_SIZE);

    // A value larger than the buffer is silently truncated.
    struct linger linger = {.l_onoff = 1, .l_linger = 30};
    assert(setsockopt(tcp, SOL_SOCKET, SO_LINGER, &linger, sizeof(linger)) == 0);
    memset(&linger, 0, sizeof(linger));
    socklen_t len = sizeof(linger);
    assert(getsockopt(tcp, SOL_SOCKET, SO_LINGER, &linger, &len) == 0);
    assert(len == sizeof(linger) && linger.l_onoff == 1 && linger.l_linger == 30);
    int onoff = 0;
    len = sizeof(onoff);
    assert(getsockopt(tcp, SOL_SOCKET, SO_LINGER, &onoff, &len) == 0);
    assert(len == sizeof(onoff) && onoff == 1);
    len = 0;
    assert(getsockopt(tcp, SOL_SOCKET, SO_LINGER, NULL, &len) == 0 && len == 0);

    // An IPv6 socket can be restricted to IPv6 or not, if the host supports IPv6.
    int ipv6 = socket(AF_INET6, SOCK_STREAM, 0);
    if (ipv6 >= 0) {
        set_int(ipv6, IPPROTO_IPV6, IPV6_V6ONLY, 1);
        assert(get_int(ipv6, IPPROTO_IPV6, IPV6_V6ONLY) == 1);
        set_int(ipv6, IPPROTO_IPV6, IPV6_V6ONLY, 0);
        assert(get_int(ipv6, IPPROTO_IPV6, IPV6_V6ONLY) == 0);
        assert(close(ipv6) == 0);
    } else {
        assert(errno == EAFNOSUPPORT);
        errno = 0;
    }

    assert(close(tcp) == 0);
    assert(close(udp) == 0);
}

// Tests that unsupported options, options that do not apply to a socket, read-only options,
// invalid values and buffers, descriptors that are not sockets, and descriptors that are not open
// fail.
static void test_failures(void)
{
    int tcp = socket(AF_INET, SOCK_STREAM, 0);
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    assert(tcp >= 0 && udp >= 0);
    int value = 1;
    socklen_t len = sizeof(value);

    const struct {
        int sockfd;
        int level;
        int name;
    } unavailable[] = {
        {tcp, SOL_SOCKET, SO_RCVTIMEO},
        {tcp, SOL_SOCKET, SO_SNDTIMEO},
        {tcp, IPPROTO_TCP, SO_KEEPALIVE},
        {udp, IPPROTO_TCP, TCP_NODELAY},
        {tcp, IPPROTO_IPV6, IPV6_V6ONLY},
    };
    errno = 0;
    for (size_t i = 0; i < sizeof(unavailable) / sizeof(unavailable[0]); i++) {
        const int sockfd = unavailable[i].sockfd;
        const int level = unavailable[i].level;
        const int name = unavailable[i].name;
        assert_fails(getsockopt(sockfd, level, name, &value, &len), ENOPROTOOPT);
        assert_fails(setsockopt(sockfd, level, name, &value, sizeof(value)), ENOPROTOOPT);
    }
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_TYPE, &value, sizeof(value)), ENOPROTOOPT);
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_ERROR, &value, sizeof(value)), ENOPROTOOPT);

    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_KEEPALIVE, &value, sizeof(value) - 1), EINVAL);
    struct linger linger = {.l_onoff = 1, .l_linger = 0};
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_LINGER, &linger, sizeof(int)), EINVAL);
    linger.l_linger = -1;
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_LINGER, &linger, sizeof(linger)), EINVAL);
    value = -1;
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_RCVBUF, &value, sizeof(value)), EINVAL);
    assert_fails(setsockopt(tcp, SOL_SOCKET, SO_KEEPALIVE, NULL, sizeof(value)), EFAULT);
    assert_fails(getsockopt(tcp, SOL_SOCKET, SO_TYPE, NULL, &len), EFAULT);
    assert_fails(getsockopt(tcp, SOL_SOCKET, SO_TYPE, &value, NULL), EFAULT);
    assert_fails(setsockopt(STDOUT_FILENO, SOL_SOCKET, SO_KEEPALIVE, &value, len), ENOTSOCK);

    assert(close(tcp) == 0);
    assert(close(udp) == 0);

    // A descriptor that is not open fails with EBADF, even if it named a socket before.
    const int invalid[] = {-1, tcp};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        assert_fails(getsockopt(invalid[i], SOL_SOCKET, SO_TYPE, &value, &len), EBADF);
        assert_fails(setsockopt(invalid[i], SOL_SOCKET, SO_KEEPALIVE, &value, len), EBADF);
    }
}

// Tests that an accepted socket starts with the options of its listening socket, and that turning
// linger on with a zero timeout makes its close abortive, which resets the connection, while a
// nonzero timeout keeps it graceful.
static void test_linger(struct in_addr sin_addr)
{
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    assert(listener >= 0);
    struct sockaddr_in addr = {
        .sin_len = sizeof(addr),
        .sin_family = AF_INET,
        .sin_port = htons(0),
        .sin_addr = sin_addr,
    };
    assert(bind(listener, (const struct sockaddr *)&addr, sizeof(addr)) == 0);
    socklen_t addrlen = sizeof(addr);
    assert(getsockname(listener, (struct sockaddr *)&addr, &addrlen) == 0);
    assert(listen(listener, 1) == 0);
    set_int(listener, SOL_SOCKET, SO_KEEPALIVE, 1);
    struct linger linger = {.l_onoff = 1, .l_linger = 0};
    assert(setsockopt(listener, SOL_SOCKET, SO_LINGER, &linger, sizeof(linger)) == 0);

    for (int abortive = 1; abortive >= 0; abortive--) {
        int client = socket(AF_INET, SOCK_STREAM, 0);
        assert(client >= 0);
        assert(connect(client, (const struct sockaddr *)&addr, sizeof(addr)) == 0);
        int accepted = accept(listener, NULL, NULL);
        assert(accepted >= 0);
        assert(get_int(accepted, SOL_SOCKET, SO_KEEPALIVE) == 1);
        memset(&linger, 0, sizeof(linger));
        socklen_t len = sizeof(linger);
        assert(getsockopt(accepted, SOL_SOCKET, SO_LINGER, &linger, &len) == 0);
        assert(linger.l_onoff == 1 && linger.l_linger == 0);
        if (!abortive) {
            linger.l_linger = 5;
            assert(setsockopt(accepted, SOL_SOCKET, SO_LINGER, &linger, sizeof(linger)) == 0);
        }
        assert(close(accepted) == 0);

        char byte = 0;
        errno = 0;
        const ssize_t received = recv(client, &byte, sizeof(byte), 0);
        if (abortive) {
            assert_fails((int)received, ECONNRESET);
        } else {
            assert(received == 0);
        }
        assert(close(client) == 0);
    }
    assert(close(listener) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests getsockopt() and setsockopt().
void test_socket_options(struct in_addr sin_addr)
{
    fprintf(stderr, "testing socket options ... ");

    test_values();
    test_failures();
    test_linger(sin_addr);

    fprintf(stderr, "passed\n");
}
