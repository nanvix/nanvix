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
#include <poll.h>
#include <pthread.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

struct delayed_datagram {
    int fd;
    struct sockaddr_in destination;
};

// Sends one datagram after poll() has begun waiting.
static void *send_delayed_datagram(void *arg)
{
    struct delayed_datagram *request = (struct delayed_datagram *)arg;
    const struct timespec delay = {
        .tv_sec = 0,
        .tv_nsec = 25 * 1000000,
    };
    assert(nanosleep(&delay, NULL) == 0);

    const char byte = 'x';
    assert(sendto(request->fd,
                  &byte,
                  1,
                  0,
                  (const struct sockaddr *)&request->destination,
                  sizeof(request->destination)) == 1);
    return NULL;
}

// Creates a datagram socket bound to an ephemeral port on the supplied address and reports the
// address that the system assigned to it.
static int new_bound_dgram_socket(struct in_addr addr, struct sockaddr_in *assigned)
{
    int sockfd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    assert(sockfd >= 0);

    struct sockaddr_in bindaddr = {
        .sin_len = sizeof(bindaddr),
        .sin_family = AF_INET,
        .sin_port = htons(0),
        .sin_addr = addr,
    };
    int ret = bind(sockfd, (const struct sockaddr *)&bindaddr, sizeof(bindaddr));
    assert(ret == 0);

    // Learn the address/port that the system assigned to the socket.
    socklen_t assigned_len = sizeof(*assigned);
    ret = getsockname(sockfd, (struct sockaddr *)assigned, &assigned_len);
    assert(ret == 0);
    assert(assigned_len == sizeof(*assigned));
    assert(assigned->sin_family == AF_INET);

    return sockfd;
}

// Tests socket read/write readiness around a loopback datagram.
static void test_inet_dgram_poll(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);
    struct pollfd pfd = {
        .fd = sockfd,
        .events = POLLIN | POLLOUT,
        .revents = 0,
    };

    assert(poll(&pfd, 1, 0) == 1);
    assert((pfd.revents & POLLOUT) != 0);
    assert((pfd.revents & POLLIN) == 0);

    struct delayed_datagram request = {
        .fd = sockfd,
        .destination = self,
    };
    pthread_t sender;
    assert(pthread_create(&sender, NULL, send_delayed_datagram, &request) == 0);

    pfd.events = POLLIN;
    pfd.revents = 0;
    assert(poll(&pfd, 1, 1000) == 1);
    assert(pfd.revents == POLLIN);
    assert(pthread_join(sender, NULL) == 0);

    char received;
    assert(recvfrom(sockfd, &received, 1, 0, NULL, NULL) == 1);
    assert(received == 'x');
    assert(close(sockfd) == 0);
}

// Tests datagram `sendto()`/`recvfrom()` with an explicit destination address. A datagram is sent
// to the socket's own address and received back, validating both the payload and the reported
// source address.
static void test_inet_dgram_sendto_recvfrom(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Send a datagram to our own address.
    const char message[] = "hello";
    const size_t message_len = sizeof(message) - 1;
    ssize_t sent =
        sendto(sockfd, message, message_len, 0, (const struct sockaddr *)&self, sizeof(self));
    assert(sent == (ssize_t)message_len);

    // Receive the datagram and capture the source address.
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    struct sockaddr_in source;
    memset(&source, 0, sizeof(source));
    socklen_t source_len = sizeof(source);
    ssize_t received =
        recvfrom(sockfd, buffer, sizeof(buffer), 0, (struct sockaddr *)&source, &source_len);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);

    // The reported source must match the socket's own address (loopback self-send).
    assert(source.sin_family == AF_INET);
    assert(source.sin_addr.s_addr == self.sin_addr.s_addr);
    assert(source.sin_port == self.sin_port);

    int ret = close(sockfd);
    assert(ret == 0);
}

// Tests datagram `sendto()`/`recvfrom()` with a NULL address on a connected socket. When no address
// is supplied, the calls must behave like `send()`/`recv()`.
static void test_inet_dgram_null_address(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Connect the datagram socket to its own address so a NULL destination is valid.
    int ret = connect(sockfd, (const struct sockaddr *)&self, sizeof(self));
    assert(ret == 0);

    // With a NULL address, `sendto()` behaves like `send()`.
    const char message[] = "world";
    const size_t message_len = sizeof(message) - 1;
    ssize_t sent = sendto(sockfd, message, message_len, 0, NULL, 0);
    assert(sent == (ssize_t)message_len);

    // With a NULL address, `recvfrom()` behaves like `recv()`.
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    ssize_t received = recvfrom(sockfd, buffer, sizeof(buffer), 0, NULL, NULL);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);

    ret = close(sockfd);
    assert(ret == 0);
}

// Tests `send()`/`recv()` on a connected datagram socket over loopback. A message is sent to the
// socket's own address and received back through the connected endpoint. This exercises the
// pull-based payload transfer used by `recv()`, which delivers the payload out-of-band directly
// into the user buffer rather than inline in the response message.
static void test_inet_dgram_send_recv(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Connect the datagram socket to its own address so `send()`/`recv()` operate on it.
    int ret = connect(sockfd, (const struct sockaddr *)&self, sizeof(self));
    assert(ret == 0);

    // Send a message through the connected socket.
    const char message[] = "recv-pull";
    const size_t message_len = sizeof(message) - 1;
    ssize_t sent = send(sockfd, message, message_len, 0);
    assert(sent == (ssize_t)message_len);

    // Receive the message back through the connected socket. The receive buffer is larger than the
    // payload, so `recv()` must report exactly the number of bytes delivered by the pull.
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    ssize_t received = recv(sockfd, buffer, sizeof(buffer), 0);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);

    ret = close(sockfd);
    assert(ret == 0);
}

// Tests that `recv()` can deliver a payload larger than a single page in one call. A multi-page
// datagram is sent with `sendto()` -- which transfers the whole datagram atomically through a
// single scatter/gather push -- to the socket's own address, then received back with one `recv()`.
// This exercises the multi-page scatter/gather pull that the raised `MAX_DATA_SIZE` enables: before
// the limit was lifted every transfer was capped at one page, so `recv()` could not return this
// many bytes in a single call.
static void test_inet_dgram_recv_large(struct in_addr sin_addr)
{
    // A three-page payload: comfortably above the old single-page limit, and well within both the
    // scatter/gather ceiling and the socket receive buffer.
    enum { ONE_PAGE = 4096, PAYLOAD_SIZE = 3 * ONE_PAGE };
    static unsigned char sndbuf[PAYLOAD_SIZE];
    static unsigned char rcvbuf[PAYLOAD_SIZE + ONE_PAGE];

    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Fill the payload with a position-dependent pattern so truncation or reordering is detectable.
    for (size_t i = 0; i < PAYLOAD_SIZE; i++) {
        sndbuf[i] = (unsigned char)((i * 31u + 7u) & 0xFFu);
    }

    // `sendto()` delivers the whole datagram in a single push, so the peer receives one
    // PAYLOAD_SIZE-byte datagram rather than page-sized fragments.
    ssize_t sent =
        sendto(sockfd, sndbuf, PAYLOAD_SIZE, 0, (const struct sockaddr *)&self, sizeof(self));
    assert(sent == (ssize_t)PAYLOAD_SIZE);

    // A single `recv()` must return the entire multi-page datagram. The receive buffer is larger
    // than the datagram, so the reported count reflects the bytes actually delivered by the pull.
    memset(rcvbuf, 0, sizeof(rcvbuf));
    ssize_t received = recv(sockfd, rcvbuf, sizeof(rcvbuf), 0);
    assert(received == (ssize_t)PAYLOAD_SIZE);
    assert(received > (ssize_t)ONE_PAGE);
    assert(memcmp(rcvbuf, sndbuf, PAYLOAD_SIZE) == 0);

    int ret = close(sockfd);
    assert(ret == 0);
}

// Tests scatter-gather `sendmsg()`/`recvmsg()` with an explicit destination address. A message
// split across multiple iovecs is sent to the socket's own address and received back into a
// different set of iovecs, validating payload reassembly and the reported source address.
static void test_inet_dgram_sendmsg_recvmsg(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Assemble the outgoing message from three separate buffers.
    const char part0[] = "hello, ";
    const char part1[] = "scatter-";
    const char part2[] = "gather";
    const size_t total_len = (sizeof(part0) - 1) + (sizeof(part1) - 1) + (sizeof(part2) - 1);
    struct iovec send_iov[3] = {
        {.iov_base = (void *)part0, .iov_len = sizeof(part0) - 1},
        {.iov_base = (void *)part1, .iov_len = sizeof(part1) - 1},
        {.iov_base = (void *)part2, .iov_len = sizeof(part2) - 1},
    };
    struct msghdr send_msg;
    memset(&send_msg, 0, sizeof(send_msg));
    send_msg.msg_name = &self;
    send_msg.msg_namelen = sizeof(self);
    send_msg.msg_iov = send_iov;
    send_msg.msg_iovlen = 3;

    ssize_t sent = sendmsg(sockfd, &send_msg, 0);
    assert(sent == (ssize_t)total_len);

    // Receive the datagram back, scattering it across two buffers and capturing the source address.
    char head[8];
    char tail[32];
    memset(head, 0, sizeof(head));
    memset(tail, 0, sizeof(tail));
    struct iovec recv_iov[2] = {
        {.iov_base = head, .iov_len = sizeof(head)},
        {.iov_base = tail, .iov_len = sizeof(tail)},
    };
    struct sockaddr_in source;
    memset(&source, 0, sizeof(source));
    struct msghdr recv_msg;
    memset(&recv_msg, 0, sizeof(recv_msg));
    recv_msg.msg_name = &source;
    recv_msg.msg_namelen = sizeof(source);
    recv_msg.msg_iov = recv_iov;
    recv_msg.msg_iovlen = 2;

    ssize_t received = recvmsg(sockfd, &recv_msg, 0);
    assert(received == (ssize_t)total_len);

    // Reassemble the payload from the scatter buffers and validate it.
    const char expected[] = "hello, scatter-gather";
    char assembled[64];
    memset(assembled, 0, sizeof(assembled));
    memcpy(assembled, head, sizeof(head));
    memcpy(assembled + sizeof(head), tail, total_len - sizeof(head));
    assert(memcmp(assembled, expected, total_len) == 0);

    // The message header must report the source address of the datagram (loopback self-send).
    assert(recv_msg.msg_namelen == sizeof(source));
    assert(source.sin_family == AF_INET);
    assert(source.sin_addr.s_addr == self.sin_addr.s_addr);
    assert(source.sin_port == self.sin_port);

    // No ancillary data was delivered.
    assert(recv_msg.msg_controllen == 0);

    int ret = close(sockfd);
    assert(ret == 0);
}

// Tests scatter-gather `sendmsg()`/`recvmsg()` with a NULL address on a connected socket. When no
// address is supplied, the calls must behave like `send()`/`recv()` while still honoring the
// scatter-gather buffers.
static void test_inet_dgram_sendmsg_recvmsg_connected(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Connect the datagram socket to its own address so a NULL destination is valid.
    int ret = connect(sockfd, (const struct sockaddr *)&self, sizeof(self));
    assert(ret == 0);

    // With a NULL address, `sendmsg()` behaves like `send()`.
    const char part0[] = "msg-";
    const char part1[] = "connected";
    const size_t total_len = (sizeof(part0) - 1) + (sizeof(part1) - 1);
    struct iovec send_iov[2] = {
        {.iov_base = (void *)part0, .iov_len = sizeof(part0) - 1},
        {.iov_base = (void *)part1, .iov_len = sizeof(part1) - 1},
    };
    struct msghdr send_msg;
    memset(&send_msg, 0, sizeof(send_msg));
    send_msg.msg_iov = send_iov;
    send_msg.msg_iovlen = 2;

    ssize_t sent = sendmsg(sockfd, &send_msg, 0);
    assert(sent == (ssize_t)total_len);

    // With a NULL address, `recvmsg()` behaves like `recv()`.
    char buffer[32];
    memset(buffer, 0, sizeof(buffer));
    struct iovec recv_iov[1] = {
        {.iov_base = buffer, .iov_len = sizeof(buffer)},
    };
    struct msghdr recv_msg;
    memset(&recv_msg, 0, sizeof(recv_msg));
    recv_msg.msg_iov = recv_iov;
    recv_msg.msg_iovlen = 1;

    ssize_t received = recvmsg(sockfd, &recv_msg, 0);
    assert(received == (ssize_t)total_len);
    assert(memcmp(buffer, "msg-connected", total_len) == 0);

    ret = close(sockfd);
    assert(ret == 0);
}

// Tests that `sendmsg()` does not silently ignore ancillary data. Control messages are not
// supported yet, so a caller that provides a control buffer must receive an explicit error.
static void test_inet_dgram_sendmsg_control_unsupported(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    const char message[] = "control";
    struct iovec send_iov[1] = {
        {.iov_base = (void *)message, .iov_len = sizeof(message) - 1},
    };
    char control[sizeof(int)];
    struct msghdr send_msg;
    memset(&send_msg, 0, sizeof(send_msg));
    send_msg.msg_name = &self;
    send_msg.msg_namelen = sizeof(self);
    send_msg.msg_iov = send_iov;
    send_msg.msg_iovlen = 1;
    send_msg.msg_control = control;
    send_msg.msg_controllen = sizeof(control);

    errno = 0;
    ssize_t sent = sendmsg(sockfd, &send_msg, 0);
    assert(sent == -1);
    assert(errno == EOPNOTSUPP);

    int ret = close(sockfd);
    assert(ret == 0);
}

// Fills `addr` with garbage, as uninitialized memory may hold, and then sets only the members that
// the socket calls read: the family, the port, and the address.
static void init_garbage_inet_address(struct sockaddr_in *addr, in_port_t port, struct in_addr in)
{
    memset(addr, 0xff, sizeof(*addr));
    addr->sin_family = AF_INET;
    addr->sin_port = port;
    addr->sin_addr = in;
}

// Tests that `bind()`, `sendto()`, and `connect()` ignore the length and the padding of a socket
// address (`sin_len` and `sin_zero`), which C programs may leave uninitialized.
static void test_inet_dgram_address_padding(struct in_addr sin_addr)
{
    int sockfd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    assert(sockfd >= 0);

    // Bind the socket to an ephemeral port, and learn the address that the system assigned to it.
    struct sockaddr_in bindaddr;
    init_garbage_inet_address(&bindaddr, htons(0), sin_addr);
    int ret = bind(sockfd, (const struct sockaddr *)&bindaddr, sizeof(bindaddr));
    assert(ret == 0);
    struct sockaddr_in self;
    memset(&self, 0, sizeof(self));
    socklen_t self_len = sizeof(self);
    ret = getsockname(sockfd, (struct sockaddr *)&self, &self_len);
    assert(ret == 0);
    assert(self.sin_family == AF_INET);
    assert(self.sin_addr.s_addr == sin_addr.s_addr);

    // Send a datagram to the socket itself.
    struct sockaddr_in destination;
    init_garbage_inet_address(&destination, self.sin_port, self.sin_addr);
    const char message[] = "padding";
    const size_t message_len = sizeof(message) - 1;
    ssize_t sent = sendto(sockfd,
                          message,
                          message_len,
                          0,
                          (const struct sockaddr *)&destination,
                          sizeof(destination));
    assert(sent == (ssize_t)message_len);
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    ssize_t received = recv(sockfd, buffer, sizeof(buffer), 0);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);

    // Connect the socket to itself, and send a datagram through the connection.
    ret = connect(sockfd, (const struct sockaddr *)&destination, sizeof(destination));
    assert(ret == 0);
    sent = send(sockfd, message, message_len, 0);
    assert(sent == (ssize_t)message_len);
    memset(buffer, 0, sizeof(buffer));
    received = recv(sockfd, buffer, sizeof(buffer), 0);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);

    ret = close(sockfd);
    assert(ret == 0);
}

// Tests that `sendmsg()` ignores the flags of its message header (`msg_flags`) and the padding of
// its destination address, and that `recvmsg()` sets the flags of its message header, which C
// programs may leave uninitialized.
static void test_inet_dgram_msghdr_flags(struct in_addr sin_addr)
{
    struct sockaddr_in self;
    int sockfd = new_bound_dgram_socket(sin_addr, &self);

    // Send a datagram to the socket itself.
    struct sockaddr_in destination;
    init_garbage_inet_address(&destination, self.sin_port, self.sin_addr);
    const char message[] = "flags";
    const size_t message_len = sizeof(message) - 1;
    struct iovec send_iov = {.iov_base = (void *)message, .iov_len = message_len};
    struct msghdr send_msg;
    memset(&send_msg, 0xff, sizeof(send_msg));
    send_msg.msg_name = &destination;
    send_msg.msg_namelen = sizeof(destination);
    send_msg.msg_iov = &send_iov;
    send_msg.msg_iovlen = 1;
    send_msg.msg_control = NULL;
    send_msg.msg_controllen = 0;
    ssize_t sent = sendmsg(sockfd, &send_msg, 0);
    assert(sent == (ssize_t)message_len);

    // Receive the datagram and its source address.
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    struct iovec recv_iov = {.iov_base = buffer, .iov_len = sizeof(buffer)};
    struct sockaddr_in source;
    memset(&source, 0xff, sizeof(source));
    struct msghdr recv_msg;
    memset(&recv_msg, 0xff, sizeof(recv_msg));
    recv_msg.msg_name = &source;
    recv_msg.msg_namelen = sizeof(source);
    recv_msg.msg_iov = &recv_iov;
    recv_msg.msg_iovlen = 1;
    recv_msg.msg_control = NULL;
    recv_msg.msg_controllen = 0;
    ssize_t received = recvmsg(sockfd, &recv_msg, 0);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);
    assert(recv_msg.msg_flags == 0);
    assert(recv_msg.msg_namelen == sizeof(source));
    assert(source.sin_family == AF_INET);
    assert(source.sin_addr.s_addr == self.sin_addr.s_addr);
    assert(source.sin_port == self.sin_port);

    int ret = close(sockfd);
    assert(ret == 0);
}

// Tests that `bind()`, `getsockname()`, `sendto()`, and `recvfrom()` take and return an IPv4
// address in a `sockaddr_storage` that the caller passes with its full size, as portable programs
// do, and that they report the actual length of the addresses that they return.
static void test_inet_dgram_sockaddr_storage(struct in_addr sin_addr)
{
    int sockfd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    assert(sockfd >= 0);

    // Bind the socket to an ephemeral port.
    struct sockaddr_storage bindaddr;
    memset(&bindaddr, 0, sizeof(bindaddr));
    struct sockaddr_in *bindaddr_in = (struct sockaddr_in *)&bindaddr;
    bindaddr_in->sin_len = sizeof(*bindaddr_in);
    bindaddr_in->sin_family = AF_INET;
    bindaddr_in->sin_port = htons(0);
    bindaddr_in->sin_addr = sin_addr;
    int ret = bind(sockfd, (const struct sockaddr *)&bindaddr, sizeof(bindaddr));
    assert(ret == 0);

    // Learn the address that the system assigned to the socket.
    struct sockaddr_storage self;
    memset(&self, 0, sizeof(self));
    socklen_t self_len = sizeof(self);
    ret = getsockname(sockfd, (struct sockaddr *)&self, &self_len);
    assert(ret == 0);
    assert(self_len == sizeof(struct sockaddr_in));
    assert(self.ss_family == AF_INET);
    const struct sockaddr_in *self_in = (const struct sockaddr_in *)&self;
    assert(self_in->sin_addr.s_addr == sin_addr.s_addr);

    // Send a datagram to the socket itself, and receive it with its source address.
    const char message[] = "storage";
    const size_t message_len = sizeof(message) - 1;
    ssize_t sent =
        sendto(sockfd, message, message_len, 0, (const struct sockaddr *)&self, sizeof(self));
    assert(sent == (ssize_t)message_len);
    char buffer[16];
    memset(buffer, 0, sizeof(buffer));
    struct sockaddr_storage source;
    memset(&source, 0, sizeof(source));
    socklen_t source_len = sizeof(source);
    ssize_t received =
        recvfrom(sockfd, buffer, sizeof(buffer), 0, (struct sockaddr *)&source, &source_len);
    assert(received == (ssize_t)message_len);
    assert(memcmp(buffer, message, message_len) == 0);
    assert(source_len == sizeof(struct sockaddr_in));
    assert(source.ss_family == AF_INET);
    const struct sockaddr_in *source_in = (const struct sockaddr_in *)&source;
    assert(source_in->sin_addr.s_addr == self_in->sin_addr.s_addr);
    assert(source_in->sin_port == self_in->sin_port);

    ret = close(sockfd);
    assert(ret == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests operations in INET sockets.
void test_inet_sockets(in_port_t sin_port, struct in_addr sin_addr)
{
    // Test configuration.
    int domain = AF_INET;
    int type = SOCK_STREAM;
    int protocol = IPPROTO_TCP;

    struct sockaddr_in sockaddr = {
        .sin_len = sizeof(sockaddr),
        .sin_family = domain,
        .sin_port = sin_port,
        .sin_addr = sin_addr,
    };

    test_create_socket(domain, type, protocol);
    test_bind_socket(domain, type, protocol, (const struct sockaddr *)&sockaddr, sizeof(sockaddr));
    test_listen_socket(
        domain, type, protocol, (const struct sockaddr *)&sockaddr, sizeof(sockaddr));
    test_get_sockname(domain, type, protocol, (const struct sockaddr *)&sockaddr, sizeof(sockaddr));

    test_inet_dgram_poll(sin_addr);

    // Exercise datagram sendto()/recvfrom() over loopback.
    test_inet_dgram_sendto_recvfrom(sin_addr);
    test_inet_dgram_null_address(sin_addr);

    // Exercise connected-datagram send()/recv() over loopback.
    test_inet_dgram_send_recv(sin_addr);

    // Exercise a multi-page recv() that returns more than one page in a single call.
    test_inet_dgram_recv_large(sin_addr);

    // Exercise scatter-gather sendmsg()/recvmsg() over loopback.
    test_inet_dgram_sendmsg_recvmsg(sin_addr);
    test_inet_dgram_sendmsg_recvmsg_connected(sin_addr);
    test_inet_dgram_sendmsg_control_unsupported(sin_addr);

    // Exercise arguments with members that C programs may leave uninitialized.
    test_inet_dgram_address_padding(sin_addr);
    test_inet_dgram_msghdr_flags(sin_addr);

    // Exercise addresses in a socket address storage.
    test_inet_dgram_sockaddr_storage(sin_addr);
}
