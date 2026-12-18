/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test for socket calls that a caught signal interrupts while they wait in networkd.
 * Without SA_RESTART, a blocking accept() or connect() must fail with EINTR promptly: the pending
 * connections stay queued for the next accept(), and an interrupted connection goes on in the
 * background. With SA_RESTART, accept() must go on waiting. The final fork() detects a response
 * left in the mailbox of the caller.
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

static pthread_t main_thread;
static volatile sig_atomic_t signals;

// Thread that signals the main thread while it waits in a call.
struct interrupter {
    pthread_t thread;
    // Whether the call of the main thread returned.
    atomic_int done;
    // Port to connect to after two signals, if any.
    int port;
    // Socket that connected to `port`.
    int client;
};

static void handle_signal(int signum)
{
    (void)signum;
    signals++;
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

// Signals the main thread once, SIGNAL_INTERVAL_MS after it started its call, unless the call
// returned, so that a signal that the call misses is not made up for by a later one. If a port is
// given, signals it twice, SIGNAL_INTERVAL_MS apart, and then connects to the port.
static void *interrupt_main_thread(void *arg)
{
    struct interrupter *interrupter = arg;
    int count = (interrupter->port != 0) ? 2 : 1;
    for (int i = 0; i < count; i++) {
        sleep_ms(SIGNAL_INTERVAL_MS);
        if (atomic_load(&interrupter->done)) {
            return (NULL);
        }
        assert(pthread_kill(main_thread, SIGUSR1) == 0);
    }
    if (interrupter->port != 0) {
        sleep_ms(SIGNAL_INTERVAL_MS);
        interrupter->client = socket(AF_INET, SOCK_STREAM, 0);
        assert(interrupter->client >= 0);
        assert(connect_to(interrupter->client, interrupter->port) == 0);
    }
    return (NULL);
}

static void start_interrupter(struct interrupter *interrupter, int port)
{
    signals = 0;
    atomic_store(&interrupter->done, 0);
    interrupter->port = port;
    interrupter->client = -1;
    assert(pthread_create(&interrupter->thread, NULL, interrupt_main_thread, interrupter) == 0);
}

static void stop_interrupter(struct interrupter *interrupter)
{
    atomic_store(&interrupter->done, 1);
    assert(pthread_join(interrupter->thread, NULL) == 0);
}

// An interrupted accept() fails with EINTR, and the next accept() gets the next connection.
static void test_accept_interrupted(void)
{
    install_handler(0);
    int port = 0;
    int listener = new_listener(4, &port);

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

// An interrupted connect() fails with EINTR, and its connection goes on in the background.
static void test_connect_interrupted(void)
{
    install_handler(0);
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

int main(void)
{
    main_thread = pthread_self();
    struct sigaction watchdog;
    memset(&watchdog, 0, sizeof(watchdog));
    watchdog.sa_handler = handle_watchdog;
    assert(sigemptyset(&watchdog.sa_mask) == 0);
    assert(sigaction(SIGALRM, &watchdog, NULL) == 0);

    alarm(WATCHDOG_SECONDS);
    test_accept_interrupted();
    alarm(WATCHDOG_SECONDS);
    test_accept_restarted();
    alarm(WATCHDOG_SECONDS);
    test_connect_interrupted();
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
