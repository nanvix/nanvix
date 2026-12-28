# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# Ported POSIX C test suites, compiled against the bundled libc by
# build/make/posix-tests.mk and booted by `run-posix-tests`. Suites live under
# src/tests/integration/<suite>/, except memory-c which lives under
# src/tests/stress/<suite>/ (see POSIX_TEST_STRESS_* in posix-tests.mk).
# `common/` holds shared crt0 scaffolding and is not a suite of its own.
#
# The guest C toolchain (build/make/guest-c-apps.mk) follows the active TARGET:
# i686 for x86 and x86-64 for x86_64.
#
# One entry per line (with `\` continuations) so that adding a suite touches a
# single line, minimizing merge conflicts between branches that each add a suite.
ALL_POSIX_TESTS := \
	test-c-aio \
	test-c-alarm \
	test-c-bindings \
	test-c-cxa-atexit \
	test-c-ctor \
	test-c-dlfcn \
	test-c-dlfcn-ctor-dtor-reentry \
	test-c-dlfcn-cycle \
	test-c-dlfcn-diamond \
	test-c-dlfcn-dlclose-cycle \
	test-c-dlfcn-dtor-reentry \
	test-c-dlfcn-extension \
	test-c-dlfcn-global \
	test-c-dlfcn-handle-reuse \
	test-c-dlfcn-hash \
	test-c-dlfcn-hello \
	test-c-dlfcn-init-concurrent \
	test-c-dlfcn-init-runpath \
	test-c-dlfcn-initfini \
	test-c-dlfcn-needed \
	test-c-dlfcn-order \
	test-c-dlfcn-pie \
	test-c-dlfcn-refcount \
	test-c-dlfcn-scope \
	test-c-dlfcn-searchpath \
	test-c-dlfcn-selflink \
	test-c-dlfcn-staging \
	test-c-dlfcn-startup \
	test-c-dlfcn-weak \
	test-c-echo \
	test-c-exec-signals \
	test-c-execvp \
	test-c-file \
	test-c-fork-keys \
	test-c-fork-locks \
	test-c-fork-mailbox \
	test-c-fork-pid \
	test-c-fork-pthread \
	test-c-fork-rwlock \
	test-c-glob \
	test-c-headers \
	test-c-hello \
	test-c-inet \
	test-c-libgen \
	test-c-locale \
	test-c-math \
	test-c-memory \
	test-c-misc \
	test-c-mprotect \
	test-c-mqueue \
	test-c-netdb \
	test-c-network \
	test-c-noop \
	test-c-pathconf \
	test-c-posix-timers \
	test-c-pthread-atfork \
	test-c-pthread-cancel \
	test-c-pthread-kill \
	test-c-pty \
	test-c-regex \
	test-c-rlimit \
	test-c-semaphore \
	test-c-send \
	test-c-setjmp \
	test-c-shm \
	test-c-signal-exec \
	test-c-signal-locks \
	test-c-signal-progress \
	test-c-signal-rpc \
	test-c-signal-socket \
	test-c-sigmask \
	test-c-sigqueue \
	test-c-sigwait \
	test-c-stdio \
	test-c-syslog \
	test-c-termios \
	test-c-thread \
	test-c-thread-exit \
	test-c-timer \
	test-c-wchar
