/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test for socket calls that a caught signal interrupts while they wait in networkd.
 * Without SA_RESTART, a blocking accept() or connect() must fail with EINTR promptly: the pending
 * connections stay queued for the next accept(), and an interrupted connection goes on in the
 * background. A blocking send(), sendto() or sendmsg() must return promptly too: with EINTR if it
 * sent nothing, and with the count that it sent otherwise, so that the peer receives exactly the
 * bytes that the sends reported. A blocking recv(), recvfrom() or recvmsg() must fail with EINTR
 * promptly, without losing the data that arrives afterwards, nor writing into the buffer of the
 * interrupted call, even if it has a receive timeout. A recv() with MSG_WAITALL that got some bytes
 * must return them, and one whose buffer takes several transfers must fill it. With SA_RESTART,
 * accept(), send() and recv() must go on waiting, also after a handler that let an accept() or a
 * recv() complete and then called networkd again, which received the response of the interrupted
 * call before its own, unless the socket has a timeout for them: as on Linux, accept(), connect(),
 * the sends and the receives then return as they do without SA_RESTART, also if the timeout expires
 * while the handler runs, and a recv() whose handler requests the cancellation of its thread acts
 * upon the request. The final fork() detects a response left in the mailbox of the caller.
 */

#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <netinet/in.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// Time after which the interrupter signals a call of the main thread, and between its signals.
#define SIGNAL_INTERVAL_MS 200

// Time after which the watchdog ends a test whose call ignores its signal.
#define WATCHDOG_SECONDS 10

// Exit status of a test that the watchdog ended.
#define WATCHDOG_STATUS 90

// Number of connections that a test makes at most to fill the backlog of a TCP listener whose
// backlog is 1: Linux queues one more connection than the backlog, and Windows none.
#define MAX_CONNECTIONS 4

// Loopback address.
#define LOOPBACK 0x7f000001

// Size of the chunks that the main thread sends, which a send() sends in a single networkd call.
#define CHUNK_SIZE 4096

// Time after which a send that made no progress waits for room in the buffers of its connection.
#define STALL_MS 500

// Period of the bytes of a stream, a prime, so that the peer detects a lost or a repeated byte.
#define STREAM_PERIOD 251

// Time between two checks of whether the handler of a signal ran.
#define POLL_MS 10

// Time within which the handler of a signal must run.
#define HANDLER_TIMEOUT_MS 5000

// Time that a handler that lets the interrupted call complete gives networkd to answer that call,
// before the handler calls networkd again.
#define NESTED_DELAY_MS 500

// Byte that a handler sends to the socket on which the main thread waits in recv().
#define NESTED_BYTE 0x5a

// Receive timeout of a socket that expires while the handler of a signal that came before runs,
// which sleeps twice as long.
#define SHORT_TIMEOUT_MS 600

static pthread_t main_thread;
// Number of signals whose handler ran. It is a lock-free atomic, which a handler may update, so
// that the interrupter can wait for the handler.
static atomic_int signals;

// Listener on whose port a handler connects, and socket that the handler connected, or -1. Socket
// from which a handler sends, and whether the send succeeded.
static int nested_listener = -1;
static int nested_port = 0;
static volatile sig_atomic_t nested_client = -1;
static int nested_peer = -1;
static volatile sig_atomic_t nested_sent = 0;

// Thread that signals the main thread while it waits in a call.
struct interrupter {
    pthread_t thread;
    // Whether the call of the main thread returned.
    atomic_int done;
    // Port to connect to after two signals, if any.
    int port;
    // Socket that connected to `port`.
    int client;
    // Socket on which to send a datagram after two signals, if any.
    int peer;
    // Socket on which to send "abcd" before the first signal, if any.
    int before;
};

// Receives on the socket `sockfd` into the `length` bytes of `buffer`, with `flags`.
typedef ssize_t (*receiver_t)(int sockfd, void *buffer, size_t length, int flags);

// Sends `length` bytes of `buffer` on the socket `sockfd`, which is connected to `address`.
typedef ssize_t (*sender_t)(int sockfd, const void *buffer, size_t length,
                            const struct sockaddr_in *address);

// Stream of bytes that the main thread sends on a loopback TCP connection, while another thread
// signals it once a send stalls, and then receives the stream on the peer.
struct stream {
    int listener;
    int client;
    int peer;
    // Address of the listener, to which the client is connected.
    struct sockaddr_in address;
    // Function with which the main thread sends.
    sender_t sender;
    // Bytes that the sends of the main thread reported so far.
    atomic_long sent;
    // Number of sends that the main thread started, and of those that returned.
    atomic_int started;
    atomic_int finished;
    // Whether the main thread installed its handler with SA_RESTART, so that the send that stalls
    // must go on waiting through two signals, instead of returning after one.
    int restarted;
    // Whether the thread signaled a send that stalled as the test requires.
    atomic_int signaled;
    // Whether the peer may receive the stream.
    atomic_int receiving;
    // Bytes that the peer received, or -1 if one of them was not the next byte of the stream.
    long received;
    pthread_t thread;
};

// Socket on which the handler sends "x", if any, so that the interrupted wait completes too.
static volatile sig_atomic_t racing_peer = -1;

static void handle_signal(int signum)
{
    (void)signum;
    atomic_fetch_add(&signals, 1);
    if (racing_peer >= 0) {
        assert(send(racing_peer, "x", 1, 0) == 1);
    }
}

static void handle_watchdog(int signum)
{
    (void)signum;
    _exit(WATCHDOG_STATUS);
}

static void install_handler(int flags)
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = handle_signal;
    action.sa_flags = flags;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);
}

static void sleep_ms(long milliseconds)
{
    struct timespec delay = {
        .tv_sec = milliseconds / 1000,
        .tv_nsec = (milliseconds % 1000) * 1000000L,
    };
    while (nanosleep(&delay, &delay) != 0) {
        assert(errno == EINTR);
    }
}

static int connect_to(int sockfd, int port)
{
    struct sockaddr_in address = {
        .sin_len = sizeof(address),
        .sin_family = AF_INET,
        .sin_port = htons(port),
        .sin_addr = {.s_addr = htonl(LOOPBACK)},
    };
    return (connect(sockfd, (const struct sockaddr *)&address, sizeof(address)));
}

// Creates a TCP socket that listens on a loopback port with the backlog `backlog`.
static int new_listener(int backlog, int *port)
{
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    assert(listener >= 0);
    struct sockaddr_in address = {
        .sin_len = sizeof(address),
        .sin_family = AF_INET,
        .sin_port = htons(0),
        .sin_addr = {.s_addr = htonl(LOOPBACK)},
    };
    assert(bind(listener, (const struct sockaddr *)&address, sizeof(address)) == 0);
    assert(listen(listener, backlog) == 0);
    socklen_t length = sizeof(address);
    assert(getsockname(listener, (struct sockaddr *)&address, &length) == 0);
    *port = ntohs(address.sin_port);
    return (listener);
}

// Gives the socket `sockfd` the timeout `name`, SO_RCVTIMEO or SO_SNDTIMEO, longer than the
// watchdog, so that a call that it bounds returns because of a signal, and not because it expired.
static void set_long_timeout(int sockfd, int name)
{
    const struct timeval timeout = {.tv_sec = 2 * WATCHDOG_SECONDS, .tv_usec = 0};
    assert(setsockopt(sockfd, SOL_SOCKET, name, &timeout, sizeof(timeout)) == 0);
}

// Gives networkd time to answer the call that the signal interrupted, and then calls networkd
// again, on the socket `sockfd`: this call receives the response of the interrupted call before
// its own, which the restarted call must still return.
static void call_networkd_after_delay(int sockfd)
{
    sleep_ms(NESTED_DELAY_MS);
    struct sockaddr_in address;
    socklen_t length = sizeof(address);
    (void)getsockname(sockfd, (struct sockaddr *)&address, &length);
}

// Connects to the listener on which the main thread waits in accept(), and then calls networkd
// again.
static void handle_signal_connect(int signum)
{
    (void)signum;
    int saved_errno = errno;
    int client = socket(AF_INET, SOCK_STREAM, 0);
    if ((client >= 0) && (connect_to(client, nested_port) != 0)) {
        (void)close(client);
        client = -1;
    }
    nested_client = client;
    call_networkd_after_delay(nested_listener);
    atomic_fetch_add(&signals, 1);
    errno = saved_errno;
}

// Sends a byte to the socket on which the main thread waits in recv(), and then calls networkd
// again.
static void handle_signal_send(int signum)
{
    (void)signum;
    int saved_errno = errno;
    const unsigned char value = NESTED_BYTE;
    nested_sent = (send(nested_peer, &value, sizeof(value), 0) == sizeof(value));
    call_networkd_after_delay(nested_peer);
    atomic_fetch_add(&signals, 1);
    errno = saved_errno;
}

// Outlasts the timeout of the socket on which the main thread waits.
static void handle_signal_slowly(int signum)
{
    (void)signum;
    int saved_errno = errno;
    sleep_ms(2 * SHORT_TIMEOUT_MS);
    atomic_fetch_add(&signals, 1);
    errno = saved_errno;
}

// Installs `handler` for SIGUSR1 with `flags`.
static void install_handler_with(void (*handler)(int), int flags)
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_handler = handler;
    action.sa_flags = flags;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);
}

// Signals the main thread, and waits until its handler ran, so that the next signal does not merge
// with this one while it is pending, and so that the main thread counted it before the call that it
// targets can return. Stops waiting once `done`, if given, tells that the call returned already.
static void signal_main_thread(atomic_int *done)
{
    int before = atomic_load(&signals);
    assert(pthread_kill(main_thread, SIGUSR1) == 0);
    for (long waited = 0; atomic_load(&signals) == before; waited += POLL_MS) {
        if ((done != NULL) && atomic_load(done)) {
            return;
        }
        assert(waited < HANDLER_TIMEOUT_MS);
        sleep_ms(POLL_MS);
    }
}

// Signals the main thread once, SIGNAL_INTERVAL_MS after it started its call, unless the call
// returned, so that a signal that the call misses is not made up for by a later one. If a port or a
// peer is given, signals it twice, SIGNAL_INTERVAL_MS apart, and then connects to the port, or
// sends "pong" on the peer. Sends "abcd" first on the socket `before`, if given.
static void *interrupt_main_thread(void *arg)
{
    struct interrupter *interrupter = arg;
    if (interrupter->before >= 0) {
        assert(send(interrupter->before, "abcd", 4, 0) == 4);
    }
    int count = ((interrupter->port != 0) || (interrupter->peer >= 0)) ? 2 : 1;
    for (int i = 0; i < count; i++) {
        sleep_ms(SIGNAL_INTERVAL_MS);
        if (atomic_load(&interrupter->done)) {
            return (NULL);
        }
        signal_main_thread(&interrupter->done);
    }
    if (interrupter->port != 0) {
        sleep_ms(SIGNAL_INTERVAL_MS);
        interrupter->client = socket(AF_INET, SOCK_STREAM, 0);
        assert(interrupter->client >= 0);
        assert(connect_to(interrupter->client, interrupter->port) == 0);
    }
    if (interrupter->peer >= 0) {
        sleep_ms(SIGNAL_INTERVAL_MS);
        assert(send(interrupter->peer, "pong", 4, 0) == 4);
    }
    return (NULL);
}

static void start_interrupter_with(struct interrupter *interrupter, int port, int peer, int before)
{
    signals = 0;
    atomic_store(&interrupter->done, 0);
    interrupter->port = port;
    interrupter->client = -1;
    interrupter->peer = peer;
    interrupter->before = before;
    assert(pthread_create(&interrupter->thread, NULL, interrupt_main_thread, interrupter) == 0);
}

static void start_interrupter(struct interrupter *interrupter, int port)
{
    start_interrupter_with(interrupter, port, -1, -1);
}

static void stop_interrupter(struct interrupter *interrupter)
{
    atomic_store(&interrupter->done, 1);
    assert(pthread_join(interrupter->thread, NULL) == 0);
}

static ssize_t send_with_send(int sockfd, const void *buffer, size_t length,
                              const struct sockaddr_in *address)
{
    (void)address;
    return (send(sockfd, buffer, length, 0));
}

// Takes the path of a sendto() with an address, which the host ignores on a connected TCP socket.
static ssize_t send_with_sendto(int sockfd, const void *buffer, size_t length,
                                const struct sockaddr_in *address)
{
    return (sendto(sockfd, buffer, length, 0, (const struct sockaddr *)address, sizeof(*address)));
}

static ssize_t send_with_sendmsg(int sockfd, const void *buffer, size_t length,
                                 const struct sockaddr_in *address)
{
    (void)address;
    struct iovec iov = {
        .iov_base = (void *)buffer,
        .iov_len = length,
    };
    struct msghdr message;
    memset(&message, 0, sizeof(message));
    message.msg_iov = &iov;
    message.msg_iovlen = 1;
    return (sendmsg(sockfd, &message, 0));
}

static unsigned char stream_byte(long offset)
{
    return ((unsigned char)(offset % STREAM_PERIOD));
}

// Returns the number of the send that the main thread is in once that send made no progress for
// STALL_MS, as it then waits for room in the buffers of its connection.
static int wait_for_stall(struct stream *stream)
{
    int last = 0;
    for (;;) {
        sleep_ms(STALL_MS);
        int call = atomic_load(&stream->started);
        if ((call == last) && (atomic_load(&stream->finished) < call)) {
            return (call);
        }
        last = call;
    }
}

// Signals the send `call` of the main thread, which stalled: once, or, if the main thread installed
// its handler with SA_RESTART, twice, SIGNAL_INTERVAL_MS apart. Returns whether the send went on
// waiting as required: with SA_RESTART, it must still wait SIGNAL_INTERVAL_MS after each handler
// ran.
static int signal_stalled_send(struct stream *stream, int call)
{
    int count = stream->restarted ? 2 : 1;
    for (int i = 0; i < count; i++) {
        signal_main_thread(NULL);
        if (stream->restarted) {
            sleep_ms(SIGNAL_INTERVAL_MS);
            if (atomic_load(&stream->finished) >= call) {
                return (0);
            }
        }
    }
    return (1);
}

// Signals the send of the main thread that stalls, and then receives the stream on the peer, once
// it may, until its end. A host may accept more of the stream after a while, for example once the
// peer advertises the room that its buffers have left, so a send that stalled may still complete
// between two signals: the thread then signals the next send that stalls.
static void *interrupt_stalled_sends(void *arg)
{
    struct stream *stream = arg;
    for (;;) {
        int call = wait_for_stall(stream);
        if (signal_stalled_send(stream, call)) {
            break;
        }
    }
    atomic_store(&stream->signaled, 1);
    while (!atomic_load(&stream->receiving)) {
        sleep_ms(SIGNAL_INTERVAL_MS);
    }

    static unsigned char buffer[CHUNK_SIZE];
    long received = 0;
    int exact = 1;
    for (;;) {
        ssize_t count = recv(stream->peer, buffer, sizeof(buffer), 0);
        assert(count >= 0);
        if (count == 0) {
            break;
        }
        for (ssize_t i = 0; i < count; i++) {
            exact &= (buffer[i] == stream_byte(received + i));
        }
        received += count;
    }
    stream->received = exact ? received : -1;
    return (NULL);
}

// Opens a stream that `sender` sends on a new loopback TCP connection, and starts the thread that
// signals the send that stalls, and then receives the stream: at once if the main thread installed
// its handler with SA_RESTART (`restarted`), and once the main thread sets `receiving` otherwise.
static void open_stream(struct stream *stream, sender_t sender, int restarted)
{
    int port = 0;
    stream->listener = new_listener(1, &port);
    stream->client = socket(AF_INET, SOCK_STREAM, 0);
    assert(stream->client >= 0);
    assert(connect_to(stream->client, port) == 0);
    stream->peer = accept(stream->listener, NULL, NULL);
    assert(stream->peer >= 0);
    struct sockaddr_in address = {
        .sin_len = sizeof(address),
        .sin_family = AF_INET,
        .sin_port = htons(port),
        .sin_addr = {.s_addr = htonl(LOOPBACK)},
    };
    stream->address = address;
    stream->sender = sender;
    atomic_store(&stream->sent, 0);
    atomic_store(&stream->started, 0);
    atomic_store(&stream->finished, 0);
    stream->restarted = restarted;
    atomic_store(&stream->signaled, 0);
    atomic_store(&stream->receiving, restarted);
    stream->received = 0;
    signals = 0;
    assert(pthread_create(&stream->thread, NULL, interrupt_stalled_sends, stream) == 0);
}

// Sends the next chunk of the stream, and returns what the send returned, with its errno in
// `error`.
static ssize_t send_chunk(struct stream *stream, int *error)
{
    static unsigned char chunk[CHUNK_SIZE];
    long offset = atomic_load(&stream->sent);
    for (long i = 0; i < CHUNK_SIZE; i++) {
        chunk[i] = stream_byte(offset + i);
    }
    atomic_fetch_add(&stream->started, 1);
    errno = 0;
    ssize_t count = stream->sender(stream->client, chunk, sizeof(chunk), &stream->address);
    *error = errno;
    if (count > 0) {
        atomic_fetch_add(&stream->sent, count);
    }
    atomic_fetch_add(&stream->finished, 1);
    return (count);
}

// Sends the stream until a send fails, or returns after a signal, and returns what that send
// returned, with its errno in `error`.
static ssize_t send_until_signaled(struct stream *stream, int *error)
{
    for (;;) {
        ssize_t count = send_chunk(stream, error);
        if ((count < 0) || (signals > 0)) {
            return (count);
        }
    }
}

// Ends the stream, checks that the peer received exactly the bytes that the sends reported, and
// closes the connection.
static void close_stream(struct stream *stream)
{
    atomic_store(&stream->receiving, 1);
    assert(shutdown(stream->client, SHUT_WR) == 0);
    assert(pthread_join(stream->thread, NULL) == 0);
    assert(stream->received == atomic_load(&stream->sent));
    assert(close(stream->peer) == 0);
    assert(close(stream->client) == 0);
    assert(close(stream->listener) == 0);
}

// An interrupted accept() fails with EINTR, and the next accept() gets the next connection. So does
// one whose listener has a receive timeout (`timed`), even with SA_RESTART, as on Linux.
static void test_accept_interrupted(int timed)
{
    install_handler(timed ? SA_RESTART : 0);
    int port = 0;
    int listener = new_listener(4, &port);
    if (timed) {
        set_long_timeout(listener, SO_RCVTIMEO);
    }

    struct interrupter interrupter;
    start_interrupter(&interrupter, 0);
    errno = 0;
    int accepted = accept(listener, NULL, NULL);
    int error = errno;
    stop_interrupter(&interrupter);
    assert(accepted == -1);
    assert(error == EINTR);
    assert(signals >= 1);

    int client = socket(AF_INET, SOCK_STREAM, 0);
    assert(client >= 0);
    assert(connect_to(client, port) == 0);
    accepted = accept(listener, NULL, NULL);
    assert(accepted >= 0);
    assert(close(accepted) == 0);
    assert(close(client) == 0);
    assert(close(listener) == 0);
}

// With SA_RESTART, accept() goes on waiting after the handler runs, and gets the connection that
// arrives afterwards.
static void test_accept_restarted(void)
{
    install_handler(SA_RESTART);
    int port = 0;
    int listener = new_listener(4, &port);

    struct interrupter interrupter;
    start_interrupter(&interrupter, port);
    int accepted = accept(listener, NULL, NULL);
    stop_interrupter(&interrupter);
    assert(accepted >= 0);
    assert(signals >= 2);
    assert(interrupter.client >= 0);
    assert(close(accepted) == 0);
    assert(close(interrupter.client) == 0);
    assert(close(listener) == 0);
}

// An interrupted connect() fails with EINTR, and its connection goes on in the background. So does
// one whose socket has a send timeout (`timed`), even with SA_RESTART, as on Linux.
static void test_connect_interrupted(int timed)
{
    install_handler(timed ? SA_RESTART : 0);
    int port = 0;
    int listener = new_listener(1, &port);

    // Connect to the listener until its backlog is full, and a connection waits, since the host
    // neither completes nor refuses it at once.
    int clients[MAX_CONNECTIONS];
    int interrupted = -1;
    int count = 0;
    while (count < MAX_CONNECTIONS && interrupted < 0) {
        int client = socket(AF_INET, SOCK_STREAM, 0);
        assert(client >= 0);
        if (timed) {
            set_long_timeout(client, SO_SNDTIMEO);
        }
        clients[count++] = client;
        struct interrupter interrupter;
        start_interrupter(&interrupter, 0);
        errno = 0;
        int result = connect_to(client, port);
        int error = errno;
        stop_interrupter(&interrupter);
        // A connection that completed before the signal took effect does not fill the backlog.
        if (result == 0) {
            continue;
        }
        assert(error == EINTR);
        assert(signals >= 1);
        interrupted = client;
    }
    assert(interrupted >= 0);

    // The interrupted connection is still in progress.
    errno = 0;
    assert(connect_to(interrupted, port) == -1);
    assert(errno == EALREADY);

    for (int i = 0; i < count; i++) {
        assert(close(clients[i]) == 0);
    }
    assert(close(listener) == 0);
}

// An interrupted send fails with EINTR if it sent nothing, and returns the count that it sent
// otherwise, which a later send goes on from: the peer receives exactly the bytes that the sends
// reported. So does one whose socket has a send timeout (`timed`), even with SA_RESTART, as on
// Linux.
static void test_send_interrupted(sender_t sender, int timed)
{
    install_handler(timed ? SA_RESTART : 0);
    struct stream stream;
    open_stream(&stream, sender, 0);
    if (timed) {
        set_long_timeout(stream.client, SO_SNDTIMEO);
    }
    int error = 0;
    ssize_t count = send_until_signaled(&stream, &error);
    assert(signals == 1);
    assert((count > 0) || ((count == -1) && (error == EINTR)));

    atomic_store(&stream.receiving, 1);
    assert(send_chunk(&stream, &error) > 0);
    close_stream(&stream);
}

// With SA_RESTART, a send goes on waiting after the handlers of two signals ran, and sends
// everything once the peer receives. Every send sends its whole chunk, also one that completes
// between the signals, after which the next send that stalls is signaled.
static void test_send_restarted(void)
{
    install_handler(SA_RESTART);
    struct stream stream;
    open_stream(&stream, send_with_send, 1);
    int error = 0;
    do {
        ssize_t count = send_chunk(&stream, &error);
        assert(count == CHUNK_SIZE);
    } while (!atomic_load(&stream.signaled));
    assert(signals >= 2);
    close_stream(&stream);
}

static ssize_t recv_with_recv(int sockfd, void *buffer, size_t length, int flags)
{
    return (recv(sockfd, buffer, length, flags));
}

static ssize_t recv_with_recvfrom(int sockfd, void *buffer, size_t length, int flags)
{
    struct sockaddr_in address;
    socklen_t address_length = sizeof(address);
    return (recvfrom(sockfd, buffer, length, flags, (struct sockaddr *)&address, &address_length));
}

static ssize_t recv_with_recvmsg(int sockfd, void *buffer, size_t length, int flags)
{
    struct iovec iov = {.iov_base = buffer, .iov_len = length};
    struct msghdr message;
    memset(&message, 0, sizeof(message));
    message.msg_iov = &iov;
    message.msg_iovlen = 1;
    return (recvmsg(sockfd, &message, flags));
}

// Creates two loopback UDP sockets that are connected to each other.
static void new_datagram_pair(int sockets[2])
{
    struct sockaddr_in addresses[2];
    for (int i = 0; i < 2; i++) {
        sockets[i] = socket(AF_INET, SOCK_DGRAM, 0);
        assert(sockets[i] >= 0);
        struct sockaddr_in address = {
            .sin_len = sizeof(address),
            .sin_family = AF_INET,
            .sin_port = htons(0),
            .sin_addr = {.s_addr = htonl(LOOPBACK)},
        };
        assert(bind(sockets[i], (const struct sockaddr *)&address, sizeof(address)) == 0);
        socklen_t length = sizeof(addresses[i]);
        assert(getsockname(sockets[i], (struct sockaddr *)&addresses[i], &length) == 0);
    }
    for (int i = 0; i < 2; i++) {
        const struct sockaddr *peer = (const struct sockaddr *)&addresses[1 - i];
        assert(connect(sockets[i], peer, sizeof(addresses[1 - i])) == 0);
    }
}

// A receive that a signal interrupts fails with EINTR, without writing into its buffer, and the
// next receive gets the datagram that arrives afterwards. With SA_RESTART, the receive goes on
// waiting after the handlers of two signals ran, and gets that datagram.
static void test_recv(receiver_t receiver, int restarted)
{
    install_handler(restarted ? SA_RESTART : 0);
    int sockets[2];
    new_datagram_pair(sockets);

    struct interrupter interrupter;
    start_interrupter_with(&interrupter, 0, restarted ? sockets[1] : -1, -1);
    char buffer[8] = {0};
    errno = 0;
    ssize_t count = receiver(sockets[0], buffer, sizeof(buffer), 0);
    int error = errno;
    stop_interrupter(&interrupter);
    assert(signals >= (restarted ? 2 : 1));
    if (!restarted) {
        assert(count == -1);
        assert(error == EINTR);
        assert(buffer[0] == 0);
        assert(send(sockets[1], "pong", 4, 0) == 4);
        count = receiver(sockets[0], buffer, sizeof(buffer), 0);
    }
    assert(count == 4);
    assert(memcmp(buffer, "pong", 4) == 0);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// Creates two loopback TCP sockets that are connected to each other.
static void new_stream_pair(int sockets[2])
{
    int port = 0;
    int listener = new_listener(1, &port);
    sockets[0] = socket(AF_INET, SOCK_STREAM, 0);
    assert(sockets[0] >= 0);
    assert(connect_to(sockets[0], port) == 0);
    sockets[1] = accept(listener, NULL, NULL);
    assert(sockets[1] >= 0);
    assert(close(listener) == 0);
}

// A receive with MSG_WAITALL that a signal interrupts once some bytes arrived returns them, even if
// the handler sends more, which completes the interrupted wait, and the next receive gets the bytes
// that follow. With SA_RESTART, it waits on after two handlers ran, until its buffer is full.
static void test_recv_waitall(int restarted)
{
    install_handler(restarted ? SA_RESTART : 0);
    int sockets[2];
    new_stream_pair(sockets);

    struct interrupter interrupter;
    start_interrupter_with(&interrupter, 0, restarted ? sockets[1] : -1, sockets[1]);
    racing_peer = restarted ? -1 : sockets[1];
    char buffer[8] = {0};
    ssize_t count = recv(sockets[0], buffer, sizeof(buffer), MSG_WAITALL);
    racing_peer = -1;
    stop_interrupter(&interrupter);
    assert(signals >= (restarted ? 2 : 1));
    if (restarted) {
        assert(count == 8);
        assert(memcmp(buffer, "abcdpong", 8) == 0);
    } else {
        assert(count == 4);
        assert(memcmp(buffer, "abcd", 4) == 0);
        assert(send(sockets[1], "efgh", 4, 0) == 4);
        char next[5] = {0};
        assert(recv(sockets[0], next, sizeof(next), MSG_WAITALL) == 5);
        assert(memcmp(next, "xefgh", 5) == 0);
    }
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// Bytes that a receive gets in several transfers of networkd, which carry less on every machine.
static char bulk[1024 * 1024];

// Sends the bytes of `bulk` on the socket at `arg`.
static void *send_bulk(void *arg)
{
    for (size_t sent = 0; sent < sizeof(bulk);) {
        ssize_t count = send(*(int *)arg, bulk + sent, sizeof(bulk) - sent, 0);
        assert(count > 0);
        sent += (size_t)count;
    }
    return (NULL);
}

// A recvmsg() with MSG_WAITALL whose buffer takes several transfers of networkd fills it.
static void test_recv_waitall_bulk(void)
{
    for (size_t i = 0; i < sizeof(bulk); i++) {
        bulk[i] = (char)(i % 251);
    }
    int sockets[2];
    new_stream_pair(sockets);
    pthread_t sender;
    assert(pthread_create(&sender, NULL, send_bulk, &sockets[1]) == 0);
    static char buffer[sizeof(bulk)];
    ssize_t count = recv_with_recvmsg(sockets[0], buffer, sizeof(buffer), MSG_WAITALL);
    assert(count == (ssize_t)sizeof(buffer));
    assert(pthread_join(sender, NULL) == 0);
    assert(memcmp(buffer, bulk, sizeof(bulk)) == 0);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// With SA_RESTART, accept() goes on waiting after a handler that connected to its listener and then
// called networkd again, and returns the connection of the handler.
static void test_accept_restarted_nested_rpc(void)
{
    install_handler_with(handle_signal_connect, SA_RESTART);
    nested_listener = new_listener(4, &nested_port);
    nested_client = -1;

    struct interrupter interrupter;
    start_interrupter(&interrupter, 0);
    int accepted = accept(nested_listener, NULL, NULL);
    stop_interrupter(&interrupter);
    assert(accepted >= 0);
    assert(signals == 1);
    assert(nested_client >= 0);
    assert(close(accepted) == 0);
    assert(close(nested_client) == 0);
    assert(close(nested_listener) == 0);
}

// With SA_RESTART, recv() goes on waiting after a handler that sent a byte to its socket and then
// called networkd again, and returns that byte.
static void test_recv_restarted_nested_rpc(void)
{
    install_handler_with(handle_signal_send, SA_RESTART);
    int sockets[2];
    new_stream_pair(sockets);
    nested_peer = sockets[1];
    nested_sent = 0;

    struct interrupter interrupter;
    start_interrupter(&interrupter, 0);
    unsigned char value = 0;
    ssize_t count = recv(sockets[0], &value, sizeof(value), 0);
    stop_interrupter(&interrupter);
    assert(count == sizeof(value));
    assert(value == NESTED_BYTE);
    assert(signals == 1);
    assert(nested_sent);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// A receive with a receive timeout longer than the watchdog fails with EINTR when a signal
// interrupts it, before the timeout expires, even if the handler was installed with SA_RESTART
// (`restarted`), as on Linux, and the next receive gets the datagram that arrives afterwards.
static void test_recv_timeout_interrupted(receiver_t receiver, int restarted)
{
    install_handler(restarted ? SA_RESTART : 0);
    int sockets[2];
    new_datagram_pair(sockets);
    set_long_timeout(sockets[0], SO_RCVTIMEO);

    struct interrupter interrupter;
    start_interrupter(&interrupter, 0);
    char buffer[8] = {0};
    errno = 0;
    ssize_t count = receiver(sockets[0], buffer, sizeof(buffer), 0);
    int error = errno;
    stop_interrupter(&interrupter);
    assert(count == -1);
    assert(error == EINTR);
    assert(signals >= 1);
    assert(send(sockets[1], "pong", 4, 0) == 4);
    assert(receiver(sockets[0], buffer, sizeof(buffer), 0) == 4);
    assert(memcmp(buffer, "pong", 4) == 0);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// A recv() and an accept() whose receive timeout expires while the handler of the signal that
// interrupted them runs fail with EINTR, even with SA_RESTART (`restarted`), as on Linux, where the
// signal ends their wait first.
static void test_timeout_outlasted(int restarted)
{
    install_handler_with(handle_signal_slowly, restarted ? SA_RESTART : 0);
    int sockets[2];
    new_datagram_pair(sockets);
    int port = 0;
    int listener = new_listener(4, &port);
    const struct timeval timeout = {.tv_sec = 0, .tv_usec = SHORT_TIMEOUT_MS * 1000};
    for (int i = 0; i < 2; i++) {
        int sockfd = (i == 0) ? sockets[0] : listener;
        assert(setsockopt(sockfd, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout)) == 0);
        struct interrupter interrupter;
        start_interrupter(&interrupter, 0);
        char buffer[8];
        errno = 0;
        ssize_t result =
            (i == 0) ? recv(sockfd, buffer, sizeof(buffer), 0) : accept(sockfd, NULL, NULL);
        int error = errno;
        stop_interrupter(&interrupter);
        assert(result == -1);
        assert(error == EINTR);
        assert(signals == 1);
    }
    assert(close(listener) == 0);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

// Requests the cancellation of the thread that runs the handler, which only records the request.
static void handle_signal_cancel(int signum)
{
    (void)signum;
    assert(pthread_cancel(pthread_self()) == 0);
}

// Receives on the socket at `arg`, until a cancellation request ends the receive.
static void *recv_until_canceled(void *arg)
{
    char buffer[8];
    (void)recv(*(int *)arg, buffer, sizeof(buffer), 0);
    return (NULL);
}

// With SA_RESTART, a recv() whose handler requests the cancellation of its thread acts upon the
// request instead of waiting again, as a cancellation point must.
static void test_recv_canceled_by_handler(void)
{
    install_handler_with(handle_signal_cancel, SA_RESTART);
    int sockets[2];
    new_datagram_pair(sockets);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, recv_until_canceled, &sockets[0]) == 0);
    sleep_ms(SIGNAL_INTERVAL_MS);
    assert(pthread_kill(thread, SIGUSR1) == 0);
    void *status = NULL;
    assert(pthread_join(thread, &status) == 0);
    assert(status == PTHREAD_CANCELED);
    assert(close(sockets[0]) == 0);
    assert(close(sockets[1]) == 0);
}

int main(void)
{
    main_thread = pthread_self();
    struct sigaction watchdog;
    memset(&watchdog, 0, sizeof(watchdog));
    watchdog.sa_handler = handle_watchdog;
    assert(sigemptyset(&watchdog.sa_mask) == 0);
    assert(sigaction(SIGALRM, &watchdog, NULL) == 0);

    alarm(WATCHDOG_SECONDS);
    test_accept_interrupted(0);
    alarm(WATCHDOG_SECONDS);
    test_accept_interrupted(1);
    alarm(WATCHDOG_SECONDS);
    test_accept_restarted();
    alarm(WATCHDOG_SECONDS);
    test_connect_interrupted(0);
    alarm(WATCHDOG_SECONDS);
    test_connect_interrupted(1);
    alarm(WATCHDOG_SECONDS);
    test_send_interrupted(send_with_send, 0);
    alarm(WATCHDOG_SECONDS);
    test_send_interrupted(send_with_sendto, 0);
    alarm(WATCHDOG_SECONDS);
    test_send_interrupted(send_with_sendmsg, 0);
    alarm(WATCHDOG_SECONDS);
    test_send_interrupted(send_with_send, 1);
    alarm(WATCHDOG_SECONDS);
    test_send_restarted();
    alarm(WATCHDOG_SECONDS);
    test_recv(recv_with_recv, 0);
    alarm(WATCHDOG_SECONDS);
    test_recv(recv_with_recvfrom, 0);
    alarm(WATCHDOG_SECONDS);
    test_recv(recv_with_recvmsg, 0);
    alarm(WATCHDOG_SECONDS);
    test_recv(recv_with_recv, 1);
    alarm(WATCHDOG_SECONDS);
    test_recv_waitall(0);
    alarm(WATCHDOG_SECONDS);
    test_recv_waitall(1);
    alarm(WATCHDOG_SECONDS);
    test_recv_waitall_bulk();
    alarm(WATCHDOG_SECONDS);
    test_accept_restarted_nested_rpc();
    alarm(WATCHDOG_SECONDS);
    test_recv_restarted_nested_rpc();
    alarm(WATCHDOG_SECONDS);
    test_recv_timeout_interrupted(recv_with_recv, 0);
    alarm(WATCHDOG_SECONDS);
    test_recv_timeout_interrupted(recv_with_recv, 1);
    alarm(WATCHDOG_SECONDS);
    test_recv_timeout_interrupted(recv_with_recvfrom, 1);
    alarm(WATCHDOG_SECONDS);
    test_recv_timeout_interrupted(recv_with_recvmsg, 1);
    alarm(WATCHDOG_SECONDS);
    test_timeout_outlasted(0);
    alarm(WATCHDOG_SECONDS);
    test_timeout_outlasted(1);
    alarm(WATCHDOG_SECONDS);
    test_recv_canceled_by_handler();
    alarm(0);

    // A response left in the mailbox of the caller makes fork() fail.
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return (0);
}
