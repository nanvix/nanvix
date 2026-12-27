/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <aio.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

// Creates a datagram socket bound to an ephemeral port of `sin_addr` and connected to that port, so
// that it receives what it sends.
static int new_looped_socket(struct in_addr sin_addr)
{
    int sockfd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    assert(sockfd >= 0);
    struct sockaddr_in self = {
        .sin_len = sizeof(self),
        .sin_family = AF_INET,
        .sin_port = htons(0),
        .sin_addr = sin_addr,
    };
    assert(bind(sockfd, (const struct sockaddr *)&self, sizeof(self)) == 0);
    socklen_t self_len = sizeof(self);
    assert(getsockname(sockfd, (struct sockaddr *)&self, &self_len) == 0);
    assert(connect(sockfd, (const struct sockaddr *)&self, sizeof(self)) == 0);
    return (sockfd);
}

// Sends `message` through the descriptor `from`, and checks that the descriptor `to` receives it.
static void expect_flow(int from, int to, const char *message)
{
    size_t length = strlen(message);
    char buffer[16] = {0};
    assert(send(from, message, length, 0) == (ssize_t)length);
    assert(recv(to, buffer, sizeof(buffer), 0) == (ssize_t)length);
    assert(memcmp(buffer, message, length) == 0);
}

// Returns whether the child that fork() creates has the descriptor `fd`.
static bool child_has(int fd)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        struct stat st = {0};
        _exit((fstat(fd, &st) == 0) ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status));
    return (WEXITSTATUS(status) == 0);
}

// Prepares `cb` for a request of `nbytes` bytes of `buf` on the descriptor `fd`.
static void prepare(struct aiocb *cb, int fd, void *buf, size_t nbytes)
{
    memset(cb, 0, sizeof(*cb));
    cb->aio_fildes = fd;
    cb->aio_buf = buf;
    cb->aio_nbytes = nbytes;
    cb->aio_sigevent.sigev_notify = SIGEV_NONE;
}

// Waits until the request of `cb` completes, and checks that it transferred `nbytes` bytes.
static void expect_done(struct aiocb *cb, ssize_t nbytes)
{
    const struct aiocb *list[] = {cb};
    while (aio_error(cb) == EINPROGRESS) {
        assert(aio_suspend(list, 1, NULL) == 0);
    }
    assert(aio_error(cb) == 0);
    assert(aio_return(cb) == nbytes);
}

// Tests dup(), the duplication commands of fcntl(), and the descriptor flags of a socket.
static void test_dup(struct in_addr sin_addr)
{
    // Each duplicate sends and receives through the socket, with the descriptor flags that the
    // command that made it sets.
    int sockfd = new_looped_socket(sin_addr);
    int copy = dup(sockfd);
    assert((copy >= 0) && (copy != sockfd));
    int above = fcntl(sockfd, F_DUPFD, copy + 4);
    assert(above >= (copy + 4));
    int cloexec = fcntl(sockfd, F_DUPFD_CLOEXEC, 0);
    assert(cloexec >= 0);
    int clofork = fcntl(sockfd, F_DUPFD_CLOFORK, 0);
    assert(clofork >= 0);
    assert(fcntl(copy, F_GETFD) == 0);
    assert(fcntl(above, F_GETFD) == 0);
    assert(fcntl(cloexec, F_GETFD) == FD_CLOEXEC);
    assert(fcntl(clofork, F_GETFD) == FD_CLOFORK);
    const int duplicates[] = {copy, above, cloexec, clofork};
    for (size_t i = 0; i < (sizeof(duplicates) / sizeof(duplicates[0])); i++) {
        expect_flow(duplicates[i], sockfd, "to");
        expect_flow(sockfd, duplicates[i], "from");
    }

    // F_SETFD sets the descriptor flags of one descriptor of the socket, and the child of fork()
    // has all the descriptors of the socket but those flagged close-on-fork.
    assert(fcntl(copy, F_SETFD, FD_CLOFORK) == 0);
    assert(fcntl(copy, F_GETFD) == FD_CLOFORK);
    assert(fcntl(sockfd, F_GETFD) == 0);
    assert(child_has(sockfd) && child_has(above) && child_has(cloexec));
    assert(!child_has(clofork) && !child_has(copy));

    // The socket stays open while one of its descriptors does.
    assert(close(sockfd) == 0);
    assert(close(above) == 0);
    assert(close(cloexec) == 0);
    assert(close(clofork) == 0);
    expect_flow(copy, copy, "kept");
    assert(close(copy) == 0);
}

// Tests read(), write(), and lseek() on a socket.
static void test_io(struct in_addr sin_addr)
{
    // read() and write() transfer as recv() and send() with no flags do.
    int sockfd = new_looped_socket(sin_addr);
    char buffer[16] = {0};
    assert(write(sockfd, "write", 5) == 5);
    assert(recv(sockfd, buffer, sizeof(buffer), 0) == 5);
    assert(memcmp(buffer, "write", 5) == 0);
    assert(send(sockfd, "read", 4, 0) == 4);
    assert(read(sockfd, buffer, sizeof(buffer)) == 4);
    assert(memcmp(buffer, "read", 4) == 0);

    // A socket cannot seek.
    errno = 0;
    assert((lseek(sockfd, 0, SEEK_CUR) == -1) && (errno == ESPIPE));

    assert(close(sockfd) == 0);
}

// Tests asynchronous I/O on a socket, whose requests hold duplicates of it until they complete.
static void test_aio(struct in_addr sin_addr)
{
    // Only one descriptor is free below the soft limit on open files.
    int sockfd = new_looped_socket(sin_addr);
    int spare = dup(sockfd);
    assert(spare >= 0);
    assert(close(spare) == 0);
    struct rlimit limits;
    assert(getrlimit(RLIMIT_NOFILE, &limits) == 0);
    const struct rlimit lowered = {.rlim_cur = (rlim_t)spare + 1, .rlim_max = limits.rlim_max};
    assert(setrlimit(RLIMIT_NOFILE, &lowered) == 0);

    // A read waits for a datagram, holding a duplicate of the socket, which takes that descriptor,
    // so a write is not queued.
    char byte = 0;
    char out = 'w';
    struct aiocb rd, wr;
    prepare(&rd, sockfd, &byte, 1);
    assert(aio_read(&rd) == 0);
    errno = 0;
    assert((dup(sockfd) == -1) && (errno == EMFILE));
    prepare(&wr, sockfd, &out, 1);
    errno = 0;
    assert((aio_write(&wr) == -1) && (errno == EAGAIN));

    // The read gets the datagram, and releases its duplicate.
    assert(send(sockfd, "r", 1, 0) == 1);
    expect_done(&rd, 1);
    assert(byte == 'r');
    assert(dup(sockfd) == spare);
    assert(close(spare) == 0);

    // A write sends a datagram that a read then gets, and an empty read transfers nothing.
    assert(aio_write(&wr) == 0);
    expect_done(&wr, 1);
    assert(aio_read(&rd) == 0);
    expect_done(&rd, 1);
    assert(byte == 'w');
    prepare(&rd, sockfd, &byte, 0);
    assert(aio_read(&rd) == 0);
    expect_done(&rd, 0);

    assert(setrlimit(RLIMIT_NOFILE, &limits) == 0);
    assert(close(sockfd) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests the descriptors of sockets: their duplication and descriptor flags, read(), write(), and
// lseek() on them, and asynchronous I/O on them.
void test_socket_descriptors(struct in_addr sin_addr)
{
    fprintf(stderr, "testing descriptors of sockets ... ");

    test_dup(sin_addr);
    test_io(sin_addr);
    test_aio(sin_addr);

    fprintf(stderr, "passed\n");
}
