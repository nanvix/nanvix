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
#include <pthread.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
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

// Timeout that the tests set with SO_RCVTIMEO and SO_SNDTIMEO, in microseconds.
#define TIMEOUT_US 200000

// Size of the chunks that the timeout tests send and receive, a page, which a send sends whole.
#define CHUNK_SIZE 4096

// Number of bytes that trickle into a receive, one every half a timeout.
#define TRICKLES 10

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

// Starts timing a call at `start`.
static void start_timing(struct timespec *start)
{
    assert(clock_gettime(CLOCK_MONOTONIC, start) == 0);
}

// Asserts that a call that started at `start` waited, at least about TIMEOUT_US: the clock of the
// guest may tick less often than the host waits.
static void assert_waited(const struct timespec *start)
{
    struct timespec now;
    assert(clock_gettime(CLOCK_MONOTONIC, &now) == 0);
    const long long elapsed_us =
        (now.tv_sec - start->tv_sec) * 1000000LL + (now.tv_nsec - start->tv_nsec) / 1000;
    assert(elapsed_us >= TIMEOUT_US / 2);
}

// Sets the timeout `name` of the socket `sockfd` to `microseconds`.
static void set_timeout(int sockfd, int name, long microseconds)
{
    const struct timeval timeout = {.tv_sec = 0, .tv_usec = microseconds};
    assert(setsockopt(sockfd, SOL_SOCKET, name, &timeout, sizeof(timeout)) == 0);
}

// Sends TRICKLES bytes on the socket that `arg` points to, one every half a timeout.
static void *send_trickle(void *arg)
{
    const int sockfd = *(const int *)arg;
    const struct timespec delay = {.tv_sec = 0, .tv_nsec = TIMEOUT_US / 2 * 1000L};
    for (int i = 0; i < TRICKLES; i++) {
        assert(nanosleep(&delay, NULL) == 0);
        assert(send(sockfd, "t", 1, 0) == 1);
    }
    return NULL;
}

// Tests that the timeouts report what was set, that invalid ones fail with EINVAL, and that they end
// the waits of accept(), of the receives, and of the sends, which then fail with EAGAIN, or return
// the bytes that they moved, without losing any, and that the waits of a receive share its timeout.
static void test_timeouts(struct in_addr sin_addr)
{
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    assert(listener >= 0);
    struct timeval timeout = {.tv_sec = 1, .tv_usec = 500000};
    assert(setsockopt(listener, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout)) == 0);
    memset(&timeout, 0, sizeof(timeout));
    socklen_t len = sizeof(timeout);
    assert(getsockopt(listener, SOL_SOCKET, SO_SNDTIMEO, &timeout, &len) == 0);
    assert(len == sizeof(timeout) && timeout.tv_sec == 1 && timeout.tv_usec == 500000);
    const struct timeval invalid[] = {{.tv_sec = -1}, {.tv_usec = -1}, {.tv_usec = 1000000}};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        const int result = setsockopt(listener, SOL_SOCKET, SO_RCVTIMEO, &invalid[i], len);
        assert_fails(result, EINVAL);
    }
    assert_fails(setsockopt(listener, SOL_SOCKET, SO_RCVTIMEO, &timeout, len - 1), EINVAL);
    assert(getsockopt(listener, SOL_SOCKET, SO_RCVTIMEO, &timeout, &len) == 0);
    assert(timeout.tv_sec == 0 && timeout.tv_usec == 0);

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
    set_timeout(listener, SO_RCVTIMEO, TIMEOUT_US);
    struct timespec start;
    start_timing(&start);
    assert_fails(accept(listener, NULL, NULL), EAGAIN);
    assert_waited(&start);

    // An accepted socket inherits the receive timeout, which ends a receive that gets no data, and a
    // receive with MSG_WAITALL that got some, which returns them.
    int client = socket(AF_INET, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect(client, (const struct sockaddr *)&addr, sizeof(addr)) == 0);
    int accepted = accept(listener, NULL, NULL);
    assert(accepted >= 0);
    char buffer[2] = {0};
    start_timing(&start);
    assert_fails((int)recv(accepted, buffer, sizeof(buffer), 0), EAGAIN);
    assert_waited(&start);
    assert(send(client, "a", 1, 0) == 1);
    start_timing(&start);
    assert(recv(accepted, buffer, sizeof(buffer), MSG_WAITALL) == 1 && buffer[0] == 'a');
    assert_waited(&start);
    assert(send(client, "b", 1, 0) == 1);
    assert(recv(accepted, buffer, sizeof(buffer), 0) == 1 && buffer[0] == 'b');

    // The waits of a receive share its timeout, so bytes that trickle in before each wait times out
    // do not keep a receive with MSG_WAITALL waiting: it returns those that it got, and the next
    // receive gets the rest.
    pthread_t sender;
    assert(pthread_create(&sender, NULL, send_trickle, &client) == 0);
    char trickled[TRICKLES] = {0};
    const ssize_t got = recv(accepted, trickled, sizeof(trickled), MSG_WAITALL);
    assert(got > 0 && got < TRICKLES);
    assert(pthread_join(sender, NULL) == 0);
    const size_t rest = sizeof(trickled) - (size_t)got;
    assert(recv(accepted, trickled + got, rest, MSG_WAITALL) == (ssize_t)rest);
    for (size_t i = 0; i < sizeof(trickled); i++) {
        assert(trickled[i] == 't');
    }

    // Sends go on until the buffers of the connection are full, and the next one times out. The
    // peer then receives exactly the bytes that the sends reported.
    set_timeout(client, SO_SNDTIMEO, TIMEOUT_US);
    static char chunk[CHUNK_SIZE];
    long long sent = 0;
    ssize_t count = 0;
    while ((count = send(client, chunk, sizeof(chunk), 0)) > 0) {
        sent += count;
    }
    assert_fails((int)count, EAGAIN);
    assert(sent > 0);
    assert(close(client) == 0);
    set_timeout(accepted, SO_RCVTIMEO, 0);
    long long received = 0;
    while ((count = recv(accepted, chunk, sizeof(chunk), 0)) > 0) {
        received += count;
    }
    assert(count == 0 && received == sent);
    assert(close(accepted) == 0);
    assert(close(listener) == 0);

    // A datagram socket times out too.
    int udp = socket(AF_INET, SOCK_DGRAM, 0);
    assert(udp >= 0);
    addr.sin_port = htons(0);
    assert(bind(udp, (const struct sockaddr *)&addr, sizeof(addr)) == 0);
    set_timeout(udp, SO_RCVTIMEO, TIMEOUT_US);
    start_timing(&start);
    assert_fails((int)recvfrom(udp, buffer, sizeof(buffer), 0, NULL, NULL), EAGAIN);
    assert_waited(&start);
    assert(close(udp) == 0);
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
    test_timeouts(sin_addr);

    fprintf(stderr, "passed\n");
}
