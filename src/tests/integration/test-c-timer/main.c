/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define NANOSECONDS_PER_MILLISECOND 1000000LL
#define NANOSECONDS_PER_SECOND 1000000000LL

// Number of timers that a process can have (TIMER_MAX).
#define EXPECTED_TIMER_MAX 32

// Upper bound on the wait for a timer signal, so that a lost signal fails the test.
#define SIGNAL_TIMEOUT_NS (5 * NANOSECONDS_PER_SECOND)

// Path at which the suite ELF is staged a second time in its test ramfs, and the argv[1] sentinel
// with which execv() starts it there: that image exits at once with its own status.
#define TARGET_PATH "/bin/prog"
#define EXEC_MARKER "timer-exec-target"
#define EXEC_STATUS 42

// Exit status of a child whose signal arrived before execv() stopped the helper thread, which the
// test then retries, up to EXEC_ATTEMPTS times.
#define EARLY_SIGNAL_STATUS 9
#define EXEC_ATTEMPTS 3

static volatile sig_atomic_t signal_count;
static volatile sig_atomic_t last_signo;
static volatile sig_atomic_t last_code;
static void *volatile last_value;
static timer_t volatile overrun_timer;
static volatile sig_atomic_t max_overrun;
static atomic_int worker_ready;
static atomic_int worker_done;

// State of the function that the timers that call a function (SIGEV_THREAD) call.
static pthread_t main_thread;
static _Atomic(timer_t) overrun_thread_timer;
static atomic_int thread_calls;
static atomic_int thread_running;
static atomic_int thread_overlaps;
static atomic_int thread_on_main;
static atomic_int thread_max_overrun;
static atomic_int thread_delay_ms;
static atomic_intptr_t thread_value;
static atomic_int release_idle;
static atomic_int idle_marks;
static atomic_int hold_calls;
static atomic_int detach_accepted;
static atomic_int forked_child;
static atomic_int function_returned;
static atomic_int handler_child;
static atomic_int in_handler_child;
static atomic_int holding;
static atomic_int helper_exited;
static pthread_key_t helper_key;

static void handle_timer(int signo, siginfo_t *info, void *context)
{
    (void)context;
    last_signo = signo;
    last_code = info->si_code;
    last_value = info->si_value.sival_ptr;
    if (overrun_timer != NULL) {
        int overrun = timer_getoverrun(overrun_timer);
        if (overrun > max_overrun) {
            max_overrun = overrun;
        }
    }
    signal_count++;
}

static long long now_ns(clockid_t clock_id)
{
    struct timespec now;
    assert(clock_gettime(clock_id, &now) == 0);
    return ((long long)now.tv_sec * NANOSECONDS_PER_SECOND + now.tv_nsec);
}

static struct timespec to_timespec(long long ns)
{
    struct timespec time = {
        .tv_sec = (time_t)(ns / NANOSECONDS_PER_SECOND),
        .tv_nsec = (long)(ns % NANOSECONDS_PER_SECOND),
    };
    return (time);
}

static void delay_ms(long long milliseconds)
{
    struct timespec delay = to_timespec(milliseconds * NANOSECONDS_PER_MILLISECOND);
    while (nanosleep(&delay, &delay) != 0) {
        assert(errno == EINTR);
    }
}

static void wait_for_signals(int expected)
{
    long long start = now_ns(CLOCK_MONOTONIC);
    while (signal_count < expected) {
        assert(now_ns(CLOCK_MONOTONIC) - start < SIGNAL_TIMEOUT_NS);
        delay_ms(10);
    }
}

static timer_t create_timer(clockid_t clock_id, int notify, int signo, void *value)
{
    // Set only the members that the notification method uses, as a caller may: the others hold
    // garbage.
    struct sigevent event;
    memset(&event, 0xa5, sizeof(event));
    event.sigev_notify = notify;
    if (notify == SIGEV_SIGNAL) {
        event.sigev_signo = signo;
        event.sigev_value.sival_ptr = value;
    }
    timer_t timer = NULL;
    assert(timer_create(clock_id, &event, &timer) == 0);
    assert(timer != NULL);
    return (timer);
}

static void arm_timer(timer_t timer, int flags, long long value_ns, long long interval_ns)
{
    struct itimerspec setting = {
        .it_interval = to_timespec(interval_ns),
        .it_value = to_timespec(value_ns),
    };
    assert(timer_settime(timer, flags, &setting, NULL) == 0);
}

static long long remaining_ns(timer_t timer)
{
    struct itimerspec setting;
    assert(timer_gettime(timer, &setting) == 0);
    return ((long long)setting.it_value.tv_sec * NANOSECONDS_PER_SECOND +
            setting.it_value.tv_nsec);
}

static void expect_error(int result, int error)
{
    assert(result == -1);
    assert(errno == error);
}

static void test_limits(void)
{
    assert(sysconf(_SC_TIMERS) > 0);
    assert(sysconf(_SC_TIMER_MAX) == EXPECTED_TIMER_MAX);
    assert(sysconf(_SC_DELAYTIMER_MAX) > 0);
}

static void test_invalid_arguments(void)
{
    timer_t timer = NULL;
    struct sigevent event = {0};
    struct itimerspec setting = {0};
    expect_error(timer_create(CLOCK_MONOTONIC, NULL, NULL), EFAULT);
    expect_error(timer_create(-12345, NULL, &timer), EINVAL);
    expect_error(timer_create(CLOCK_THREAD_CPUTIME_ID, NULL, &timer), ENOTSUP);
    event.sigev_notify = SIGEV_THREAD;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);
    event.sigev_notify = SIGEV_SIGNAL;
    event.sigev_signo = 0;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);
    event.sigev_signo = NSIG;
    expect_error(timer_create(CLOCK_MONOTONIC, &event, &timer), EINVAL);

    timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    expect_error(timer_settime(timer, 0, NULL, NULL), EINVAL);
    setting.it_value.tv_nsec = NANOSECONDS_PER_SECOND;
    expect_error(timer_settime(timer, 0, &setting, NULL), EINVAL);
    setting.it_value.tv_sec = -1;
    setting.it_value.tv_nsec = 0;
    expect_error(timer_settime(timer, 0, &setting, NULL), EINVAL);
    // Unknown flags are rejected, and leave the timer disarmed.
    setting.it_value.tv_sec = 1;
    expect_error(timer_settime(timer, 2, &setting, NULL), EINVAL);
    expect_error(timer_settime(timer, TIMER_ABSTIME | 2, &setting, NULL), EINVAL);
    assert(timer_gettime(timer, &setting) == 0);
    assert((setting.it_value.tv_sec == 0) && (setting.it_value.tv_nsec == 0));
    expect_error(timer_gettime(timer, NULL), EFAULT);
    assert(timer_delete(timer) == 0);
    expect_error(timer_delete(timer), EINVAL);
    expect_error(timer_gettime(timer, &setting), EINVAL);
    expect_error(timer_getoverrun(timer), EINVAL);
}

static void test_timer_limit(void)
{
    timer_t timers[EXPECTED_TIMER_MAX];
    for (int i = 0; i < EXPECTED_TIMER_MAX; i++) {
        timers[i] = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    }
    timer_t extra = NULL;
    expect_error(timer_create(CLOCK_MONOTONIC, NULL, &extra), EAGAIN);
    // The ID of a deleted timer is reused.
    assert(timer_delete(timers[3]) == 0);
    assert(timer_create(CLOCK_REALTIME, NULL, &extra) == 0);
    assert(extra == timers[3]);
    for (int i = 0; i < EXPECTED_TIMER_MAX; i++) {
        assert(timer_delete(timers[i]) == 0);
    }
}

static void test_default_notification(void)
{
    timer_t timer = NULL;
    assert(timer_create(CLOCK_REALTIME, NULL, &timer) == 0);
    int count = signal_count;
    arm_timer(timer, 0, 50 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for_signals(count + 1);
    assert(last_signo == SIGALRM);
    assert(last_code == SI_TIMER);
    assert(last_value == timer);
    assert(timer_delete(timer) == 0);
}

static void test_settime_and_gettime(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    struct itimerspec setting = {0};
    struct itimerspec old_setting;
    assert(timer_gettime(timer, &setting) == 0);
    assert(setting.it_value.tv_sec == 0 && setting.it_value.tv_nsec == 0);
    assert(setting.it_interval.tv_sec == 0 && setting.it_interval.tv_nsec == 0);

    setting.it_value.tv_sec = 20;
    setting.it_interval.tv_sec = 3;
    assert(timer_settime(timer, 0, &setting, &old_setting) == 0);
    assert(old_setting.it_value.tv_sec == 0 && old_setting.it_value.tv_nsec == 0);
    assert(timer_gettime(timer, &setting) == 0);
    assert(setting.it_interval.tv_sec == 3 && setting.it_interval.tv_nsec == 0);
    long long remaining = remaining_ns(timer);
    assert(remaining > 10 * NANOSECONDS_PER_SECOND && remaining <= 20 * NANOSECONDS_PER_SECOND);

    // A zero value disarms the timer and reports the previous setting.
    struct itimerspec disarm = {0};
    int count = signal_count;
    assert(timer_settime(timer, 0, &disarm, &old_setting) == 0);
    assert(old_setting.it_interval.tv_sec == 3);
    assert(old_setting.it_value.tv_sec >= 10 && old_setting.it_value.tv_sec <= 20);
    assert(remaining_ns(timer) == 0);
    assert(signal_count == count);
    assert(timer_delete(timer) == 0);
}

static void test_one_shot_timer(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)42);
    int count = signal_count;
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for_signals(count + 1);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)42);
    delay_ms(300);
    assert(signal_count == count + 1);
    assert(remaining_ns(timer) == 0);
    assert(timer_delete(timer) == 0);
}

static void test_absolute_timers(void)
{
    timer_t monotonic = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    timer_t realtime = create_timer(CLOCK_REALTIME, SIGEV_SIGNAL, SIGUSR1, NULL);

    // A time that has passed fires at once, before timer_settime() returns.
    int count = signal_count;
    arm_timer(monotonic, TIMER_ABSTIME, 1, 0);
    assert(signal_count == count + 1);

    long long deadline = now_ns(CLOCK_MONOTONIC) + 100 * NANOSECONDS_PER_MILLISECOND;
    arm_timer(monotonic, TIMER_ABSTIME, deadline, 0);
    wait_for_signals(count + 2);
    assert(now_ns(CLOCK_MONOTONIC) >= deadline);

    deadline = now_ns(CLOCK_REALTIME) + 100 * NANOSECONDS_PER_MILLISECOND;
    arm_timer(realtime, TIMER_ABSTIME, deadline, 0);
    wait_for_signals(count + 3);
    assert(timer_delete(monotonic) == 0);
    assert(timer_delete(realtime) == 0);
}

static void test_timer_without_notification(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    int count = signal_count;
    arm_timer(timer, 0, 200 * NANOSECONDS_PER_MILLISECOND, 0);
    long long remaining = remaining_ns(timer);
    assert(remaining > 0 && remaining <= 200 * NANOSECONDS_PER_MILLISECOND);
    delay_ms(400);
    assert(remaining_ns(timer) == 0);
    assert(signal_count == count);
    assert(timer_delete(timer) == 0);
}

static void test_periodic_timer_overruns(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    overrun_timer = timer;
    max_overrun = -1;
    int count = signal_count;
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
    delay_ms(300);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // While its signal was pending, the timer counted its other expirations as overruns.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    assert(signal_count >= count + 1);
    assert(max_overrun >= 5);
    struct itimerspec disarm = {0};
    assert(timer_settime(timer, 0, &disarm, NULL) == 0);
    overrun_timer = NULL;
    assert(timer_delete(timer) == 0);
}

static void test_timers_share_signal(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t first = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)1);
    timer_t second = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)2);
    int count = signal_count;
    arm_timer(first, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    arm_timer(second, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    delay_ms(300);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // Each timer queued a notification of its own, and they are delivered oldest first.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    wait_for_signals(count + 2);
    delay_ms(100);
    assert(signal_count == count + 2);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)2);
    assert(timer_delete(first) == 0);
    assert(timer_delete(second) == 0);
}

static void test_interrupt_sleep(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    struct timespec delay = {.tv_sec = 5};
    long long start = now_ns(CLOCK_MONOTONIC);
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    errno = 0;
    assert(nanosleep(&delay, NULL) == -1);
    assert(errno == EINTR);
    assert(now_ns(CLOCK_MONOTONIC) - start < 3 * NANOSECONDS_PER_SECOND);
    assert(timer_delete(timer) == 0);
}

static void test_default_job_control_keeps_sleep(void)
{
    // A default SIGTSTP stops the process and a default SIGCONT continues it, as kill() does:
    // neither interrupts the sleep. SIGCONT is periodic, so that it continues the process even if
    // it expires along with SIGTSTP, which then takes effect after it. SIGCONT is armed first, so
    // that SIGTSTP cannot stop the process before the timer that continues it is armed.
    timer_t stop = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGTSTP, NULL);
    timer_t cont = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGCONT, NULL);
    struct timespec delay = to_timespec(500 * NANOSECONDS_PER_MILLISECOND);
    arm_timer(cont, 0, 100 * NANOSECONDS_PER_MILLISECOND, 50 * NANOSECONDS_PER_MILLISECOND);
    arm_timer(stop, 0, 50 * NANOSECONDS_PER_MILLISECOND, 0);
    assert(nanosleep(&delay, NULL) == 0);
    assert(timer_delete(stop) == 0);
    assert(timer_delete(cont) == 0);
}

static void *unmasked_sleeper(void *arg)
{
    (void)arg;
    sigset_t unblocked;
    assert(sigemptyset(&unblocked) == 0);
    assert(sigaddset(&unblocked, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_UNBLOCK, &unblocked, NULL) == 0);
    atomic_store(&worker_ready, 1);
    struct timespec delay = {.tv_sec = 5};
    assert(nanosleep(&delay, NULL) == -1);
    assert(errno == EINTR);
    atomic_store(&worker_done, 1);
    return (NULL);
}

static void test_masked_runnable_sibling(void)
{
    sigset_t blocked;
    sigset_t old_mask;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_BLOCK, &blocked, &old_mask) == 0);
    pthread_t thread;
    assert(pthread_create(&thread, NULL, unmasked_sleeper, NULL) == 0);
    while (!atomic_load(&worker_ready)) {
        assert(sched_yield() == 0);
    }
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR1, NULL);
    long long start = now_ns(CLOCK_MONOTONIC);
    // The timer is periodic, so that a later expiration interrupts the sleep even if the first one
    // arrives before the thread starts sleeping.
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 100 * NANOSECONDS_PER_MILLISECOND);
    // Keep the process runnable while only its sleeping thread can take the timer signal.
    while (!atomic_load(&worker_done)) {
        assert(now_ns(CLOCK_MONOTONIC) - start < SIGNAL_TIMEOUT_NS);
    }
    assert(timer_delete(timer) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(pthread_sigmask(SIG_SETMASK, &old_mask, NULL) == 0);
}

static void test_fork_does_not_inherit_timers(void)
{
    timer_t timer = create_timer(CLOCK_MONOTONIC, SIGEV_NONE, 0, NULL);
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_SECOND, 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        struct itimerspec setting;
        _exit((timer_gettime(timer, &setting) == -1 && errno == EINVAL) ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(remaining_ns(timer) > 0);
    assert(timer_delete(timer) == 0);
}

// Spins until the calling process has consumed `ns` more nanoseconds of CPU time.
static void spin_cpu_time(long long ns)
{
    long long start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    while (now_ns(CLOCK_PROCESS_CPUTIME_ID) - start < ns) {
    }
}

static void test_cpu_time_clocks(void)
{
    // Timers measure the CPU-time clock of the calling process, whichever identifier names it, but
    // neither the CPU-time clocks of threads nor those of other processes.
    clockid_t own = 0;
    clockid_t thread = 0;
    timer_t timer = NULL;
    assert(clock_getcpuclockid(getpid(), &own) == 0);
    assert(pthread_getcpuclockid(pthread_self(), &thread) == 0);
    expect_error(timer_create(thread, NULL, &timer), ENOTSUP);
    timer = create_timer(own, SIGEV_NONE, 0, NULL);
    assert(timer_delete(timer) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        _exit((timer_create(own, NULL, &timer) == -1 && errno == ENOTSUP) ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    // A time of the CPU-time clock that has passed fires at once, before timer_settime() returns.
    timer = create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)7);
    int count = signal_count;
    arm_timer(timer, TIMER_ABSTIME, 1, 0);
    assert(signal_count == count + 1);
    assert(timer_delete(timer) == 0);
}

static void test_cpu_time_timer(void)
{
    timer_t timer =
        create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, (void *)(intptr_t)7);
    int count = signal_count;
    arm_timer(timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);

    // The process consumes no CPU time while it sleeps, so the timer neither fires nor elapses.
    delay_ms(300);
    assert(signal_count == count);
    long long start = now_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long remaining = remaining_ns(timer);
    assert(remaining > 0 && remaining <= 100 * NANOSECONDS_PER_MILLISECOND);

    // The timer fires once the process has consumed the rest of its CPU time.
    while (signal_count == count) {
        assert(now_ns(CLOCK_PROCESS_CPUTIME_ID) - start < SIGNAL_TIMEOUT_NS);
    }
    assert(now_ns(CLOCK_PROCESS_CPUTIME_ID) - start >= remaining);
    assert(last_signo == SIGUSR1);
    assert(last_code == SI_TIMER);
    assert(last_value == (void *)(intptr_t)7);
    assert(remaining_ns(timer) == 0);
    assert(timer_delete(timer) == 0);
}

static void test_periodic_cpu_time_timer_overruns(void)
{
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);

    timer_t timer = create_timer(CLOCK_PROCESS_CPUTIME_ID, SIGEV_SIGNAL, SIGUSR1, NULL);
    overrun_timer = timer;
    max_overrun = -1;
    int count = signal_count;
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
    spin_cpu_time(300 * NANOSECONDS_PER_MILLISECOND);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(signal_count == count);

    // While its signal was pending, the timer counted its other expirations as overruns.
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    assert(signal_count >= count + 1);
    assert(max_overrun >= 5);
    struct itimerspec disarm = {0};
    assert(timer_settime(timer, 0, &disarm, NULL) == 0);
    overrun_timer = NULL;
    assert(timer_delete(timer) == 0);
}

// Records a call of a timer function, waiting while hold_calls is set, then for thread_delay_ms.
static void count_call(union sigval value)
{
    if (atomic_fetch_add(&thread_running, 1) != 0) {
        atomic_fetch_add(&thread_overlaps, 1);
    }
    if (pthread_equal(pthread_self(), main_thread)) {
        atomic_store(&thread_on_main, 1);
    }
    atomic_store(&thread_value, (intptr_t)value.sival_ptr);
    timer_t overrun_timer = atomic_load(&overrun_thread_timer);
    if (overrun_timer != NULL) {
        int overrun = timer_getoverrun(overrun_timer);
        if (overrun > atomic_load(&thread_max_overrun)) {
            atomic_store(&thread_max_overrun, overrun);
        }
    }
    while (atomic_load(&hold_calls)) {
        delay_ms(1);
    }
    int delay = atomic_load(&thread_delay_ms);
    if (delay > 0) {
        delay_ms(delay);
    }
    atomic_fetch_sub(&thread_running, 1);
    atomic_fetch_add(&thread_calls, 1);
}

static timer_t create_thread_timer(void (*function)(union sigval), void *value,
                                   pthread_attr_t *attributes)
{
    // Set only the members that SIGEV_THREAD uses, as a caller may: the others hold garbage.
    struct sigevent event;
    memset(&event, 0xa5, sizeof(event));
    event.sigev_notify = SIGEV_THREAD;
    event.sigev_notify_function = function;
    event.sigev_notify_attributes = attributes;
    event.sigev_value.sival_ptr = value;
    timer_t timer = NULL;
    assert(timer_create(CLOCK_MONOTONIC, &event, &timer) == 0);
    assert(timer != NULL);
    return (timer);
}

static void wait_for(atomic_int *counter, int expected)
{
    long long start = now_ns(CLOCK_MONOTONIC);
    while (atomic_load(counter) < expected) {
        assert(now_ns(CLOCK_MONOTONIC) - start < SIGNAL_TIMEOUT_NS);
        delay_ms(10);
    }
}

static void mark_idle(union sigval value)
{
    (void)value;
    atomic_fetch_add(&idle_marks, 1);
}

static void wait_until_idle(void)
{
    // The helper runs the functions in turn: it ran those that it took once it runs a later one.
    int marks = atomic_load(&idle_marks);
    timer_t marker = create_thread_timer(mark_idle, NULL, NULL);
    arm_timer(marker, 0, NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&idle_marks, marks + 1);
    assert(timer_delete(marker) == 0);
}

static void disarm_and_delete(timer_t timer)
{
    struct itimerspec disarm = {0};
    assert(timer_settime(timer, 0, &disarm, NULL) == 0);
    assert(timer_delete(timer) == 0);
}

static void test_thread_notification(void)
{
    // A timer calls its function with its value on another thread, and posts no signal. The
    // attributes of that thread are accepted.
    pthread_attr_t attributes;
    assert(pthread_attr_init(&attributes) == 0);
    timer_t timer = create_thread_timer(count_call, (void *)(intptr_t)42, &attributes);
    assert(pthread_attr_destroy(&attributes) == 0);
    int count = signal_count;
    int calls = atomic_load(&thread_calls);
    arm_timer(timer, 0, 50 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&thread_calls, calls + 1);
    assert(atomic_load(&thread_value) == 42);
    delay_ms(200);
    assert(atomic_load(&thread_calls) == calls + 1);

    // A periodic timer calls its function on each expiration.
    arm_timer(timer, 0, 20 * NANOSECONDS_PER_MILLISECOND, 20 * NANOSECONDS_PER_MILLISECOND);
    wait_for(&thread_calls, calls + 4);
    disarm_and_delete(timer);
    wait_until_idle();
    assert(signal_count == count);
    assert(atomic_load(&thread_on_main) == 0);
}

static void test_thread_notification_overruns(void)
{
    // The functions run one at a time: the expirations of a periodic timer that elapse while its
    // function runs count as overruns of the timer.
    timer_t timer = create_thread_timer(count_call, NULL, NULL);
    atomic_store(&overrun_thread_timer, timer);
    atomic_store(&thread_max_overrun, -1);
    atomic_store(&thread_delay_ms, 100);
    int calls = atomic_load(&thread_calls);
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
    wait_for(&thread_calls, calls + 3);
    atomic_store(&thread_delay_ms, 0);
    disarm_and_delete(timer);
    wait_until_idle();
    atomic_store(&overrun_thread_timer, NULL);
    assert(atomic_load(&thread_max_overrun) >= 5);
    assert(atomic_load(&thread_overlaps) == 0);
}

static void test_thread_timer_delete(void)
{
    // Deleting a timer discards its notification, which waits while the function of another timer
    // runs.
    timer_t slow = create_thread_timer(count_call, NULL, NULL);
    timer_t deleted = create_thread_timer(count_call, NULL, NULL);
    atomic_store(&hold_calls, 1);
    int calls = atomic_load(&thread_calls);
    arm_timer(slow, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&thread_running, 1);
    arm_timer(deleted, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    delay_ms(100);
    assert(timer_delete(deleted) == 0);
    atomic_store(&hold_calls, 0);
    wait_until_idle();
    assert(atomic_load(&thread_calls) == calls + 1);
    assert(timer_delete(slow) == 0);
}

static void test_thread_timer_fork(void)
{
    // A child of fork() has no timers and no helper thread: its own timer starts one.
    timer_t timer = create_thread_timer(count_call, NULL, NULL);
    arm_timer(timer, 0, 20 * NANOSECONDS_PER_MILLISECOND, 20 * NANOSECONDS_PER_MILLISECOND);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        struct itimerspec setting;
        if ((timer_gettime(timer, &setting) != -1) || (errno != EINVAL)) {
            _exit(1);
        }
        int calls = atomic_load(&thread_calls);
        timer_t own = create_thread_timer(count_call, NULL, NULL);
        arm_timer(own, 0, 20 * NANOSECONDS_PER_MILLISECOND, 0);
        wait_for(&thread_calls, calls + 1);
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    disarm_and_delete(timer);
    wait_until_idle();
}

static void *idle_thread(void *arg)
{
    (void)arg;
    while (!atomic_load(&release_idle)) {
        assert(sched_yield() == 0);
    }
    return (NULL);
}

// Function of a timer that unblocks SIGUSR1, which must not stay unblocked once it returns.
static void unblock_call(union sigval value)
{
    sigset_t unblocked;
    assert(sigemptyset(&unblocked) == 0);
    assert(sigaddset(&unblocked, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_UNBLOCK, &unblocked, NULL) == 0);
    count_call(value);
}

// Function of a timer that ends the thread that runs it.
static void exit_call(union sigval value)
{
    count_call(value);
    pthread_exit(NULL);
}

static void test_thread_timer_keeps_signals_blocked(void)
{
    // The functions run with every signal blocked, even after one of them unblocked a signal: a
    // signal that the other threads block stays pending.
    sigset_t blocked;
    sigset_t pending;
    assert(sigemptyset(&blocked) == 0);
    assert(sigaddset(&blocked, SIGUSR1) == 0);
    assert(sigprocmask(SIG_BLOCK, &blocked, NULL) == 0);
    timer_t timer = create_thread_timer(unblock_call, NULL, NULL);
    int calls = atomic_load(&thread_calls);
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&thread_calls, calls + 1);
    wait_until_idle();
    int count = signal_count;
    assert(kill(getpid(), SIGUSR1) == 0);
    delay_ms(100);
    assert(signal_count == count);
    assert(sigpending(&pending) == 0);
    assert(sigismember(&pending, SIGUSR1) == 1);
    assert(sigprocmask(SIG_UNBLOCK, &blocked, NULL) == 0);
    assert(signal_count == count + 1);
    assert(timer_delete(timer) == 0);
}

static void test_thread_timer_function_exits(void)
{
    // A function that calls pthread_exit() ends only itself: the functions of the other timers
    // still run.
    timer_t exiting = create_thread_timer(exit_call, NULL, NULL);
    timer_t periodic = create_thread_timer(count_call, NULL, NULL);
    int calls = atomic_load(&thread_calls);
    arm_timer(exiting, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&thread_calls, calls + 1);
    arm_timer(periodic, 0, 20 * NANOSECONDS_PER_MILLISECOND, 20 * NANOSECONDS_PER_MILLISECOND);
    wait_for(&thread_calls, calls + 3);
    disarm_and_delete(periodic);
    assert(timer_delete(exiting) == 0);
    wait_until_idle();
}

static void test_thread_timer_helper_finishes(void)
{
    // Once the last timer that calls a function is deleted, the helper thread finishes, so that it
    // does not keep a process alive once its other threads exited.
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        int calls = atomic_load(&thread_calls);
        timer_t timer = create_thread_timer(count_call, NULL, NULL);
        arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
        wait_for(&thread_calls, calls + 1);
        if (timer_delete(timer) != 0) {
            _exit(1);
        }
        pthread_exit(NULL);
    }
    int status = 0;
    pid_t reaped = 0;
    long long start = now_ns(CLOCK_MONOTONIC);
    while ((reaped = waitpid(child, &status, WNOHANG)) == 0) {
        if (now_ns(CLOCK_MONOTONIC) - start >= SIGNAL_TIMEOUT_NS) {
            // The helper kept the child alive.
            assert(kill(child, SIGKILL) == 0);
            reaped = waitpid(child, &status, 0);
            break;
        }
        delay_ms(10);
    }
    assert(reaped == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void test_thread_timer_exec(void)
{
    // execv() stops the helper thread of the timers that call a function, which would keep the
    // image of the process from being replaced, and starts it again if the image is not replaced.
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        char *argv[] = {"prog", EXEC_MARKER, NULL};
        timer_t timer = create_thread_timer(count_call, NULL, NULL);
        int calls = atomic_load(&thread_calls);
        arm_timer(timer, 0, 20 * NANOSECONDS_PER_MILLISECOND, 20 * NANOSECONDS_PER_MILLISECOND);
        wait_for(&thread_calls, calls + 1);

        // A missing image, then another thread, keeps the image from being replaced.
        pthread_t thread;
        assert(pthread_create(&thread, NULL, idle_thread, NULL) == 0);
        expect_error(execv("/bin/missing", argv), ENOENT);
        expect_error(execv(TARGET_PATH, argv), EPERM);
        calls = atomic_load(&thread_calls);
        wait_for(&thread_calls, calls + 1);
        atomic_store(&release_idle, 1);
        assert(pthread_join(thread, NULL) == 0);

        (void)execv(TARGET_PATH, argv);
        _exit(1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXEC_STATUS);
}

// Function of a timer that tries to detach the thread that runs it.
static void detach_call(union sigval value)
{
    if (pthread_detach(pthread_self()) != EINVAL) {
        atomic_fetch_add(&detach_accepted, 1);
    }
    count_call(value);
}

static void test_thread_timer_detach(void)
{
    // A function cannot detach the helper thread that runs it, which the library waits for: the
    // timers and execv() keep working.
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        char *argv[] = {"prog", EXEC_MARKER, NULL};
        timer_t timer = create_thread_timer(detach_call, NULL, NULL);
        int calls = atomic_load(&thread_calls);
        arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 10 * NANOSECONDS_PER_MILLISECOND);
        wait_for(&thread_calls, calls + 3);
        if (atomic_load(&detach_accepted) != 0) {
            _exit(2);
        }
        disarm_and_delete(timer);
        (void)execv(TARGET_PATH, argv);
        _exit((errno == EPERM) ? 3 : 1);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXEC_STATUS);
}

// Thread that a function starts in a child of fork(), which calls execv() once the function
// returned, while the copy of the helper thread that ran the function exits.
static void *exec_after_function(void *arg)
{
    (void)arg;
    char *argv[] = {"prog", EXEC_MARKER, NULL};
    while (!atomic_load(&function_returned)) {
        delay_ms(1);
    }
    for (int attempt = 0; attempt < 5; attempt++) {
        delay_ms(100);
        (void)execv(TARGET_PATH, argv);
    }
    _exit((errno == EPERM) ? 3 : 1);
}

// Function of a timer that forks: in the child, it starts a thread that calls execv(), and returns.
static void fork_call(union sigval value)
{
    pid_t child = fork();
    if (child == 0) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, exec_after_function, NULL) != 0) {
            _exit(2);
        }
        atomic_store(&function_returned, 1);
        return;
    }
    atomic_store(&forked_child, (child > 0) ? child : -1);
    count_call(value);
}

static void test_thread_timer_function_forks(void)
{
    // A function that forks leaves a copy of the helper thread in the child, which exits once the
    // function returns there: another thread of the child can then replace its image.
    timer_t timer = create_thread_timer(fork_call, NULL, NULL);
    arm_timer(timer, 0, 10 * NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&forked_child, 1);
    pid_t child = atomic_load(&forked_child);
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXEC_STATUS);
    assert(timer_delete(timer) == 0);
    wait_until_idle();
}

// Destructor of the thread-specific data of the helper thread, which records that it exited.
static void mark_helper_exited(void *value)
{
    (void)value;
    atomic_store(&helper_exited, 1);
}

// Function of a timer that holds the helper thread until SIGUSR2 is pending, which it is once
// execv() stops the helper, as every thread then blocks it: the handler of the signal runs once
// execv() joined the helper.
static void hold_until_signal(union sigval value)
{
    (void)value;
    assert(pthread_setspecific(helper_key, &helper_exited) == 0);
    atomic_store(&holding, 1);
    long long start = now_ns(CLOCK_MONOTONIC);
    sigset_t pending;
    do {
        if (now_ns(CLOCK_MONOTONIC) - start >= SIGNAL_TIMEOUT_NS) {
            _exit(8);
        }
        delay_ms(1);
        assert(sigpending(&pending) == 0);
    } while (sigismember(&pending, SIGUSR2) != 1);
}

// Handler of a signal that creates a timer that calls a function, once execv() stopped the helper.
static void create_thread_timer_on_signal(int signo, siginfo_t *info, void *context)
{
    (void)signo;
    (void)info;
    (void)context;
    if (!atomic_load(&helper_exited)) {
        _exit(EARLY_SIGNAL_STATUS);
    }
    struct sigevent event = {0};
    event.sigev_notify = SIGEV_THREAD;
    event.sigev_notify_function = count_call;
    timer_t timer = NULL;
    if (timer_create(CLOCK_MONOTONIC, &event, &timer) != 0) {
        _exit(4);
    }
}

// Handler of a signal that forks once execv() stopped the helper: the child creates a timer that
// calls a function, and both processes then go on with the execv() call that the signal
// interrupted. The parent first starts another thread, so that its own execv() fails and it waits
// for the child.
static void fork_on_signal(int signo, siginfo_t *info, void *context)
{
    if (!atomic_load(&helper_exited)) {
        _exit(EARLY_SIGNAL_STATUS);
    }
    pid_t child = fork();
    if (child == 0) {
        atomic_store(&in_handler_child, 1);
        create_thread_timer_on_signal(signo, info, context);
        return;
    }
    pthread_t thread;
    if ((child < 0) || (pthread_create(&thread, NULL, idle_thread, NULL) != 0)) {
        _exit(5);
    }
    atomic_store(&handler_child, child);
}

// Calls execv() while the helper thread holds a function until SIGUSR2, which a timer posts
// meanwhile, is pending: the handler of the signal then runs once execv() joined the helper, and
// before the image is replaced.
static void exec_with_signal(void (*handler)(int, siginfo_t *, void *))
{
    char *argv[] = {"prog", EXEC_MARKER, NULL};
    struct sigaction action = {0};
    action.sa_sigaction = handler;
    action.sa_flags = SA_SIGINFO;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR2, &action, NULL) == 0);
    assert(pthread_key_create(&helper_key, mark_helper_exited) == 0);
    timer_t holder = create_thread_timer(hold_until_signal, NULL, NULL);
    arm_timer(holder, 0, NANOSECONDS_PER_MILLISECOND, 0);
    wait_for(&holding, 1);
    timer_t signal_timer = create_timer(CLOCK_MONOTONIC, SIGEV_SIGNAL, SIGUSR2, NULL);
    arm_timer(signal_timer, 0, 100 * NANOSECONDS_PER_MILLISECOND, 0);
    (void)execv(TARGET_PATH, argv);
}

// Runs an attempt in a child, again while its signal arrived before execv() stopped the helper
// thread, and returns the status of the last child.
static int run_exec_attempts(void (*attempt)(void))
{
    int status = 0;
    for (int i = 0; i < EXEC_ATTEMPTS; i++) {
        pid_t child = fork();
        assert(child >= 0);
        if (child == 0) {
            attempt();
            _exit(1);
        }
        assert(waitpid(child, &status, 0) == child);
        if (!WIFEXITED(status) || (WEXITSTATUS(status) != EARLY_SIGNAL_STATUS)) {
            break;
        }
    }
    return (status);
}

static void exec_signal_attempt(void)
{
    exec_with_signal(create_thread_timer_on_signal);
    _exit((errno == EPERM) ? 3 : 1);
}

static void test_thread_timer_exec_signal(void)
{
    // No helper thread starts while execv() runs: a signal handler that creates a timer that calls
    // a function once execv() stopped the helper does not keep the image from being replaced.
    int status = run_exec_attempts(exec_signal_attempt);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == EXEC_STATUS);
}

static void exec_signal_fork_attempt(void)
{
    exec_with_signal(fork_on_signal);
    if (atomic_load(&in_handler_child)) {
        _exit((errno == EPERM) ? 3 : 1);
    }
    int status = 0;
    pid_t grandchild = atomic_load(&handler_child);
    if ((errno != EPERM) || (grandchild <= 0) ||
        (waitpid(grandchild, &status, 0) != grandchild)) {
        _exit(6);
    }
    _exit((WIFEXITED(status) && (WEXITSTATUS(status) == EXEC_STATUS)) ? 0 : 7);
}

static void test_thread_timer_exec_signal_fork(void)
{
    // A signal handler that forks once execv() stopped the helper thread leaves the child in that
    // execv() call: a timer that calls a function, which the handler creates there, starts no
    // helper either, so that the image of the child is replaced.
    int status = run_exec_attempts(exec_signal_fork_attempt);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

int main(int argc, char *argv[])
{
    // The image that execv() starts in test_thread_timer_exec() exits at once.
    if ((argc > 1) && (strcmp(argv[1], EXEC_MARKER) == 0)) {
        return (EXEC_STATUS);
    }
    main_thread = pthread_self();

    struct sigaction action = {0};
    action.sa_sigaction = handle_timer;
    action.sa_flags = SA_SIGINFO;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGALRM, &action, NULL) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);

    test_limits();
    test_invalid_arguments();
    test_timer_limit();
    test_default_notification();
    test_settime_and_gettime();
    test_one_shot_timer();
    test_absolute_timers();
    test_timer_without_notification();
    test_periodic_timer_overruns();
    test_timers_share_signal();
    test_interrupt_sleep();
    test_default_job_control_keeps_sleep();
    test_masked_runnable_sibling();
    test_fork_does_not_inherit_timers();
    test_cpu_time_clocks();
    test_cpu_time_timer();
    test_periodic_cpu_time_timer_overruns();
    test_thread_notification();
    test_thread_notification_overruns();
    test_thread_timer_delete();
    test_thread_timer_keeps_signals_blocked();
    test_thread_timer_function_exits();
    test_thread_timer_fork();
    test_thread_timer_helper_finishes();
    test_thread_timer_exec();
    test_thread_timer_detach();
    test_thread_timer_function_forks();
    test_thread_timer_exec_signal();
    test_thread_timer_exec_signal_fork();
    return (0);
}
