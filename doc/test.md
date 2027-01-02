# Testing Nanvix

> ℹ️ The instructions in this document assume that you already know how to build
Nanvix. For more information on how to build Nanvix, please refer to the
[build.md](build.md) document.

This document guides you through testing Nanvix.

## Table of Contents

- [Table of Contents](#table-of-contents)
- [Running Full CI Pipeline](#running-full-ci-pipeline)
- [Running Unit Tests](#running-unit-tests)
- [Running System Integration Tests (MicroVM Only)](#running-system-integration-tests-microvm-only)
  - [Test Modes](#test-modes)
- [Running All Tests](#running-all-tests)
- [Measuring Coverage](#measuring-coverage)
- [Test Layout](#test-layout)
  - [Rules](#rules)
  - [Writing Unit Tests](#writing-unit-tests)
  - [Checking the Layout](#checking-the-layout)
  - [Allowlist](#allowlist)
  - [Flagging Changes to Existing Tests](#flagging-changes-to-existing-tests)

## Running Full CI Pipeline

```bash
./scripts/pipeline.sh
```

## Running Unit Tests

> ℹ️ This runs unit tests with the default build parameters. Check the
[build.md](build.md) document for more information on how to change default
build parameters.

```bash
./z build -- run-unit-tests
```

The unit tests of guest code run on the host: those of the guest libraries in
`ALL_GUEST_RUST_LIBS_TEST_LIST` (`build/make/lists/guest-rust-libs-test-list.mk`), built with their
`std` feature, and those of every guest daemon in `ALL_GUEST_DAEMONS`
(`build/make/lists/guest-daemons.mk`), built without their guest runtime (`test-guest-daemons`).
`lint-check` lints this test code on the host too.

Of the host tools in `ALL_HOST_UTILS` (`Makefile`), `run-unit-tests` runs the unit tests of
`mkramfs`. `test-host-binaries-<tool>` runs the unit tests of any of them, for example
`./z build -- test-host-binaries-mkramfs`.

On Linux, of the unit tests of the User VM, `run-unit-tests` runs only those of its GDB server
(`test-uservm-gdb`), because the tests of its KVM backend need a KVM device (`/dev/kvm`). Run all
the unit tests of the User VM on a host with KVM with the following command, which
`./z build -- test` also runs:

```bash
./z build -- test-uservm
```

In CI, the Build jobs run `run-unit-tests`, as they have no KVM device, and the Test Extras job runs
`test-uservm` once per run that builds release (x86, release): in the merge queue, nightly, and on
manual runs, but not on pull requests, which build debug only. On Windows, `run-unit-tests` runs all
the unit tests of the User VM.

## Running System Integration Tests (MicroVM Only)

> ℹ️ System integration tests are available on `microvm` machines on both Linux and Windows.

The system integration tests can be run directly using:

```bash
# Linux
./z build -- run-nanvix-tests
```

```powershell
# Windows
.\z.ps1 build -- run-nanvix-tests
```

Both hosts use [test-standalone.toml](../test/test-standalone.toml), with identical HTTP and
terminal test coverage. When omitted, the runner selects the native `nanvixd` binary
(`./bin/nanvixd.elf` on Linux, `./bin/nanvixd.exe` on Windows), temporary directory (`/tmp` or
`.`), and stream collection timeout (300 or 600 seconds, respectively). Explicit runner values
still override these defaults.

`nanvix-test` logs the name of each test as it starts, and its outcome and duration once it ends,
at the `info` level. The `run-nanvix-tests` and `run-posix-tests` targets show these lines at every
`LOG_LEVEL`: when it is quieter than `info`, they raise the level of `nanvix-test` alone
(`RUST_LOG=error,nanvix_test=info`), so `nanvixd`, which inherits `RUST_LOG`, still logs at the
level of the build.

Each test has a time limit, which covers all of its iterations: 9 minutes on Linux and 11 on
Windows, in debug and release builds alike, unless the test sets its own (`time_limit_ms`). When a
test runs out of time, `nanvix-test` stops it as it does on Ctrl+C: its executor drops it, which
stops and reaps its `nanvixd`, and with it the User VM, and the terminal executor writes the output
that it collected to the log files of the test. `nanvix-test` then reports the test
(`main(): test timed out (name=...)`) and goes on with the other tests, which do not overwrite its
logs (tests that share a program get a log directory each), and fails once they ran. The slowest
tests take about 2 minutes, and most take seconds. Each default exceeds the stream collection
timeout of the host, after which the terminal executor retries a run that wedged, by enough for
most tests to run again, and leaves the other tests of a CI shard the time to run before their
step times out. A test whose run would take most of the stream collection timeout runs in parts
instead, as `posix/test-c-fork-locks` does (see below), so that a slower runner does not make it
time out.

Tests can specify `hosts = ["linux"]` or `hosts = ["windows"]`; omitting `hosts` runs the test
on both. Host filtering happens before listing and sharding, and skipped entries are logged.
Empty lists and unknown host names are errors. Only the Unix signal tests and the KVM-specific
snapshot-save-exit test are Linux-only; HTTP and terminal tests have no host restrictions.

The `http` executor reads the output of a workload that uses the gateway socket up to the first copy
of `expected_output`, which tolerates output before and after it. A test that sets
`exact_output = true` reads the gateway until it closes, as the workload exits, and its whole output
must be `expected_output`: a copy of the input that the console echoes, for example, fails it. A
test whose standard streams use host endpoints (`expected_error`) checks its output exactly anyway.
An `http` test gets a console that passes its input as a pipe does, as `NEW` makes it by default,
unless it sets `terminal = true`, which asks for a terminal (line editing, echo, and
terminal-generated signals). Other executors reject the key, even when it is `false`. The mode takes
effect through `vfsd`: a bare ELF program reads the console as it is either way. With `snapshot`,
only the restoring requests of a test that sets it ask for a terminal, which a VM restored after
`vfsd` subscribed ignores, as it keeps the pipe of the run that took the snapshot.

A test of the `http` executor that sets `snapshot = true` first runs its program with `--snapshot`,
under a `nanvixd` whose kernel takes the snapshot that the program requests, as the
`snapshot-restore` executor does, and then restores that snapshot in each iteration, under a
`nanvixd` started with `-snapshot`: the restored program gets the input of the test through the
`NEW` request that restores it, and must produce its expected output and exit code.

The `session` executor boots its program, a `session-init` image, in a User VM of `nanvix-test`,
with the image that `extra_nanvixd_args` names, which must be `"-ramfs <image>"` and nothing else,
and runs a fixed scenario of its `/hello` and `/target`: its tests set no arguments, environment,
input, expected output, or expected exit code. As the VM runs in `nanvix-test`, rather than under a
`nanvixd` that it could reap, an iteration that ends or runs out of time asks it to stop and waits
for it: if it does not stop in time, the test fails, and `nanvix-test` stops the run, without the
other tests, which the VM could disturb. A scenario that fails before the time limit expires, or an
output that the teardown fails to collect or save, fails the test, even if the limit expires as its
VM stops.

In CI, the Windows test jobs do not get the whole `bin/` directory of the build: they get
`nanvix-test.exe`, `nanvixd.exe`, `kernel.elf`, `hello-rust-nostd.elf`, and the files and
directories that `test-standalone.toml` and `test-posix-windows.toml` name as `./bin/<name>`. Name
everything that a test reads from `bin/` this way, or the test fails in these jobs.

When an integration test job fails in CI, it uploads its logs as an artifact
(`nanvix-integration-logs-*` on Linux, `nanvix-windows-integration-logs-*` on Windows), with the
logs of each test under `logs/<timestamp>/<executor>/`. The test steps of these jobs time out before
the jobs do, so that a test that hangs fails its step and the logs of the tests that ran, the one
that hung included, are still uploaded: a job that reaches its own timeout is cancelled, and its
upload step may not run. `nanvixd` writes its log to the directory of the test as
`nanvixd_<date>.log`, which is renamed once the test passes, so that name marks the test that
failed or hung.

The POSIX C suites use `test/test-posix.toml` and `test/test-posix-windows.toml`.
The `posix/test-c-pty` suite opens pseudo-terminal pairs with `openpty()`, which must apply the
terminal attributes and the window size that it is passed, and must leave no descriptor open when it
fails, and with `posix_openpt()`, `grantpt()`, `unlockpt()`, and `ptsname()`, which reject
descriptors that are not masters, and with the `TIOCGPTN` and `TIOCSPTLCK` requests behind them. It
checks that both ends are terminals that `ttyname()`, `stat()`, and `/dev/pts` name, that data flows
both ways with echo and canonical lines, that each pair has terminal attributes and a window size of
its own, which its master reaches, and that `poll()`, non-blocking descriptors, and the bound of the
output of a slave behave as for a pipe. A write of another process or a signal must end a blocked
read of a slave. Reading an end-of-file that `VEOF` queued must make room for a blocked write, and a
blocked write must report the bytes that it wrote once the master closes. Closing the slave must
fail the reads of the master once its output is drained, but not its writes, whose input waits for
the next slave, and closing the master must hang the slave up without `SIGHUP`. `TIOCSCTTY` and
`tcgetpgrp()` must fail on a slave, and its signal characters must signal no process. A closed pair
must leave `/dev/tty`, `/dev/console`, and another pair working, and its index must be reused.
The `posix/test-c-pthread-kill` suite checks null-signal probes, direct error returns without
changing `errno`, self-delivery, and delivery only to the named thread. It also checks that
duplicate blocked signals coalesce, are visible only in the target's pending set, and interrupt
`sigsuspend()` when unblocked.
The `posix/test-c-pthread-cancel` suite checks that the application can neither catch, block, nor
send the signal that the C library reserves for cancellation requests (32): `sigaction()`,
`signal()`, `kill()`, `raise()`, `pthread_kill()`, `timer_create()`, `sigaddset()` and `sigdelset()`
reject it, `sigfillset()` leaves it out, and a mask that the application fills by hand does not
block it. A signal that a handler installed without `SA_RESTART` catches must not make
`pthread_mutex_lock()` or `pthread_join()` fail with `EINTR`, and makes `pthread_cond_wait()` return
zero, with the mutex held, as on a spurious wakeup. The suite cancels threads in
`pthread_testcancel()`, with the request pending when the thread gets there or coming while it loops
there, and a thread that spins with the asynchronous cancellation type: each runs its cleanup
handlers, the most recent first, then the destructors of its thread-specific data, and
`pthread_join()` reports `PTHREAD_CANCELED`. So does a thread that a cleanup handler creates while
its creator acts upon a request with the asynchronous type, which must not inherit the reserved
signal blocked. A thread that disabled cancellation keeps the request pending, gets no signal that
interrupts its sleep, and acts upon the request once it enables cancellation again. A thread that
returns with a request pending exits with the status that it returns, as its destructors act upon
no request.
`pthread_cancel()` fails with `ESRCH` for an unknown thread and leaves the exit status of a finished
thread alone, the child of `fork()` does not inherit the request pending for the thread that forked,
and another thread can cancel the main thread.
The waits of the threads library, the sleep functions and `sigsuspend()` act upon a request pending
on entry, and upon a request that comes while the thread waits in them: `pthread_join()`,
`pthread_cond_wait()`, `pthread_cond_timedwait()`, `sem_wait()`, `sem_timedwait()`, `nanosleep()`,
`clock_nanosleep()`, `sleep()`, `usleep()` and `sigsuspend()`. A thread canceled in a condition wait
holds the mutex again in its cleanup handlers, and a thread canceled in `pthread_join()` leaves its
target joinable. Of two waiters of a condition variable, the one that a signal of it woke up and a
request then interrupts while it waits for the mutex passes the signal on to the other, and of two
waiters of an unnamed semaphore, the one that a post woke up and a request then interrupts takes the
semaphore, so that the post is not lost. An initialization of `pthread_once()` that a request ends
runs again at the next call.
The function of a `SIGEV_THREAD` timer runs with the cancellation state of a new thread, whatever
state its previous call left (cancellation disabled, the asynchronous type, and a request pending),
and another thread can cancel it while it sleeps: another helper thread then calls it again.
A timed wait on a condition variable, and one on an unnamed semaphore, act upon a request that
interrupts the reacquisition of their lock once their deadline passed, while the main thread held
the lock.
The I/O functions that are cancellation points act upon a request pending on entry too, and so do
`read()`, `readv()`, `poll()`, `select()`, `waitpid()`, `mq_receive()`, `mq_send()`,
`aio_suspend()`, `close()` (of a descriptor that an asynchronous read keeps busy) and `fcntl()` with
`F_SETLKW` (for a record lock that a child holds) upon a request that comes while the thread waits
in them; the others, such as `lockf()` with `F_LOCK`, get arguments that they would reject at once.
The stdio functions, `syslog()` and `mkostemp()` do not act upon a request: a thread with a request
pending writes to a stream and flushes it, flushes every stream, logs a message to standard error
and creates a scratch file, after which other threads can still flush every stream and close the
log. Nor does `assert()`: a failed assertion aborts the process of a thread with a request pending.
The `posix/test-c-sigqueue` suite checks `SIGQUEUE_MAX` and the realtime signals option, which
`sysconf()` reports, and that a process that queues realtime signals to itself with `sigqueue()`
takes them with `sigtimedwait()` lowest-numbered signal first, and the instances of a signal in
turn, each with its value, `SI_QUEUE`, and the process as its sender, while a standard signal keeps
the value of its first instance and `kill()` reports `SI_USER` and its sender. A value that sets
only the integer member of the union arrives as such. It also checks that an `SA_SIGINFO` handler
receives the queued instances of a signal in turn once it is unblocked, that `sigqueue()` fails with
`EAGAIN` once `SIGQUEUE_MAX` signals are queued to the process while `kill()` still posts the
signal, that two instances that are queued while two threads that may take them sleep go one to each
thread, even though the handler that the first one runs waits for the other one, that a child takes
the signals that its parent sends it with `sigqueue()`, with a value that sets either member of the
union, and `kill()`, with the parent as their sender, and that `sigqueue()` rejects an invalid
signal and the one that the C library reserves for cancellation requests with `EINVAL`, and a
process group or a process that does not exist with `ESRCH`.
The `posix/test-c-sigwait` suite checks `SIGRTMIN`, `SIGRTMAX`, and `RTSIG_MAX`, which `sysconf()`
reports, and that `sigwait()`, `sigwaitinfo()`, and `sigtimedwait()` take a pending signal of their
set at once, even one whose default action terminates the process, without changing `errno`, while
the signals outside the set stay pending. A signal that another thread sends later, to the process
or to the waiting thread, wakes the waiting thread up to take it, and so does the `SIGCHLD` of an
exiting child, which stays pending while it is blocked although its default action ignores it. It
also checks that a zero timeout and an expired timeout fail with `EAGAIN`, that an invalid timeout
fails with `EINVAL`, that a caught signal that the waiting thread does not block runs its handler
and makes `sigwaitinfo()` fail with `EINTR` while `sigwait()` goes on waiting, that the `SIGALRM` of
a timer, whose default action terminates the process, terminates a child that waits for another
signal, that the notification of a timer reports `SI_TIMER` and the value of the timer, that the
lowest-numbered pending realtime signal is taken first, and that `sigwait()` is a cancellation
point, which acts upon a request that is pending when it is called or that comes during the wait.
The `posix/test-c-thread` suite checks that a thread gets a guard area below its stack of the guard
size of its attributes, rounded up to whole pages, without taking space from the stack, and none
with the default attributes or with attributes that provide a stack. Child processes then access
the guard area of a thread right below its stack, at its lowest byte, and by overflowing the stack,
and each must be killed by the fault.
It also checks that the destructors of thread-specific data keys run when a thread calls
`pthread_exit()` or returns from its start routine, after its cleanup handlers: once for each value
of the thread that is not NULL, again for the values that they store, for at most
`PTHREAD_DESTRUCTOR_ITERATIONS` passes, and never for a key that `pthread_key_delete()` deleted.
It also checks that a child whose last thread exits, with `pthread_exit()` from its initial thread,
or by returning from the start routine of a thread that outlives the initial one, exits with status
zero once its `atexit()` handler ran, without the signals of the thread blocked, and its fully
buffered stream was flushed, as if it called `exit(0)`. A thread that such a handler creates and
joins must not exit the child again before the handler returns, while a signal handler that ends
the exiting thread during an `atexit()` handler must not keep it from exiting the child: the
`atexit()` handlers that remain must still run, and the stream must still be flushed.
It also checks that threads that issue a request to `vfsd` (`getcwd()`) and return from their start
routines, one after another and more of them than may exist at once, all succeed: a thread that
exits must release the state of its requests, which the C library keeps for at most that many
threads, also in release builds, where each static archive of the image embeds its own compilation
of the `sys` crate.
The `posix/test-c-thread-exit` suite parks a request of a helper thread in a daemon, then ends the
thread with `pthread_exit()` from a signal handler, which runs before the C library can cancel the
request, while its siblings keep running. A sibling must still reap the child that the dead thread
waited for in `procd`, must not read the byte of a dead writer that `vfsd` held for a full pipe,
must get the data of a pipe on which a dead reader waited ahead of it, and must complete a write
queued behind a dead writer once the pipe has room for it. A post of a named semaphore must also
reach a sibling that waits for it behind threads that died waiting, and the next post must raise
its value. A thread that dies while its send waits for room in a full message queue of one message
must not keep the only room for a waiting send, so that the send of a sibling waits instead of
failing with `ENOMEM`, and its message must not be queued. Another scenario kills a child process
whose write heads the writers of a full pipe: the write of another child queued behind it must
complete once the pipe has room for it, as the kernel reports the termination of the thread of the
killed child to `vfsd` before `procd` reports its exit. `alarm()` bounds the run, so that a
request starved behind a dead one fails the suite instead of hanging it.
The `posix/test-c-alarm` suite covers one-shot `SIGALRM` delivery, timer replacement and
cancellation with rounded remaining time, sleep interruption, pending blocked signals, ignored
signals (including discarding an already pending alarm), fatal default delivery after unblocking
(including an already pending alarm unmasked by `sigsuspend()`), exclusion of alarms from `fork()`,
and delivery to an unmasked sleeping thread while its masked sibling remains runnable.
The `posix/test-c-timer` suite covers POSIX per-process timers: argument errors, the `TIMER_MAX`
limit and the reuse of timer IDs, notifications that set only the members of `struct sigevent` that
their method uses, the default `SIGALRM` notification, `SIGEV_SIGNAL` delivery with `SI_TIMER` and
the timer value in `siginfo_t`, `timer_gettime()` and disarming, relative and absolute timers on
both clocks (an absolute time that has passed fires at once), timers without notification, overrun
counts of a periodic timer whose signal stays blocked, two timers that share a blocked signal (both
notifications are delivered, oldest first, once it is unblocked), sleep interruption, a sleep that
`SIGTSTP` and `SIGCONT` timers with their default actions stop and continue without interrupting
it, delivery to an unmasked sleeping thread while its masked sibling remains runnable, and exclusion
of timers from `fork()`. Its `SIGEV_THREAD` cases check that timers call their functions with their
values on another thread, one at a time with every signal blocked, posting no signal and counting
the expirations meanwhile as overruns; that deleting a timer discards its waiting notification; that
a function calling `pthread_exit()` does not stop the other timers; that a `fork()` child starts its
own helper; that the helper finishes once the last timer is deleted, so a child exits after its main
thread calls `pthread_exit()`; that `execv()` fails with `EPERM` while another thread runs, and
replaces the image otherwise (`posix-tests-ramfs-test-c-timer.img` stages the ELF as `/bin/prog`);
that a function cannot detach the helper (`pthread_detach()` fails with `EINVAL`); that a thread
that a function starts in a `fork()` child can replace the image once the function returned; and
that a signal handler that creates such a timer once `execv()` stopped the helper starts no helper,
also in a child that it forks there, so that the image is still replaced (a function holds the
helper until the signal is pending, and a child whose signal arrives before is retried).
The `posix/test-c-fork-locks` suite forks while another thread keeps a lock that a child needs busy:
the thread changes the protection of a 4 MiB mapping back to back, or creates and joins threads with
4 MiB stacks back to back. Each child must map a page, or create a thread and map a page, and exit,
and the suite reports the latency of `fork()`. Further cases keep busy the descriptor cache, the
registries of the threads library, the locks of the dynamic loader (with `lib/libmul.so` from
`posix-tests-ramfs.img`), the environment, the registry of the handlers of `atexit()`, and the state
of `dlerror()`, and their children take the same locks; another has a thread and children call
`getentropy()`, which the kernel serves without a lock of the library. Other cases fork while a
thread unmaps memory, maps private or shared memory, or unloads a library with the locks released:
each child must get the same range back, so that it inherits no untracked range or page. Another
case forks while the main thread is inside `pthread_create()`, which it calls at the end of its time
slice, so that the fork comes after the stack of the new thread is reserved and before the thread is
registered: each child must create a thread whose stack gets the same range. Three last cases have a
signal handler fork while its thread changes protections and maps pages, calls `getentropy()` and
locks a mutex, or uses the environment, `atexit()` and `dlerror()`, back to back. Children are
polled until a deadline and killed if they hang, and `alarm()` fires if a case goes too long without
starting a round, so that a child that inherits a held lock fails the suite, with a status that
names the case, instead of hanging it. Its cases run in two parts, `posix/test-c-fork-locks/1` and
`posix/test-c-fork-locks/2`, which run the cases of odd and of even numbers: given an argument
`<part>/<parts>`, the program runs only the cases whose number is congruent to `<part>` modulo
`<parts>`, and without one, every case. Together, the cases take most of the 5 minutes of an attempt
on Linux in debug builds, but each part takes about half of that. The
`posix/test-c-dlfcn-init-concurrent` suite also forks while another thread runs the constructor of a
library: the child must fail to `dlopen()` the library, instead of waiting forever for a constructor
that no thread of the child finishes. Last, the constructor itself forks, from a signal handler that
returns in the child too: the thread that forked must finish the constructor in the child, and open
the library again from it.
The `posix/test-c-pthread-atfork` suite checks that `fork()` calls the `pthread_atfork()` handlers
in the order that POSIX specifies, in the parent, a child, and a grandchild, and that handlers can
lock mutexes, allocate memory, and write to a descriptor while `fork()` runs them.
A last case closes a library whose constructor registered handlers (`lib/libatfork.so`, from the
suite's own RAMFS image) and then forks: the handlers still run, as `dlclose()` keeps it loaded.
The `posix/test-c-fork-rwlock` suite checks that the registry of read-write locks is only a cache:
an operation on a read-write lock that the registry does not know registers it with the default
attributes, releasing one that no thread holds fails but leaves it usable, destroying one succeeds,
and initializing a read-write lock again succeeds, while an initialization that fails leaves it as
it was. A child of `fork()` re-initializes and uses an inherited read-write lock, also one that
another thread of its parent held in write mode, and keeps the read lock of the thread that forked.
Children are polled until a deadline and killed if they hang, and `alarm()` bounds the run.
The `posix/test-c-signal-locks` suite sends caught signals at a high rate to a thread that allocates
memory, or makes requests through a pipe, back to back. A handler that forks must succeed, or fail
with `EAGAIN` when it interrupted the holder of the heap or of the request state, and a handler that
allocates (in a child that blocks `SIGABRT`) must leave the child exiting normally, or with the
status of `abort()`; neither may hang. Handlers and the child are waited for until a deadline, and
`alarm()` bounds the run.
Kernel signal-state tests also check that the alarm deadline survives `exec()`, that a signal frame
records the restart of an interrupted call with the deadline that the restart keeps, and that the
restart that `sigreturn()` arms gives its deadline only to the call that it restarts, once. The
rendezvous tests check that a restarted timed push or pull keeps its deadline, and only probes for
its counterpart once that deadline passed. The process-manager tests check that a signal that every
thread blocks stays pending once it is generated, even if it is ignored, until a thread unblocks it,
an ignored `SIGALRM` too, whether its alarm expires at a scheduling point or as `alarm()` replaces
or cancels it. A pending `SIGCONT` is discarded once deliverable, except for its instance pending
against a thread that still blocks it.
They also check that a thread waiting in `sigtimedwait()` takes the lowest-numbered pending signal
of its set, the instance pending against the thread before the one pending against its process, with
the value of the timer for the notification of a timer, and that a signal of its set that `kill()`,
a thread-directed `kill()` or a timer generates wakes it up, whatever the state of its process, even
once the timer is deleted, that a signal that it leaves pending goes to another thread, and that a
caught signal that ended its sleep interrupts the wait, even once the deadline passed.
The signal-queue tests check that a realtime signal queues each of its instances with its
information, which are taken in the order in which they were generated, after an instance posted
without information and in turn with the notifications of the timers, while a standard signal keeps
the information of its first pending instance; that the notification of a timer stays pending in its
place once the timer is deleted or the image of the process is replaced, or, if the queue is full,
coalesces with the older instances of its signal rather than precede them; that a full queue refuses
the instances that must be queued and strips the others of their information; and that discarding or
ignoring a signal, or a `fork()`, drops its queued instances.
The `sigqueue()` kernel-call tests check that a signal that a process sends itself with `kill()`
reports it as its sender, that the instances of a realtime signal that a process queues to itself
report their origin, values and sender in turn, that a forged sender or an invalid origin is
refused, and that a full queue refuses `sigqueue()`, even for a signal whose default action would
terminate the process, but not a relayed `kill()`. The frame tests check that a signal frame reports
the origin, value, sender and user of its signal.
The `test-rust-kernel`, `test-rust-fork-kcall`, `test-rust-fork-guestfs` and `test-rust-fork-hostfs`
programs run their modules in order and stop at the first one that fails. Each exits with status 210
once every module passed, a status that no error code, signal or failure of the kernel produces, so
that a failing module cannot pass for success. A module that fails makes the program log its name
and error, and exit with a status of its own: 211 for the first module, 212 for the second one, and
so on.
The `test-rust-kernel` signal-checkpoint tests verify caught-signal delivery alongside successful
kernel calls, nested handlers, pending and ignored signals, unsigned kernel-call results, and
independent per-thread epochs without requiring user-space TLS. They also verify that atomically
restoring a mask while receiving lets a pending caught signal interrupt an empty-mailbox wait.
A competing-receiver case checks that a message wakeup followed by a signal cannot leave a
receiver sleeping again after its masked sibling consumes the message.
The `test-rust-kernel` guarded-receive tests issue the guarded receive kernel call directly: with
its guard word set, it must fail with `EAGAIN` at once, without restoring the signal mask that it
names; with the word clear, it must receive a message; and when a handler installed with
`SA_RESTART` sets the word of a receive that it interrupted, the restarted receive must fail with
`EAGAIN` instead of waiting. A receive that reports restarts must instead fail with `ERESTARTSYS`
once such a handler returned, and a receive with an unknown flag must fail with `EINVAL`.
A push-interruption case gives a thread a pending caught signal and lets the kernel restore its
mask while registering a tagged push: the push must fail with `EINTR`, and a pull with the same tag,
made while the pusher sleeps, must time out without data.
The `test-rust-kernel` message-type tests issue the `send()` kernel call directly on messages whose
type byte is zero or out of range: each call must fail with `EINVAL` and deliver nothing, so that a
valid message that the process then sends to itself is the next one that it receives.
The `test-rust-kernel` thread-creation argument tests issue the create-thread and duplicate kernel
calls directly on arguments whose flag of the thread data area encodes neither its absence nor its
presence: each call must fail with `EINVAL`, while a create-thread call on the same arguments with
either valid flag must create a thread that runs.
The `test-rust-kernel` MMIO isolation test forks two children, which cannot acquire the
I/O-management capability, and then attaches the pvclock page, which no other process attaches.
Each child installs a `SIGSEGV` handler and reads one byte: one at the address where the test
process maps the page, which `mmio_info()` reports, and the other at the guest-physical address of
the page. Both reads must fault, as a memory-mapped I/O region is mapped only into the process that
attaches it.
The `test-rust-kernel` timer-notification tests issue the `timer_wait()` kernel call directly. The
notifications of a periodic timer that notifies a thread (`SIGEV_THREAD`) must wake the thread that
waits for them, carry the identifier and the value of the timer, post no signal, and count as
overruns the expirations that elapse while one awaits being taken. Ending the wait must stop the
thread that waits, or else the next thread that waits. Waking up the wait must wake the thread that
waits, after the notifications that the timers queued before, and wake-ups that no wait reported
yet must count as one.
The `test-rust-network` pull-timeout cases issue the `recvfrom()` exchange by hand, so that they
control the wait of the bulk pull of the datagram from the host, and send the datagram only after
the pull ended: after its timeout expired, or after `SIGALRM` interrupted a pull without a timeout.
The reply of the host must not write the buffer of the pull, which the caller reused, and the thread
must be able to pull again with the same tag at once.
The `test-rust-pipe-write-drop` suite has a helper thread send vfsd `WriteRequest` messages whose
payload it never pushes, each of which vfsd drops after a 100 ms pull timeout. Such a request delays
the next one only by that timeout; a `write()` behind enough of them, kept queued until it starts,
is submitted again and writes its bytes once; and one behind which they stay queued fails with
`ETIMEDOUT` after exactly four attempts, or `EINTR` when a caught signal interrupts its second
attempt, or its last one under `SA_RESTART`. Attempts are counted by request ID, and a run that
scheduling broke reruns, at most three times. Failed writes leave no byte in the pipe, and a final
`fork()` checks that no request is left outstanding.
The `test-rust-kill` suite verifies that a signal queued while caught and blocked, then changed
to a terminate/core default, prevents that receive from sleeping. A parent-side alarm bounds
both child-termination regressions.
The `posix/test-c-signal-progress` suite uses `alarm()` with a handler without `SA_RESTART` to
bound empty-pipe reads and full-pipe writes. It checks `EINTR` without progress, that a read returns
the page that a pipe holds at once instead of waiting for more, exact partial counts after a write
transferred one page, byte integrity, and cancellation of the remaining operation.
Cleanup probes remain under a fatal watchdog. Additional synchronized read/write cases use
`SA_RESTART` to suppress `EINTR`: another thread signals after one page of progress and releases
one more page, verifying that a caught handler ends a compound write even when kernel calls
succeed, and that a read returns the page that it consumed.
A non-restarting variant leaves the pipe full after the handler, checking that the completion
wait cancels a parked write without a reader freeing space.
The `posix/test-c-file` suite maps a regular file privately with `mmap()`: the mapping holds the
bytes of the file from a page-aligned offset, and zeros past its end, through a descriptor that is
closed once it is mapped, and its writes do not reach the file. Mappings fail with `EACCES`,
`EINVAL`, `EOVERFLOW`, `EBADF`, and `ENODEV` for a descriptor that is not open for reading, an
offset that is not page-aligned, a range past the largest file offset, a descriptor that is not
open, and a directory or a pipe.
It also maps a regular file shared through a read-only descriptor: the mapping holds the bytes of
the file, and fails with `EACCES` to be mapped writable or made writable with `mprotect()`, also
once a part of it is unmapped. Through a read-write descriptor, the changes of a shared mapping,
but not its bytes past the end of the file, reach the file after `msync()`, after `munmap()` and
`mremap()` of the changed pages, also of a page that `mprotect()` made unreadable, and after a
child exits, also with `pthread_exit()` from its last thread; another mapping of the file, and the
parent and the child of `fork()`, each write back only the bytes that they change. The mapping
writes back through an internal descriptor of the C library, close-on-exec, which `dup2()` cannot
target, and which it releases once it is unmapped, while `dup2()` onto the descriptor from which it
took its duplicate before, and `dup()`, which returns the lowest free one, leave it alone.
The suite also has a thread block in `read()` or `write()` on a pipe until the descriptor of the
call is closed, or replaced with `dup2()` or `dup3()`. The call must then end at once, with `EBADF`,
or with the count of the bytes that a write wrote before it blocked, and a read whose descriptor the
handler of a signal closes must not hold up that of a child while the handler runs.
The `posix/test-c-execvp` suite also checks that the changes that a child makes to a shared mapping
of a file, and does not synchronize, reach the file when it replaces its image, before the new
program is read: a child that breaks the ELF magic of `/bin/prog`, and restores it through such a
mapping, still runs it.
The `posix/test-c-rlimit` suite checks the rules of `setrlimit()`, and that allocating a descriptor
fails with `EMFILE` at the soft limit on open files, also once it is below open descriptors, which
stay usable, while `dup2()` and `F_DUPFD` fail with `EBADF` and `EINVAL` at it. A child of `fork()`,
and one that runs the suite again with `execv()`, check the limits that they inherited. A shared
mapping of a file works under a low limit, also of zero, as it writes back through an internal
descriptor of the C library, which the soft limit does not bound.
The `posix/test-c-file` suite checks that a `rename()` between two spellings of the name of a file,
in another case or by its short (8.3) name, which name one entry, succeeds and keeps the file.
It checks, on the RAMFS and on a host mount, that `unlink()` of a file named with a trailing slash,
and `rename()` of a file from or to a name with one, fail with `ENOTDIR` and leave the files in
place, while `rename()` of a missing file still fails with `ENOENT`, and a directory still renames
to a name with a trailing slash.
It also checks that one `read()` returns every byte of a regular file that
fits in its buffer, from a contiguous, a fragmented, and a read-write descriptor, and that a read
that fails after it transferred bytes returns them. It also checks that a `read()` returns at once
the whole pages that a pipe holds, in blocking mode under an `alarm()` and with `O_NONBLOCK`, and
that a `write()` of more bytes than a pipe with `O_NONBLOCK` has room for returns the number of
bytes that the pipe accepted, after which the next `write()` fails with `EAGAIN`. On such a pipe, a
`writev()` that runs out of room returns the bytes that the pipe accepted, which are exactly a
prefix of its buffers, without a byte of a buffer after a short one, and a `readv()` of more bytes
than the pipe holds returns them at once, also in blocking mode under an `alarm()`.
It also checks that every `write()` through a descriptor with `O_APPEND` appends, whatever its
offset, after the bytes that the file held when it was opened, also through a duplicate and through
a descriptor that a child inherits, that `pwrite()` still writes at its offset and leaves the file
offset unchanged, that `fcntl()` reports `O_APPEND`, and clears and sets it with `F_SETFL`, and
that a `write()` through an `O_RDONLY` descriptor with `O_APPEND` or its duplicate fails with
`EBADF` and leaves the offset unchanged, also past the end of an empty file. It checks that
`read()`, `readv()`, and `pread()` through a descriptor that is not open for reading, and `write()`,
`writev()`, and `pwrite()` through one that is not open for writing, fail with `EBADF`, within, at,
and past the end of a file that holds bytes and of an empty one, also through a duplicate, and
change neither the file nor the offset.
It also checks that descriptors opened separately on one file with `O_APPEND` see each other's bytes,
past the end of the file that they knew of, and append after them.
The existing `posix/test-c-signal-rpc` suite additionally checks nested handler RPCs and mailbox
correlation. It also sends a caught signal to a child whose write heads the writers of a full pipe,
so that `vfsd` cancels that write: the write of another child queued behind it must then complete
in the room left, without a further read. `alarm()` bounds that scenario. With `SA_RESTART`, a
`write()` to a full pipe whose handler reads a byte from the pipe and then calls `fstat()`, and a
`waitpid()` whose handler calls `fstat()` once the child exited, must complete: the later call of
the handler receives the response of the interrupted call first and sets it aside, and the
restarted call must still take it. `alarm()` bounds both scenarios.
The `posix/test-c-network` suite checks the descriptors of a loopback UDP socket connected to
itself: `dup()` and `fcntl()` with `F_DUPFD`, `F_DUPFD_CLOEXEC`, and `F_DUPFD_CLOFORK` must give
duplicates that send and receive through the socket, with the descriptor flags that their command
sets, which `F_GETFD` and `F_SETFD` read and set per descriptor, and which the child of `fork()`
must inherit, but for those flagged close-on-fork; the socket must stay open while one of its
descriptors does. `read()` and `write()` must transfer as `recv()` and `send()` with no flags do,
also a datagram that spans several pages, which `write()` must send whole, while a datagram larger
than UDP allows must fail with `EMSGSIZE`, and `lseek()` must fail with `ESPIPE`; `writev()` must
send its buffers as one datagram, also one of several pages, and `readv()` must receive one
datagram into its buffers, in order, leaving the next one queued, as `sendmsg()` and `recvmsg()`
do, while a vector larger than UDP allows must fail with `EMSGSIZE`. Asynchronous I/O requests
on the socket must hold a duplicate of it until they complete, in an internal descriptor of the C
library, close-on-exec and close-on-fork: with no descriptor free below the soft limit on open
files, so that `dup()` fails with `EMFILE`, a read that waits for a datagram and a write behind it
must still be queued, each holding an internal descriptor, which it must release once it
completes; an empty read must transfer nothing.
The `posix/test-c-signal-socket` suite has another thread signal the main thread, without
`SA_RESTART`, while it waits in a loopback `accept()`, and in a `connect()` to a listener whose
backlog is full. Both calls must fail with `EINTR`; the next `accept()` must get the connection that
arrives afterwards, and a second `connect()` must report that the interrupted connection is still in
progress (`EALREADY`). With `SA_RESTART`, `accept()` must go on waiting and get the connection that
arrives after the handler ran, also when the handler connects to the listener and then calls
`getsockname()`, which receives the response of `accept()` first and sets it aside; a `recv()`
whose handler sends a byte from the peer and then calls `getsockname()` must likewise return the
byte. The suite also fills the buffers of a loopback TCP connection whose
peer does not read, with `send()`, `sendto()`, and `sendmsg()` in turn, until a send stalls, and
signals it once. The send must fail with `EINTR`, or return the count of the bytes that it sent; a
later send must work, and the peer must receive exactly the bytes that the sends reported, in
order. With `SA_RESTART`, the send must go on waiting through two signals, and send all of its
bytes once the peer reads. The other thread waits until the handler of each signal ran before it
goes on. With `SA_RESTART`, the send must still wait 200 ms after each handler ran; since a host may
accept the data of a stalled send after a while, the other thread otherwise signals the next send
that stalls. It also signals a `recv()`, `recvfrom()`, or `recvmsg()` that waits on a connected
loopback UDP socket: the receive must fail with `EINTR` and write nothing into its buffer, and the
next receive must get the datagram that arrives afterwards. With `SA_RESTART`, a `recv()` must go
on waiting through two signals and get the datagram that follows them. A `recv()` with
`MSG_WAITALL` that a signal interrupts once four of its eight bytes arrived on a loopback TCP
connection must return them, even if the handler sends a byte, and the next receive must get the
bytes that follow; with `SA_RESTART`, it must go on waiting through two signals until its buffer is
full. A `recvmsg()` with `MSG_WAITALL` must fill a 1 MiB buffer, over several transfers. A receive
whose socket has a receive timeout must fail with `EINTR`, and the next receive must get the
datagram that follows. As on Linux, so must it with `SA_RESTART`, and so must an `accept()` whose
listener has a receive timeout, and a `connect()` or a `send()` whose socket has a send timeout:
they must return as they do without `SA_RESTART`. A `recv()` and an `accept()` must fail with
`EINTR` as well, with and without `SA_RESTART`, when the receive timeout of their socket expires
while the handler runs. When a handler installed with `SA_RESTART` interrupts a `recv()` and
requests the cancellation of its thread, the thread must act upon the request instead of waiting
again. A watchdog alarm bounds each case, and a final `fork()` checks that no
response is left in the mailbox.
The `posix/test-c-signal-exec` suite calls `execv()` from a `SIGCHLD` handler without `SA_RESTART`
while a pipe `read()`, a pipe `write()`, or a `waitpid()` of the process is parked in a daemon. The
replacement image must read the byte that a helper writes after the image replacement, must not
find the byte of the abandoned write in the pipe, and must reap both of its children with their
exit statuses. Each scenario ends with a `fork()` that checks that no stale response is left in the
mailbox of the process.
The `posix/test-c-fork-mailbox` suite has four threads write blocks to pipes and read them back,
back to back, while the main thread forks 32 times without retrying. A reply of vfsd to one of
these threads is often buffered in the mailbox of the process when it forks, and it must not make
`fork()` fail. Each thread checks every block that it reads back, so every reply must still reach
the thread that waits for it. The kernel refuses `fork()` only while a message that the forking
thread could receive, one addressed to it or to the whole process, is buffered, so the final
`fork()` of the `posix/test-c-signal-rpc`, `posix/test-c-signal-exec`, and
`test-rust-pipe-write-drop` suites still detects a response left for the forking thread. Children
are polled until a deadline and killed if they hang, and `alarm()` bounds the run.
The `posix/test-c-fork-keys` suite checks that the thread of a child of `fork()` keeps the
thread-specific data and the cleanup handlers of the thread that forked, and only those. The main
thread, or another thread, sets a key or pushes a cleanup handler, and forks while the other thread
holds another value or handler. The child and a grandchild read the value of the thread that
forked, a thread that the child creates reads none, and the child runs only the cleanup handler of
the thread that forked. Children are polled until a deadline and killed if they hang, and `alarm()`
bounds the run.
The `posix/test-c-semaphore` suite covers named semaphores: creating and reopening them at the
same address, the references that `sem_close()` releases, persistence until `sem_unlink()`,
invalid names and values, use after `sem_unlink()`, inheritance across `fork()` with blocking
waits that another process ends, a `sem_wait()` interrupted by a signal, `sem_timedwait()`
timeouts, and cleanup at process exit. A `sem_timedwait()` that a periodic `SIGALRM`, caught with
`SA_RESTART`, interrupts every 100 ms, and then every millisecond, so that a signal is due whenever
the kernel checks the deadline, must still fail with `ETIMEDOUT` once its deadline passed, and end
within a second of it: the kernel restarts it with the deadline that it started with, so that the
signal cannot extend it. It also covers `sem_trywait()`, `sem_timedwait()`, and `sem_getvalue()`
on unnamed semaphores.
The `posix/test-c-mqueue` suite covers message queues: creating, reopening, and unlinking them,
also while they are open, invalid names, attributes, and access modes, `EMFILE`, `EMSGSIZE`, and
`EINVAL`, the order of priorities, `O_NONBLOCK` and `mq_setattr()`, descriptors and descriptions
shared across `fork()` with blocking calls that another process ends, a blocked `mq_send()` and a
blocked `mq_receive()` interrupted by a signal, `mq_timedsend()` and `mq_timedreceive()`, also with
deadlines that passed, and cleanup at process exit: the waits of killed processes, and four 256 KiB
queues that fill the space of all queues (`ENOSPC`) and that exit reclaims. An `mq_timedreceive()`
on an empty queue and an `mq_timedsend()` on a full one, which a periodic `SIGALRM`, caught with
`SA_RESTART`, interrupts every 100 ms, and then every millisecond, must still fail with `ETIMEDOUT`
once their deadlines passed, and end within a second of them, as the `sem_timedwait()` of the
`posix/test-c-semaphore` suite must. The calls must also accept what C callers may leave
uninitialized: attributes with only `mq_maxmsg` and `mq_msgsize` set for `mq_open()`, or only
`mq_flags` for `mq_setattr()`, a message with the padding of a structure, which is read back member
by member, and the storage for a received message and its priority.
The `posix/test-c-aio` suite covers asynchronous I/O: `aio_write()` and `aio_read()` at offsets,
also past the end of the file and with many requests in progress at once; a pipe, whose requests
ignore their offsets, and a description opened with `O_APPEND`, whose writes append in the order of
their requests on the file systems that keep `O_APPEND`; the errors that the calls report (`EINVAL`,
and `EAGAIN` past `AIO_MAX`, which `sysconf()` reports) and those that end requests (`EBADF`, also
for an empty request, and `EINVAL`); `aio_return()`, which retrieves a return status once, after
which the control block queues another request; the order in which the worker runs the requests,
which a read from an empty pipe holds; a signal that targets the process while the worker waits,
which must stay pending while the main thread blocks it, as the worker blocks it too; `fork()` with
requests in progress, after which the child runs requests of its own, and none of its parent; and
`exec()` while writes, and a read into a shared mapping of a file, wait behind a read from an empty
pipe, which `exec()` must wait for before it writes the mapping back. The image that `exec()` starts
is the suite itself, staged as `/bin/prog` in its RAMFS image, which checks the files that the
requests wrote, and that no internal descriptor of the previous image is open. The suite also covers
`aio_suspend()`, which returns at once for a request that is not in progress, times out with
`EAGAIN`, and fails with `EINTR` once a handler ran; `aio_cancel()`, which cancels queued requests
(`ECANCELED`), but not the request that the worker runs (`AIO_NOTCANCELED`); `close()` and `dup2()`
on descriptors with requests in progress, which cancel the queued ones, and wait until the worker
completed the one that it runs (but not in the child that a handler forks meanwhile), unless
`dup2()` fails and leaves its target open, also as the target is at or above the soft limit on open
files; requests that another thread queues while `close()` waits, which complete through duplicates
of their descriptors rather than reach the file that a later `open()` gives the same number, as a
request on that number while it is not open fails (`EBADF`), and a request on that file reads it;
the duplicates that requests hold until they complete or are canceled, in internal descriptors of
the C library, close-on-exec and close-on-fork, which queue requests while no descriptor is free
below the soft limit on open files, which `dup2()` and `F_DUPFD` cannot target, which take neither
the descriptor that `open()` returns next nor the one from which they were taken before, and which
do not make the descriptor of a later request of a list that is not open look open (`EBADF`); the
record locks of the process, which a child of `fork()` still cannot take once a write on their file
completed and another one was canceled, as closing the duplicates gives them up no more than the
program closes a descriptor of the file;
`aio_fsync()`, which completes once the requests queued before it completed, and fails as one of
them on its descriptor did; and `lio_listio()`, which waits for its requests with `LIO_WAIT` (and
fails with `EIO` if one fails, or with `EINTR` once a handler ran), queues none of an invalid list
(`EINVAL`), or of a list that does not fit in `AIO_MAX` (`EAGAIN`), as well as
`_POSIX_ASYNCHRONOUS_IO` and `AIO_LISTIO_MAX`, which `sysconf()` reports. Its `SIGEV_THREAD` cases
check that a write, a read, a synchronization, and a canceled request call their functions once
they completed, on another thread than the main one; that a list of `lio_listio()` with
`LIO_NOWAIT` calls its function once all its requests completed, and an empty list at once, while
`LIO_WAIT` ignores it; that a child of `fork()` gets no notification of its parent, and that its
own requests notify theirs; that `exec()`, while a notification is pending, replaces the image,
or delivers the notification once it fails as another thread remains; and that a stream of
notifications, which a function that queues an empty list with itself as its notification keeps
up, also when it exits each time, and a periodic `SIGEV_THREAD` timer whose function runs longer
than its period both keep calling their functions. `SIGEV_SIGNAL` still fails with `EINVAL`.
The `posix/test-c-shm` suite covers shared-memory objects: creating, reopening, and unlinking them,
also while they are open and mapped, the mode, `fstat()`, and `FD_CLOEXEC` of their descriptors,
`O_EXCL` and `O_TRUNC`, names of `NAME_MAX` bytes, invalid names and access modes, reads and writes,
which fail with `ENOTSUP`, `ftruncate()`, which grows and shrinks them and zeroes what they gain,
shared mappings in one process, in a child of `fork()` that maps the object anew by name, and
through the mappings that `fork()` copies, private copy-on-write mappings, also after `mprotect()`,
the `EACCES` of a shared writable mapping or `mprotect()` through a descriptor open for reading
only, also once another descriptor lets the process write the object, and the limits: `EMFILE`,
which creates nothing, `EFBIG`, which changes nothing, for a size of 4 GiB, `ENXIO` past the end of
an object, also from an offset of 4 GiB, `ENOMEM` once the frame of a page holds as many references
as it may, and `ENFILE` once there are too many objects: a child reaches it twice, as exit destroys
the objects that it left unlinked and open, and creates one more object once it closes the last
descriptor of an unlinked object that it keeps mapped.
The `posix/test-c-stdio` suite covers formatted input from files, redirected standard input,
and pipes: integer, floating-point, string, character, scanset, and `%n` conversions, suppression,
field widths, unread delimiters, relative seeks, and EOF/error indicators. Scansets support byte ranges
such as `[a-z]`. Incomplete numeric input items are consumed and reported as matching failures,
rather than rewound as in `strtol` or `strtod`. Floating conversions accept decimal and hexadecimal
input, infinity, and NaN. As with `strtold`, `%Lf` uses double-precision conversion with the guest's
native `long double` storage layout.
Numeric regressions cover subnormal rounding, signed zero, and long significands balanced by
exponents.
The suite also covers the input that streams read ahead: `fgets()`, `getline()`, and `getc()` over
a file that spans several buffers, and over lines longer than a small buffer; `ftell()`, `fseek()`,
and `rewind()` with input read ahead and a pushed-back byte, also at the end of a buffer; output to
an update stream after input and before more input; the offset of a shared descriptor, which
`fflush()` and `fclose()` move back to the position of the stream; `fread()` requests larger than
the buffer, which do not read ahead; a pipe, from which a stream returns the input available rather
than wait to fill its buffer (`alarm()` bounds these reads), and which keeps the input read ahead
across `fflush()`, `setvbuf()`, `ftell()`, and `fseek()`; and a child of `fork()`, which gives back
the input that its copy of a stream read ahead when it calls `exit()`, but not `_exit()`.
It covers `fgetpos()` and `fsetpos()` too: a position saved and restored around reads, writes, and
`ungetc()`, which counts neither the input read ahead nor a pushed-back byte, also across a refill
of a small buffer; at the end of a file, whose indicator `fsetpos()` clears; and on a pipe, where
`fgetpos()` fails with `ESPIPE` and does not write the pending output.

### Test Modes

The `nanvix-test.elf` utility supports two execution modes:

**HTTP Mode:**

- Programs are invoked via HTTP requests to nanvixd.
- Supports native executables (ELF binaries).

**Terminal Mode:**

- Programs are invoked directly by nanvixd with a terminal interface.
- Only supports native executables (ELF binaries).

## Running All Tests

> ℹ️ This target sequentially invokes each underlying test suite.

```bash
./z build -- test
```

`./z build -- test` runs both unit tests and system
integration tests.

## Measuring Coverage

The `coverage` target measures the coverage of the Rust unit tests that `run-unit-tests` runs, with
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov). Install it once, at the version that
CI uses (see `.github/workflows/coverage.yml`):

```bash
cargo install cargo-llvm-cov --locked --version 0.9.4
```

Then run:

```bash
./z build -- coverage      # Linux
```

```powershell
.\z.ps1 build -- coverage  # Windows
```

Unlike `run-unit-tests`, the target does not build the system first, as the unit tests do not need
it. It builds the tests again, with coverage instrumentation, in a target directory of its own
(`target/llvm-cov-target/`), runs them, prints the coverage of every source file, and writes two
reports to `target/llvm-cov/`:

- `html/index.html`: an HTML report, with the coverage of every file and its source annotated with
  the execution count of every line.
- `lcov.info`: the line and function coverage in the lcov format, which editors (such as the
  Coverage Gutters extension of Visual Studio Code) and other tools read.

The tests run on the host, so the reports cover the host crates and the guest libraries and daemons
that the unit tests build for the host (see [Running Unit Tests](#running-unit-tests)). They cover
neither the kernel, nor the code that runs only in guests (for example, the kernel calls of `sys`,
which show as not covered), nor the system integration tests, nor the Python tests of the build
backend. The reports leave out test files: those under `tests/` directories, and those named
`test.rs`, `tests.rs`, `<name>_test.rs`, `<name>_tests.rs`, or `test_<name>.rs` (see
[Test Layout](#test-layout)). On each host, the target runs the tests that `run-unit-tests` runs
there, so the reports of Linux and Windows differ.

On Linux, cargo-llvm-cov warns that some functions (about 1% of them) have mismatched data: llvm-cov
found several builds of these functions in the tests, and leaves out of the reports those that no
test ran.

To measure the coverage of other tests, list their targets in `COVERAGE_TESTS`. `COVERAGE_DIR`
selects another directory for the reports.

```bash
./z build -- coverage "COVERAGE_TESTS=test-guest-rlib-vfs test-guest-daemon-vfsd"
```

In CI, the `Coverage` workflow (`.github/workflows/coverage.yml`) runs the `coverage` target on
Linux nightly and when dispatched manually (**Actions** > **Coverage** > **Run workflow**), but never
on pull requests nor in the merge queue. It uploads the reports as the `coverage-report` artifact of
its run, which is kept for 30 days, and shows the line and function coverage in its job summary.

## Test Layout

Tests are decoupled from mainline source code: every test (unit, integration, end-to-end) lives in
its own source file, never next to the code that it exercises. This keeps production sources small
and makes it possible to tell, from a diff alone, whether a change touches tests or production code.

### Rules

| Rule | Requirement                                                                                    |
|------|------------------------------------------------------------------------------------------------|
| R1   | `#[test]`-style attributes (`#[test]`, `#[tokio::test]`, `#[bench]`, ...) only appear in test files. |
| R2   | A test-only module (`#[cfg(test)]`, `#[cfg(feature = "test")]`, ...) is declared out of line (`mod tests;`) and resolves to a test file. |
| R3   | Other test-only code in mainline source (a "seam", for example a `#[cfg(test)]` fault-injection hook) is listed in the [allowlist](#allowlist). `use`, `extern crate` and `mod x;` items are always allowed. |
| R4   | Doc-tests do not run code: mark the fence `text` or `ignore`, or write a real test.              |
| R5   | Python tests live under `tests/`. C/C++ tests live under `src/tests/`.                          |
| R6   | End-to-end test manifests (`test-*.toml`) live under `test/`.                                   |
| R7   | A guest library (`ALL_GUEST_RUST_LIBS`) with unit tests (a `#[cfg(test)]` module) is also listed in `ALL_GUEST_RUST_LIBS_TEST_LIST` or `ALL_HOST_RUST_LIBS`, so that `run-unit-tests` runs them. |
| R0   | A source file that the checker cannot parse (fix the file, or report a checker bug).            |

A Rust file is a *test file* when it lives in a `test`/`tests` directory (or under `src/tests/`), or
when its name is `test`, `tests`, `<name>_test`, `<name>_tests` or `test_<name>`.

### Writing Unit Tests

Declare the test module out of line next to the code it tests:

```rust
// src/parser.rs
#[cfg(test)]
mod tests;
```

and put the tests in the file that the compiler resolves for that module (`src/parser/tests.rs` for
`src/parser.rs`, `src/tests.rs` for `src/lib.rs`, `src/main.rs` and `mod.rs` files):

```rust
// src/parser/tests.rs
use super::*;

#[test]
fn parses_empty_input() {
    assert!(parse("").is_ok(), "empty input must be accepted");
}
```

A child module can reach the private items of its parent through `use super::*`, so tests rarely
need a seam. If the module has a name that does not mark a test file (for example `benchmarks`),
declare it with `#[path = "<dir>/tests/<name>.rs"]` so that it lives in a `tests` directory.

Unit tests of guest code run on the host, where kernel calls fault. To test code that makes one,
compile the function that makes it only outside tests and import a double of it from the test
module, as the pending queue of vfsd does for its clock:

```rust
// src/daemons/vfsd/src/pending.rs
#[cfg(test)]
use self::tests::monotonic_now;

#[cfg(not(test))]
fn monotonic_now() -> SystemTime {
    // Reads the clock with a kernel call.
}
```

Logic that makes many kernel calls can request them from an injected runtime instead, as the
process-management core of `proc` does (`src/libs/proc/src/manager/`): the core decides every state
transition and requests its message sends, signal posts, CPU time additions, and diagnostics from a
`Runtime`, which the process manager daemon implements with kernel calls and the guest logger, and
the unit tests with a double that records the effects. The tests then build without the `kcall`
feature of `sys`.

Tests of a crate that are not unit tests go in the crate's `tests/` directory (Cargo integration
tests) or under `src/tests/` (guest integration and stress tests). Python tests go under `tests/`,
and end-to-end manifests under `test/`.

Rustdoc runs indented code blocks as well as Rust fences. Put illustrative indented examples inside
a `text` fence. Only plain `ignore` disables a doc-test everywhere; target-specific tags such as
`ignore-x86_64` still leave executable tests on other targets.

### Checking the Layout

```bash
./z build -- test-layout-check      # Linux
```

```powershell
.\z.ps1 build -- test-layout-check  # Windows
```

The check uses only the Python standard library. It also runs from the `pre-commit` hooks, from
`./scripts/pipeline.sh` (step `test-layout`) and from the CI `checks` job. Pass `--format github` to
`scripts/check-test-layout.py` to emit GitHub Actions annotations.

### Allowlist

The check is strict: every violation fails it. The only exception mechanism is
`scripts/test-layout-allowlist.txt`, which lists the seams (R3) that need private access to
mainline code and cannot move into a test file (for example a boot hook that the in-kernel test
runner calls). Only R3 can be allowlisted; a test or a test module in mainline source never can.

Each line has the form `R3 <path> <kind> <name> [xN]`, and `#` starts a comment. A line must match
exactly `N` occurrences (default 1) of the seam. Adding or removing occurrences fails the check:
lower the count after a partial removal, and delete the entry after a complete removal. Do
not write keys by hand. Print the lines for the seams that are not yet allowed with:

```bash
python3 scripts/check-test-layout.py --print-allowlist
```

Put a comment above every new entry that explains why the seam cannot live in a test file. Growing
the allowlist is flagged for [review](#flagging-changes-to-existing-tests).

### Flagging Changes to Existing Tests

Adding a test is routine. Changing a test that already exists can hide a regression (a weakened
assertion, a removed case, a test turned into a no-op), so those changes get extra scrutiny. The
`Test Change Review` workflow (`.github/workflows/test-change-review.yml`) runs
`scripts/flag-test-changes.py` on every pull request to `dev` from a branch of this repository. When
it finds a change to an existing test, it adds the `review::tests-modified` label and keeps a single
comment up to date that lists each change. The check is advisory: it never fails the pull request,
and the label and comment disappear when a later push no longer changes existing tests.

A change is flagged when it:

| Change                                                               | Flagged |
|----------------------------------------------------------------------|---------|
| Adds a test, a test file or a test manifest entry                    | No      |
| Edits the body, attributes or signature of an existing test          | Yes     |
| Inserts a statement into an existing test                            | Yes     |
| Edits a table, constant, helper, macro or manifest entry a test uses | Yes     |
| Removes a test, or deletes or renames a test file                    | Yes     |
| Grows the layout [allowlist](#allowlist)                             | Yes     |
| Moves a test, unchanged, to another file (such as `mod tests;`)      | No      |
| Reformats a test, reorders tests, or edits comments or docs          | No      |
| Changes mainline code outside a test                                 | No      |

The script compares the pull request with its merge base. It extracts every test item from the
tracked test code (Rust, Python and C/C++ test files, test modules and test-only seams in mainline
Rust, and the `test/*.toml` manifests), and fingerprints each item from its code with comments,
whitespace and known optional trailing commas ignored. Singleton tuple commas and unknown macro
token trees are preserved conservatively. Execution guards on containers also contribute to their
items' fingerprints, so disabling existing tests is flagged. An item that exists on both sides with
the same name but a different fingerprint is *modified*. An item that is gone from every changed
file is *removed*. An item that reappears unchanged in another changed file is a *move* and is not
flagged. Guards on changed out-of-line module declarations follow the referenced files, so moving
tests into their own files retains their execution context. A changed file that existed before and
can no longer be parsed is flagged as well, so that a syntax error never hides a change.

Run it locally against the branch that you target:

```bash
python3 scripts/flag-test-changes.py --base origin/dev           # list findings
python3 scripts/flag-test-changes.py --base origin/dev --json    # machine-readable report
```

Keep these limits in mind:

- The check is a heuristic safety net for reviewers, not a security boundary. For example, a test
  that is copied into a file that nothing compiles and then deleted from its original file looks
  like a move.
- Only the tracked languages and paths are analyzed. Test logic that lives in other files (shell
  scripts, build files) is not.
- The workflow runs on `pull_request`, as GitHub blocks `pull_request_target` on public
  repositories by default. A pull request from a fork only gets a read-only token, which can
  neither label nor comment, so the workflow skips it. Check such a pull request locally instead,
  with `git fetch origin pull/<N>/head` and
  `python3 scripts/flag-test-changes.py --base origin/dev --head FETCH_HEAD`. For pull requests from
  branches of this repository, the workflow and the script come from the pull request itself, so a
  change to them takes effect on the pull request that makes it.
- A pull request that adds `scripts/test-layout-allowlist.txt` itself reports every entry as new.
