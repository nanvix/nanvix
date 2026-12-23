/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Regression test for cancelling pipe operations parked in vfsd when a signal interrupts the
 * caller. The read scenario detects a stale reader stealing the next pull. The write scenario
 * releases buffer space only after cancellation returns, then checks that the cancelled byte was
 * not written. SIGCHLD interrupts both. The head write scenario sends SIGUSR2 to a child whose write heads
 * the writers of a full pipe, then checks that the write queued behind it completes in the room
 * left, without a further read. The restarted write scenario interrupts a write to a full pipe with
 * an SA_RESTART handler that reads from the pipe, so that vfsd completes the write, and then calls
 * vfsd again, which receives the response of the write before its own: the restarted write must
 * still complete. Likewise, a waitpid() whose SA_RESTART handler calls vfsd once procd answered it
 * must still return the child. The final fork detects a response left in the caller's mailbox.
 */

#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PIPE_FILL_CHUNK_SIZE 4096
#define PIPE_FILL_BYTE 0x31
#define CANCELLED_WRITE_BYTE 0xa7
#define COMMITTED_WRITE_BYTE 0xb8
#define SIGNAL_RPC_BYTE 0xd4
#define HEAD_WRITE_BYTE 0xe1
#define QUEUED_WRITE_BYTE 0xf2
#define RESTARTED_WRITE_BYTE 0x93

/* Bounds test_cancelled_head_write(), so that a write starved behind a cancelled one fails it. */
#define CANCEL_TIMEOUT_SECONDS 30

/* Time given to a child to park its write in vfsd, or to another child to park behind it. */
#define PARK_DELAY_MS 200

/*
 * Time after which a child signals the call of a restarted scenario, and that the handler of the
 * signal gives the daemon to answer that call before it calls vfsd.
 */
#define RESTART_DELAY_MS 200

/* Bounds each restarted scenario, whose call waits forever if it loses its response. */
#define RESTART_TIMEOUT_SECONDS 10

#define CHECK(step, condition) \
    do {                       \
        if (!(condition)) {    \
            return (step);     \
        }                      \
    } while (0)

static volatile sig_atomic_t sigchld_count;
static volatile sig_atomic_t signal_rpc_status;
static int signal_rpc_fd = -1;
/* Read end of the pipe of a restarted scenario, which its handler calls vfsd on. */
static int restart_read_fd = -1;
/* Outcomes of the handlers of the restarted scenarios. */
static volatile sig_atomic_t restart_status;
static volatile sig_atomic_t restart_wait_status;

static void handle_sigchld(int signum)
{
    int saved_errno = errno;
    const unsigned char value = SIGNAL_RPC_BYTE;

    (void)signum;
    // The interrupted outer RPC keeps a request active, so this nested RPC allocates the response
    // stash before issuing the write.
    signal_rpc_status =
        (write(signal_rpc_fd, &value, sizeof(value)) == sizeof(value)) ? 1 : -1;
    sigchld_count++;
    errno = saved_errno;
}

/* Interrupts the write of the head writer of test_cancelled_head_write(). */
static void handle_sigusr2(int signum)
{
    (void)signum;
}

static int delay_ms(long milliseconds)
{
    struct timespec delay = {
        .tv_sec = milliseconds / 1000,
        .tv_nsec = (milliseconds % 1000) * 1000000L,
    };

    while (nanosleep(&delay, &delay) != 0) {
        if (errno != EINTR) {
            return (-1);
        }
    }
    return (0);
}

/*
 * Reads a byte from the full pipe that the interrupted write waits on, so that vfsd completes that
 * write, gives vfsd time to answer it, and then calls vfsd again.
 */
static void handle_restart_signal(int signum)
{
    int saved_errno = errno;
    unsigned char value = 0;
    struct stat status;

    (void)signum;
    int result = (read(restart_read_fd, &value, sizeof(value)) == sizeof(value)) ? 1 : -1;
    if (result == 1 && delay_ms(RESTART_DELAY_MS) != 0) {
        result = -1;
    }
    if (result == 1 && fstat(restart_read_fd, &status) != 0) {
        result = -1;
    }
    restart_status = result;
    errno = saved_errno;
}

/*
 * Gives the child that the interrupted waitpid() waits for time to exit, and procd time to answer
 * that waitpid(), and then calls vfsd.
 */
static void handle_restart_wait_signal(int signum)
{
    int saved_errno = errno;
    struct stat status;

    (void)signum;
    int result = (delay_ms(2 * RESTART_DELAY_MS) == 0) ? 1 : -1;
    if (result == 1 && fstat(restart_read_fd, &status) != 0) {
        result = -1;
    }
    restart_wait_status = result;
    errno = saved_errno;
}

static int wait_success(pid_t pid)
{
    int status = 0;
    pid_t result;

    do {
        result = waitpid(pid, &status, 0);
    } while (result < 0 && errno == EINTR);

    return (result == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static ssize_t read_retry(int fd, void *buffer, size_t count, int *interrupted)
{
    for (;;) {
        ssize_t result = read(fd, buffer, count);
        if (result >= 0 || errno != EINTR) {
            return (result);
        }
        if (interrupted != NULL) {
            *interrupted = 1;
        }
    }
}

static int fill_pipe(int fd, size_t *filled)
{
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) != 0) {
        return (-1);
    }

    unsigned char buffer[PIPE_FILL_CHUNK_SIZE];
    memset(buffer, PIPE_FILL_BYTE, sizeof(buffer));
    size_t chunk_size = sizeof(buffer);
    *filled = 0;

    for (;;) {
        ssize_t count = write(fd, buffer, chunk_size);
        if (count > 0) {
            *filled += (size_t)count;
            continue;
        }
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count < 0 && errno == EAGAIN) {
            if (chunk_size > 1) {
                chunk_size = 1;
                continue;
            }
            break;
        }
        (void)fcntl(fd, F_SETFL, flags);
        return (-1);
    }

    return (fcntl(fd, F_SETFL, flags));
}

static int drain_blocked_write_pipe(int data_fd, int release_fd, int ready_fd, size_t filled)
{
    unsigned char value = 0;
    if (read_retry(release_fd, &value, sizeof(value), NULL) != sizeof(value)) {
        return (-1);
    }
    if (read_retry(data_fd, &value, sizeof(value), NULL) != sizeof(value) ||
        value != PIPE_FILL_BYTE) {
        return (-1);
    }

    const unsigned char ready = 0x5c;
    if (write(ready_fd, &ready, sizeof(ready)) != sizeof(ready)) {
        return (-1);
    }

    size_t filler_remaining = filled - 1;
    int committed_seen = 0;
    unsigned char buffer[PIPE_FILL_CHUNK_SIZE];
    for (;;) {
        ssize_t count = read_retry(data_fd, buffer, sizeof(buffer), NULL);
        if (count < 0) {
            return (-1);
        }
        if (count == 0) {
            break;
        }
        for (ssize_t i = 0; i < count; i++) {
            if (filler_remaining > 0) {
                if (buffer[i] != PIPE_FILL_BYTE) {
                    return (-1);
                }
                filler_remaining--;
            } else if (!committed_seen) {
                if (buffer[i] != COMMITTED_WRITE_BYTE) {
                    return (-1);
                }
                committed_seen = 1;
            } else {
                return (-1);
            }
        }
    }

    return (filler_remaining == 0 && committed_seen ? 0 : -1);
}

static int test_blocked_write(void)
{
    int data_pipe[2];
    int release_pipe[2];
    int ready_pipe[2];
    CHECK(40, pipe(data_pipe) == 0);
    CHECK(41, pipe(release_pipe) == 0);
    CHECK(42, pipe(ready_pipe) == 0);

    size_t filled = 0;
    CHECK(43, fill_pipe(data_pipe[1], &filled) == 0);
    CHECK(44, filled > 0);

    pid_t drainer = fork();
    CHECK(45, drainer >= 0);
    if (drainer == 0) {
        (void)close(data_pipe[1]);
        (void)close(release_pipe[1]);
        (void)close(ready_pipe[0]);
        int status = drain_blocked_write_pipe(data_pipe[0], release_pipe[0], ready_pipe[1], filled);
        (void)close(data_pipe[0]);
        (void)close(release_pipe[0]);
        (void)close(ready_pipe[1]);
        _exit(status == 0 ? 0 : 1);
    }

    pid_t interrupter = fork();
    CHECK(46, interrupter >= 0);
    if (interrupter == 0) {
        (void)close(data_pipe[0]);
        (void)close(data_pipe[1]);
        (void)close(release_pipe[0]);
        (void)close(release_pipe[1]);
        (void)close(ready_pipe[0]);
        (void)close(ready_pipe[1]);
        _exit(delay_ms(10) == 0 ? 0 : 1);
    }

    CHECK(47, close(data_pipe[0]) == 0);
    CHECK(48, close(release_pipe[0]) == 0);
    CHECK(49, close(ready_pipe[1]) == 0);

    sig_atomic_t signals_before = sigchld_count;
    const unsigned char cancelled = CANCELLED_WRITE_BYTE;
    errno = 0;
    ssize_t count = write(data_pipe[1], &cancelled, sizeof(cancelled));
    int write_errno = errno;
    int failure = 0;
    if (count != -1) {
        failure = 50;
    } else if (write_errno != EINTR) {
        failure = 51;
    } else if (sigchld_count <= signals_before) {
        failure = 52;
    }

    const unsigned char release = 0x6d;
    if (write(release_pipe[1], &release, sizeof(release)) != sizeof(release) && failure == 0) {
        failure = 53;
    }

    unsigned char ready = 0;
    count = read_retry(ready_pipe[0], &ready, sizeof(ready), NULL);
    if (count != sizeof(ready) && failure == 0) {
        failure = 54;
    } else if (ready != 0x5c && failure == 0) {
        failure = 55;
    }

    if (failure == 0) {
        const unsigned char committed = COMMITTED_WRITE_BYTE;
        if (write(data_pipe[1], &committed, sizeof(committed)) != sizeof(committed)) {
            failure = 56;
        }
    }

    (void)close(data_pipe[1]);
    (void)close(release_pipe[1]);
    (void)close(ready_pipe[0]);
    int interrupter_succeeded = wait_success(interrupter);
    int drainer_succeeded = wait_success(drainer);
    if (failure != 0) {
        return (failure);
    }
    CHECK(57, interrupter_succeeded);
    CHECK(58, drainer_succeeded);
    return (0);
}

/*
 * A signal that interrupts a write at the head of the writers of a full pipe cancels it, and the
 * write queued behind it must then complete in the room left, without a further read.
 */
static int test_cancelled_head_write(void)
{
    alarm(CANCEL_TIMEOUT_SECONDS);

    struct sigaction action = {0};
    action.sa_handler = handle_sigusr2;
    CHECK(60, sigemptyset(&action.sa_mask) == 0);
    CHECK(61, sigaction(SIGUSR2, &action, NULL) == 0);

    int data_pipe[2];
    CHECK(62, pipe(data_pipe) == 0);
    size_t filled = 0;
    CHECK(63, fill_pipe(data_pipe[1], &filled) == 0);

    // The head write needs room for a whole chunk, and the queued write for a single byte.
    pid_t head = fork();
    CHECK(64, head >= 0);
    if (head == 0) {
        unsigned char chunk[PIPE_FILL_CHUNK_SIZE];
        memset(chunk, HEAD_WRITE_BYTE, sizeof(chunk));
        (void)close(data_pipe[0]);
        _exit((write(data_pipe[1], chunk, sizeof(chunk)) < 0 && errno == EINTR) ? 0 : 1);
    }
    CHECK(65, delay_ms(PARK_DELAY_MS) == 0);
    pid_t queued = fork();
    CHECK(66, queued >= 0);
    if (queued == 0) {
        const unsigned char value = QUEUED_WRITE_BYTE;
        (void)close(data_pipe[0]);
        _exit((write(data_pipe[1], &value, sizeof(value)) == sizeof(value)) ? 0 : 1);
    }
    CHECK(67, delay_ms(PARK_DELAY_MS) == 0);

    // Room for one byte does not let the head write proceed, and the queued write waits behind it.
    unsigned char value = 0;
    CHECK(68, read_retry(data_pipe[0], &value, sizeof(value), NULL) == sizeof(value));
    CHECK(69, kill(head, SIGUSR2) == 0);

    // Nothing reads the pipe any more, so the queued write must complete in the room left.
    CHECK(70, wait_success(queued));

    // The status of the head writer is not checked: if the signal reached it before its write
    // parked, the write parks after the queued one completed, and only this close of the last read
    // end ends it.
    CHECK(71, close(data_pipe[0]) == 0);
    (void)wait_success(head);
    CHECK(72, close(data_pipe[1]) == 0);
    alarm(0);
    return (0);
}

/*
 * With SA_RESTART, a write to a full pipe goes on waiting after a handler that made room in the
 * pipe and then called vfsd again, and completes.
 */
static int test_restarted_write_nested_rpc(void)
{
    alarm(RESTART_TIMEOUT_SECONDS);

    struct sigaction action = {0};
    action.sa_handler = handle_restart_signal;
    action.sa_flags = SA_RESTART;
    CHECK(80, sigemptyset(&action.sa_mask) == 0);
    CHECK(81, sigaction(SIGUSR1, &action, NULL) == 0);

    int data_pipe[2];
    CHECK(82, pipe(data_pipe) == 0);
    size_t filled = 0;
    CHECK(83, fill_pipe(data_pipe[1], &filled) == 0);
    restart_read_fd = data_pipe[0];
    restart_status = 0;

    pid_t parent = getpid();
    pid_t interrupter = fork();
    CHECK(84, interrupter >= 0);
    if (interrupter == 0) {
        _exit((delay_ms(RESTART_DELAY_MS) == 0 && kill(parent, SIGUSR1) == 0) ? 0 : 1);
    }

    const unsigned char value = RESTARTED_WRITE_BYTE;
    CHECK(85, write(data_pipe[1], &value, sizeof(value)) == sizeof(value));
    CHECK(86, restart_status == 1);
    CHECK(87, wait_success(interrupter));
    CHECK(88, close(data_pipe[0]) == 0);
    CHECK(89, close(data_pipe[1]) == 0);
    restart_read_fd = -1;
    alarm(0);
    return (0);
}

/*
 * With SA_RESTART, waitpid() goes on waiting after a handler that called vfsd once procd answered
 * the waitpid(), and returns the child.
 */
static int test_restarted_wait_nested_rpc(void)
{
    alarm(RESTART_TIMEOUT_SECONDS);

    struct sigaction action = {0};
    action.sa_handler = handle_restart_wait_signal;
    action.sa_flags = SA_RESTART;
    CHECK(90, sigemptyset(&action.sa_mask) == 0);
    CHECK(91, sigaction(SIGUSR1, &action, NULL) == 0);

    int probe_pipe[2];
    CHECK(92, pipe(probe_pipe) == 0);
    restart_read_fd = probe_pipe[0];
    restart_wait_status = 0;

    pid_t parent = getpid();
    pid_t child = fork();
    CHECK(93, child >= 0);
    if (child == 0) {
        _exit((delay_ms(RESTART_DELAY_MS) == 0) ? 0 : 1);
    }
    pid_t interrupter = fork();
    CHECK(94, interrupter >= 0);
    if (interrupter == 0) {
        _exit((delay_ms(RESTART_DELAY_MS / 2) == 0 && kill(parent, SIGUSR1) == 0) ? 0 : 1);
    }

    int status = 0;
    CHECK(95, waitpid(child, &status, 0) == child);
    CHECK(96, WIFEXITED(status) && WEXITSTATUS(status) == 0);
    CHECK(97, restart_wait_status == 1);
    CHECK(98, wait_success(interrupter));
    CHECK(99, close(probe_pipe[0]) == 0);
    CHECK(100, close(probe_pipe[1]) == 0);
    restart_read_fd = -1;
    alarm(0);
    return (0);
}

int main(int argc, char *argv[])
{
    (void)argc;
    (void)argv;

    struct sigaction action = {0};
    action.sa_handler = handle_sigchld;
    CHECK(1, sigemptyset(&action.sa_mask) == 0);
    CHECK(2, sigaction(SIGCHLD, &action, NULL) == 0);

    int signal_pipe[2];
    int data_pipe[2];
    int control_pipe[2];
    int ready_pipe[2];
    CHECK(30, pipe(signal_pipe) == 0);
    signal_rpc_fd = signal_pipe[1];
    CHECK(3, pipe(data_pipe) == 0);
    CHECK(4, pipe(control_pipe) == 0);
    CHECK(5, pipe(ready_pipe) == 0);

    pid_t writer = fork();
    CHECK(6, writer >= 0);
    if (writer == 0) {
        const unsigned char first_data = 0x5a;
        const unsigned char second_data = 0x6b;
        const unsigned char control = 0xc3;
        unsigned char ready = 0;

        (void)close(data_pipe[0]);
        (void)close(control_pipe[0]);
        (void)close(ready_pipe[1]);
        int status = delay_ms(50);
        if (status == 0 &&
            write(data_pipe[1], &first_data, sizeof(first_data)) != sizeof(first_data)) {
            status = -1;
        }
        if (status == 0 && read(ready_pipe[0], &ready, sizeof(ready)) != sizeof(ready)) {
            status = -1;
        }
        if (status == 0 && delay_ms(50) != 0) {
            status = -1;
        }
        if (status == 0 &&
            write(data_pipe[1], &second_data, sizeof(second_data)) != sizeof(second_data)) {
            status = -1;
        }
        if (status == 0 && write(control_pipe[1], &control, sizeof(control)) != sizeof(control)) {
            status = -1;
        }
        (void)close(data_pipe[1]);
        (void)close(control_pipe[1]);
        (void)close(ready_pipe[0]);
        _exit(status == 0 ? 0 : 1);
    }

    // Forked after the writer so that only the three closes below, and not a fork(), have to fit
    // inside this child's 10 ms fuse for the signal to land while the parent is blocked in read().
    pid_t interrupter = fork();
    CHECK(7, interrupter >= 0);
    if (interrupter == 0) {
        (void)close(data_pipe[0]);
        (void)close(data_pipe[1]);
        (void)close(control_pipe[0]);
        (void)close(control_pipe[1]);
        (void)close(ready_pipe[0]);
        (void)close(ready_pipe[1]);
        _exit(delay_ms(10) == 0 ? 0 : 1);
    }

    CHECK(8, close(data_pipe[1]) == 0);
    CHECK(9, close(control_pipe[1]) == 0);
    CHECK(10, close(ready_pipe[0]) == 0);

    unsigned char first_data = 0;
    int interrupted = 0;
    ssize_t count = read_retry(data_pipe[0], &first_data, sizeof(first_data), &interrupted);
    CHECK(11, interrupted);
    CHECK(12, sigchld_count > 0);
    CHECK(13, count == sizeof(first_data));
    CHECK(14, first_data == 0x5a);
    CHECK(31, signal_rpc_status == 1);

    unsigned char signal_data = 0;
    CHECK(32, read(signal_pipe[0], &signal_data, sizeof(signal_data)) == sizeof(signal_data));
    CHECK(33, signal_data == SIGNAL_RPC_BYTE);

    const unsigned char ready = 0xa5;
    CHECK(15, write(ready_pipe[1], &ready, sizeof(ready)) == sizeof(ready));

    unsigned char control = 0;
    count = read_retry(control_pipe[0], &control, sizeof(control), NULL);
    int failure = 0;
    if (count != sizeof(control)) {
        failure = 16;
    } else if (control != 0xc3) {
        failure = 17;
    }
    if (failure != 0) {
        sigset_t blocked;
        (void)sigemptyset(&blocked);
        (void)sigaddset(&blocked, SIGCHLD);
        (void)sigprocmask(SIG_BLOCK, &blocked, NULL);
        (void)wait_success(interrupter);
        (void)wait_success(writer);
        (void)close(data_pipe[0]);
        (void)close(control_pipe[0]);
        (void)close(ready_pipe[1]);
        return (failure);
    }

    unsigned char second_data = 0;
    count = read_retry(data_pipe[0], &second_data, sizeof(second_data), NULL);
    CHECK(18, count == sizeof(second_data));
    CHECK(19, second_data == 0x6b);

    CHECK(20, wait_success(interrupter));
    CHECK(21, wait_success(writer));
    CHECK(22, close(data_pipe[0]) == 0);
    CHECK(23, close(control_pipe[0]) == 0);
    CHECK(24, close(ready_pipe[1]) == 0);

    int write_test_status = test_blocked_write();
    if (write_test_status != 0) {
        return (write_test_status);
    }

    sigset_t blocked;
    CHECK(25, sigemptyset(&blocked) == 0);
    CHECK(26, sigaddset(&blocked, SIGCHLD) == 0);
    CHECK(27, sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    // The final fork below also detects a response left behind by this scenario.
    int cancel_test_status = test_cancelled_head_write();
    if (cancel_test_status != 0) {
        return (cancel_test_status);
    }

    // Runs with SIGCHLD blocked, so that the exit of its interrupter cannot interrupt its write.
    int restart_test_status = test_restarted_write_nested_rpc();
    if (restart_test_status != 0) {
        return (restart_test_status);
    }

    int restart_wait_test_status = test_restarted_wait_nested_rpc();
    if (restart_wait_test_status != 0) {
        return (restart_wait_test_status);
    }

    pid_t probe = fork();
    CHECK(28, probe >= 0);
    if (probe == 0) {
        _exit(0);
    }

    CHECK(29, wait_success(probe));
    signal_rpc_fd = -1;
    CHECK(34, close(signal_pipe[0]) == 0);
    CHECK(35, close(signal_pipe[1]) == 0);
    return (0);
}
