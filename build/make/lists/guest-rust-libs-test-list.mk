# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

# Guest Rust library crates that are also linted and tested for the host with the
# `std` feature (a subset of ALL_GUEST_RUST_LIBS): crates that carry host unit
# tests, and crates that host crates use with `std`. test-layout-check fails on
# a guest library with unit tests that is neither here nor in ALL_HOST_RUST_LIBS.
# One entry per line to minimize merge conflicts.
ALL_GUEST_RUST_LIBS_TEST_LIST := \
	arch \
	bitmap \
	bump-allocator \
	cache \
	cmdline \
	config \
	csprng \
	elf \
	error \
	fat32 \
	fs-core \
	hostfs-api \
	type-safe \
	koptions \
	no_fail \
	proc \
	range-allocator \
	raw-array \
	nanvix-slab \
	sorted-vec \
	static_assert \
	libc_assert \
	libc_ctype \
	libc_fnmatch \
	libc_inttypes \
	libc_langinfo \
	libc_libgen \
	libc_locale \
	libc_math \
	libc_mntent \
	libc_pwd \
	libc_regex \
	libc_setjmp \
	libc_signal \
	libc_stdio \
	libc_stdlib \
	libc_string \
	libc_time \
	libc_wchar \
	libc_wctype \
	syslog-macros \
	syslog \
	sys \
	mmio-tag \
	syscall \
	sysapi \
	vfs
