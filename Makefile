# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

.DEFAULT_GOAL := all

#===================================================================================================
# Build Options
#===================================================================================================

# Target Architecture
export TARGET ?= x86

# Target Machine
export MACHINE ?= microvm

# Release Version?
export RELEASE ?= no

# Timeout
export TIMEOUT ?= 600

# Enable Microvm profiler?
export PROFILER ?= no

# Enable the GDB server of uservm and nanvixd? It needs KVM, so it is available on Linux only.
export GDB ?= no

# Target Host CPU
export HOST_CPU ?=

# Log Level
ifeq ($(RELEASE),yes)
export LOG_LEVEL ?= error
else
export LOG_LEVEL ?= trace
endif

# Default System Image
export IMAGE ?= nanvix.img

# Enable WHP backend?
export WHP ?= no

# Memory size in megabytes. Exported as MEMORY_SIZE_BYTES for build.rs scripts.
export MEMORY_SIZE ?= 256

#===================================================================================================
# OS Detection
#===================================================================================================

# Detect the host operating system for cross-platform support.
ifeq ($(OS),Windows_NT)
  IS_WINDOWS := yes
  # Extension for host binaries in bin/ (.exe on Windows, .elf on Linux).
  export HOST_BIN_EXT := exe
  # Suffix that Cargo adds to host executables (empty on Linux, .exe on Windows).
  export CARGO_EXE_SUFFIX := .exe
else
  IS_WINDOWS :=
  export HOST_BIN_EXT := elf
  export CARGO_EXE_SUFFIX :=
endif

ifeq ($(IS_WINDOWS)$(GDB),yesyes)
$(error GDB=yes is not supported on Windows: the GDB server needs KVM)
endif

#===================================================================================================
# Make Configuration
#===================================================================================================

# Suppress directory printing in recursive make calls?
export MAKE_NO_PRINT ?= yes

# Make command for recursive invocations (adds --no-print-directory if MAKE_NO_PRINT=yes)
export MAKE_QUIET := "$(MAKE)" $(if $(filter yes,$(MAKE_NO_PRINT)),--no-print-directory)

#===================================================================================================
# Directories
#===================================================================================================

export ROOT_DIR      := $(CURDIR)
export BINARIES_DIR  := $(ROOT_DIR)/bin
export LIBRARIES_DIR := $(ROOT_DIR)/lib
export BUILD_DIR     := $(ROOT_DIR)/build
export LOGS_DIR      := $(ROOT_DIR)/logs
export SCRIPTS_DIR   := $(ROOT_DIR)/scripts
export SOURCES_DIR   := $(ROOT_DIR)/src
export INCLUDE_DIR   := $(ROOT_DIR)/include
export SYSROOT_DIR   ?= $(ROOT_DIR)/sysroot$(if $(filter yes,$(RELEASE)),-release,-debug)
export SYSROOT_LINK  := $(ROOT_DIR)/sysroot
export TARGETS_DIR   := $(BUILD_DIR)/targets
export OBJECTS_DIR   := $(ROOT_DIR)/target

# Python interpreter used by helper scripts invoked from the Makefile.
# Override by passing PYTHON=... on the make command line.
ifeq ($(IS_WINDOWS),yes)
export PYTHON ?= python
else
export PYTHON ?= python3
endif

# Targets that do not produce reusable compilation artifacts.
# Disable sccache unconditionally for these targets. The `override` directive ensures this takes
# effect even when SCCACHE is passed on the command line.
NO_SCCACHE_GOALS := \
	check format format-check \
	lint lint-check \
	spellcheck spellcheck-fix \
	verify help clean distclean

# On Windows (MSYS/Git-for-Windows sh), `which` returns POSIX paths (e.g.
# /c/Users/...) that native Windows tools cannot resolve.  Pipe through
# `cygpath -w` when available to convert them to Windows paths.
WHICH_SCCACHE = $(shell p=$$(which sccache 2>/dev/null) && \
	if command -v cygpath >/dev/null 2>&1 && [ -n "$$p" ]; then \
		cygpath -w "$$p"; \
	else echo "$$p"; fi)

ifeq ($(MAKECMDGOALS),)
# Default target ('all') produces artifacts — enable sccache.
export SCCACHE ?= $(WHICH_SCCACHE)
else ifeq ($(filter-out $(NO_SCCACHE_GOALS),$(MAKECMDGOALS)),)
# All command-line goals are check-only — disable sccache.
override SCCACHE :=
export SCCACHE
else
# At least one goal produces artifacts — enable sccache.
export SCCACHE ?= $(WHICH_SCCACHE)
endif

#===================================================================================================
# Release Artifact Configuration
#===================================================================================================

RELEASE_BUILD_MODE := $(if $(filter yes,$(RELEASE)),release,debug)
RELEASE_VERSION := $(strip $(shell cargo metadata --no-deps --format-version 1 2>/dev/null | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -n1))

# Validate MEMORY_SIZE.
MEMORY_SIZE_MB := $(strip $(MEMORY_SIZE))
ifeq ($(MEMORY_SIZE_MB),)
$(error Invalid MEMORY_SIZE '$(MEMORY_SIZE)'. Expected a positive integer value in MB)
endif
ifneq ($(shell printf '%s\n' '$(MEMORY_SIZE_MB)' | grep -E '^[1-9][0-9]*$$'),$(MEMORY_SIZE_MB))
$(error Invalid MEMORY_SIZE '$(MEMORY_SIZE)'. Expected a positive integer value in MB)
endif

# Derive memory size in bytes and megabytes from MEMORY_SIZE (MB).
# Exported so that build.rs scripts read it via the MEMORY_SIZE_BYTES env var.
export MEMORY_SIZE_BYTES := $(shell echo $$(($(MEMORY_SIZE_MB) * 1048576)))

# VFS benchmark image filename.
export VFS_BENCH_IMG ?= vfs-bench.img

RELEASE_ARCHIVE := nanvix-$(RELEASE_VERSION)-$(TARGET)-$(MACHINE)-standalone-$(RELEASE_BUILD_MODE)-$(LOG_LEVEL)-$(MEMORY_SIZE_MB)mb.tar.bz2
MANIFEST_FILE := $(SYSROOT_DIR)/manifest.json

#===================================================================================================
# Artifacts
#===================================================================================================

# File format for guest executables (always ELF regardless of host OS).
export EXEC_FORMAT := elf
# Libraries.
export LIBNVX_CRT0 := $(LIBRARIES_DIR)/libnvx_crt0.a

# Binaries.
KERNEL := $(BINARIES_DIR)/kernel.$(EXEC_FORMAT)
MEMD := $(BINARIES_DIR)/memd.$(EXEC_FORMAT)
MKIMAGE := $(BINARIES_DIR)/mkimage.$(HOST_BIN_EXT)
MKRAMFS := $(BINARIES_DIR)/mkramfs.$(HOST_BIN_EXT)
NANVIXD := $(BINARIES_DIR)/nanvixd.$(HOST_BIN_EXT)
PROCD := $(BINARIES_DIR)/procd.$(EXEC_FORMAT)
USERVM := $(BINARIES_DIR)/uservm.$(HOST_BIN_EXT)
VFSD := $(BINARIES_DIR)/vfsd.$(EXEC_FORMAT)

#===================================================================================================
# Nanvix Variables
#===================================================================================================

# Name of the system.
export NANVIX_SYSNAME := nanvix

# Name of the node within the communications network.
export NANVIX_NODENAME ?= localhost

# Name of the machine on which the system is running.
export NANVIX_MACHINE := $(MACHINE)

#===================================================================================================
# C Toolchain Configuration
#===================================================================================================

# SCCACHE integration for the host C/C++ compilers (optional).
# Wrap the host C/C++ compiler entrypoints exactly once so build-script
# (cc-crate) compilation benefits from the cache without re-prefixing a value
# that already includes it.
ifneq ($(SCCACHE),)

# This helper ensures every compiler entrypoint picks up sccache exactly once.
define wrap_with_sccache
$(strip $(if $(filter $(SCCACHE),$(firstword $1)),$1,$(SCCACHE) $1))
endef

# Only wrap compilers that were explicitly configured by the environment,
# command line, or makefile.  GNU Make's built-in defaults (`cc` / `g++`) are
# not reliable on Windows and would prevent Rust `cc` build scripts from
# auto-detecting the platform compiler.
ifneq ($(filter environment command line file override,$(origin CC)),)
export CC := $(call wrap_with_sccache,$(CC))
endif
ifneq ($(filter environment command line file override,$(origin CXX)),)
export CXX := $(call wrap_with_sccache,$(CXX))
endif
undefine wrap_with_sccache
endif

#===================================================================================================
# Rust Toolchain Configuration
#===================================================================================================

# Tools
CARGO_HOME ?= $(HOME)/.cargo
CARGO_HOME := $(subst \,/,$(CARGO_HOME))
export CARGO := $(CARGO_HOME)/bin/cargo
export RUSTC := $(CARGO_HOME)/bin/rustc

# SCCACHE integration for Rust compilation (optional)
ifneq ($(SCCACHE),)
export RUSTC_WRAPPER := $(SCCACHE)
endif

# Rust flags for guest target.
export GUEST_RUST_FLAGS := "-C relocation-model=static -C prefer-dynamic=no"
export GUEST_CARGO_FLAGS := -Zbuild-std=core,alloc -Zjson-target-spec
export GUEST_CARGO_TARGET := --target $(TARGETS_DIR)/$(TARGET)-user.json
export KERNEL_RUST_FLAGS := "-C relocation-model=static -C prefer-dynamic=no"
# Note: use '-Z flag' (with a space) instead of '-Zflag' so that cargo-verus can parse and forward
# the flags correctly. Regular cargo accepts both forms.
export KERNEL_CARGO_FLAGS := -Z build-std=core,alloc,compiler_builtins -Z build-std-features=compiler-builtins-mem -Z json-target-spec
export KERNEL_CARGO_TARGET := --target $(TARGETS_DIR)/$(TARGET)-kernel.json

# Rust flags for host target.
export HOST_RUST_FLAGS := $(if $(HOST_CPU),-C target-cpu=$(HOST_CPU))

# Optimization Flags
ifeq ($(RELEASE),yes)
  ifeq ($(PROFILER),yes)
    # Profiling build: release performance + debug symbols + frame pointers.
    # Uses the release-profiling Cargo profile (inherits release, adds
    # debug=line-tables-only, strip=false) so that:
    #   - nanvixd.pdb contains function symbols (resolvable by xperf/WPA)
    #   - kernel.elf retains .symtab (resolvable by the guest profiler)
    #   - Frame pointers are preserved for stack walking
    export BUILD_MODE := release-profiling
    export CARGO_PROFILE := --profile release-profiling
  else
    export BUILD_MODE := release
    export CARGO_PROFILE := --release
  endif
else
export BUILD_MODE := debug
export CARGO_PROFILE :=
endif

#===================================================================================================
# Commands
#===================================================================================================

# Cargo commands for guest target.
export GUEST_CARGO_BUILD_CMD := RUSTFLAGS=$(GUEST_RUST_FLAGS) $(CARGO) build --locked $(GUEST_CARGO_FLAGS)  $(GUEST_CARGO_TARGET) $(CARGO_PROFILE)
export GUEST_CARGO_CLEAN_CMD := RUSTFLAGS=$(GUEST_RUST_FLAGS) $(CARGO) clean $(GUEST_CARGO_FLAGS) $(GUEST_CARGO_TARGET)
export GUEST_CARGO_CHECK_CMD := RUSTFLAGS=$(GUEST_RUST_FLAGS) $(CARGO) check --locked $(GUEST_CARGO_FLAGS)  $(GUEST_CARGO_TARGET) --message-format=json
export GUEST_CARGO_CLIPPY_CMD := RUSTFLAGS=$(GUEST_RUST_FLAGS) $(CARGO) clippy --locked $(GUEST_CARGO_FLAGS) $(GUEST_CARGO_TARGET)
export GUEST_CARGO_FMT_CMD := RUSTFLAGS=$(GUEST_RUST_FLAGS) $(CARGO) fmt

# Note: place cargo-native options (--no-default-features, --message-format, etc.) before
# unstable flags (-Z ...) and --target, so that cargo-verus can reuse the same argument order.
# Regular cargo accepts any order, so this is safe for all commands.
#
# Kernel cargo commands explicitly unset RUSTC_WRAPPER to disable sccache.  The kernel uses a custom
# build-std configuration and a non-standard target triple that can produce incorrect or stale
# artifacts when cached by sccache, including .S assembly files compiled during build-std.
export KERNEL_CARGO_BUILD_CMD := RUSTC_WRAPPER= RUSTFLAGS=$(KERNEL_RUST_FLAGS) $(CARGO) build --locked --no-default-features $(CARGO_PROFILE) $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
export KERNEL_CARGO_CLEAN_CMD := RUSTC_WRAPPER= RUSTFLAGS=$(KERNEL_RUST_FLAGS) $(CARGO) clean $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
export KERNEL_CARGO_CHECK_CMD := RUSTC_WRAPPER= RUSTFLAGS=$(KERNEL_RUST_FLAGS) $(CARGO) check --locked --no-default-features --message-format=json $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
export KERNEL_CARGO_CLIPPY_CMD := RUSTC_WRAPPER= RUSTFLAGS=$(KERNEL_RUST_FLAGS) $(CARGO) clippy --locked --no-default-features $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
export KERNEL_CARGO_FMT_CMD := RUSTFLAGS=$(KERNEL_RUST_FLAGS) $(CARGO) fmt

# Cargo commands for host target.
export HOST_CARGO_BUILD_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) build --locked $(CARGO_PROFILE) --no-default-features
export HOST_CARGO_CLEAN_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) clean
export HOST_CARGO_CHECK_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) check --locked --message-format=json --no-default-features
export HOST_CARGO_CLIPPY_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) clippy --locked --no-default-features
# The coverage target sets COVERAGE=yes to run host tests under cargo-llvm-cov, which builds them
# with coverage instrumentation, in a target directory of its own, and records their coverage
# without reporting it.
ifeq ($(COVERAGE),yes)
HOST_CARGO_TEST := llvm-cov test --no-report
else
HOST_CARGO_TEST := test
endif
export HOST_CARGO_TEST_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) $(HOST_CARGO_TEST) --locked --no-default-features
export HOST_CARGO_FMT_CMD := RUSTFLAGS=$(HOST_RUST_FLAGS) $(CARGO) fmt

# Utility Commands
export RM_CMD := rm -f
export FORCE_RM_CMD := rm -rf
export MKDIR_CMD := mkdir -p
ifeq ($(IS_WINDOWS),yes)
export CP_CMD := cp -f --preserve=timestamps
export SUDO_CMD :=
export SETCAP_CMD :=
else
export CP_CMD := cp -f --preserve
export SUDO_CMD := sudo
export SETCAP_CMD := setcap
endif

#===================================================================================================
# Verus Formal Verification
#===================================================================================================

# Path to the directory containing the Verus executable.
ifeq ($(IS_WINDOWS),yes)
export VERUS_EXECUTABLE_DIR ?= $(or $(USERPROFILE),$(HOME),.)/verus
else
export VERUS_EXECUTABLE_DIR ?= $(HOME)/verus
endif

# List of crates to verify with Verus.
VERUS_CRATES := bitmap sys nanvix-slab arch kernel

# Platform-specific Verus binary name.
ifeq ($(IS_WINDOWS),yes)
  VERUS_BINARY := verus.exe
else
  VERUS_BINARY := verus
endif

# Verus verification command.
# Uses RUSTC_BOOTSTRAP=1 because the Verus rustc wrapper identifies as a stable compiler
# but needs to accept -Z flags passed by -Z build-std.
ifeq ($(IS_WINDOWS),yes)
# On Windows, convert VERUS_EXECUTABLE_DIR to a Unix-style path for the MSYS2 shell
# so that drive-letter colons (e.g., C:\) are not misinterpreted as PATH separators.
  VERUS_PATH_PREFIX = $$(cygpath -u '$(VERUS_EXECUTABLE_DIR)')
else
  VERUS_PATH_PREFIX = $(VERUS_EXECUTABLE_DIR)
endif

export VERUS_VERIFY_CMD = RUSTC_BOOTSTRAP=1 RUSTFLAGS=$(KERNEL_RUST_FLAGS) \
	PATH="$(VERUS_PATH_PREFIX):$$PATH" \
	$(CARGO) verus verify --locked --no-default-features

export VERUS_KERNEL_FEATURES := microvm trace

#===================================================================================================
# Top-Level Targets
#===================================================================================================

# `nanvix_libc` produces the deliverable `libc.a`: the full C library plus the
# Nanvix syscall backend and the process start-of-day driver
# (`__nanvix_libc_start_main`), compiled in a single cargo invocation (one
# unified `sysalloc`). `libc.a` is the only library C applications link against.
#
# `nanvix_libm` produces the standalone math archive `libm.a` (libc_math + the
# nvx panic handler, no sysalloc). Together with `libc.a` and `libnvx_crt0.a` it
# forms the full crt0 + libc + libm replacement for the GCC + newlib toolchain.
ALL_GUEST_STATIC_LIBS := nvx-crt0 nanvix_libc nanvix_libm

# Guest component lists live in dedicated fragments under build/make/lists/ (one
# variable per file) so that adding an entry edits a small, isolated file and
# rarely conflicts across branches. They are defined here — before
# ALL_GUEST_BINARIES below and the consuming build/make/*.mk includes.
include build/make/lists/guest-rust-libs.mk
include build/make/lists/guest-rust-libs-test-list.mk
include build/make/lists/guest-daemons.mk
include build/make/lists/guest-benchmarks.mk
include build/make/lists/guest-applications.mk
include build/make/lists/guest-tests.mk
include build/make/lists/guest-posix-tests.mk

ALL_GUEST_BINARIES := $(ALL_GUEST_DAEMONS) $(ALL_GUEST_BENCHMARKS) $(ALL_GUEST_APPLICATIONS)
ALL_GUEST_BINARIES += $(ALL_GUEST_TESTS)

ALL_WASM_BINARIES := echo-wasm-rust hello-wasm noop-wasm-rust

ALL_HOST_RUST_LIBS := \
	build-utils hostfsd hwloc multibin multiimage net-backend networkd profiler \
	nanvix nanvix-http nanvix-sandbox-config \
	nanvix-terminal syscomm user-vm-api
# Host rlibs excluded on Windows:
#  - syscomm: test code references cfg(unix)-gated SocketAddr::Unix variant.
# networkd stays: its Linux-only modules (framing, epoll), their tests, and their dependencies are
# gated on target_os = "linux", so the rest of the crate is checked, linted, and tested on Windows.
ifeq ($(IS_WINDOWS),yes)
WINDOWS_EXCLUDED_HOST_RLIBS := syscomm
ALL_HOST_RUST_LIBS := $(filter-out $(WINDOWS_EXCLUDED_HOST_RLIBS),$(ALL_HOST_RUST_LIBS))
endif
ALL_HOST_UTILS := echo-client gen-headers mkimage mkramfs strace
ALL_HOST_BINARIES := $(ALL_HOST_UTILS)

#===================================================================================================
# Sysroot Symlink Management
#===================================================================================================

.PHONY: update-sysroot-link
update-sysroot-link:
	@if [ -d "$(SYSROOT_DIR)" ]; then \
		ln -sfn "$(SYSROOT_DIR)" "$(SYSROOT_LINK)" 2>/dev/null || \
			echo "Note: Could not create sysroot symlink (run setup to enable Developer Mode on Windows)."; \
		echo "Linked sysroot -> $(notdir $(SYSROOT_DIR))"; \
	else \
		echo "Warning: Sysroot directory '$(SYSROOT_DIR)' not found; skipping symlink update."; \
	fi

#===================================================================================================
# SCCACHE Statistics
#===================================================================================================

# Dumps SCCACHE statistics if SCCACHE is available.
.PHONY: dump-sccache-stats
dump-sccache-stats:
	@echo ""
	@echo "================================================================================"
	@echo "SCCACHE Statistics"
	@echo "================================================================================"
	@if [ -n "$(SCCACHE)" ] && [ -x "$(SCCACHE)" ]; then \
		$(SCCACHE) --show-stats || echo "Failed to retrieve sccache statistics."; \
	else \
		echo "SCCACHE not available or not configured."; \
	fi
	@echo "================================================================================"
	@echo ""

#===================================================================================================
# Top-Level Build Rules
#===================================================================================================

# Builds everything.
all: all-nanvix
	@$(MAKE_QUIET) update-sysroot-link
	@$(MAKE_QUIET) dump-sccache-stats

# Builds all Nanvix components.
all-nanvix: \
	init \
	all-guest-staticlibs \
	all-guest-binaries \
	all-kernel

ifneq ($(strip $(filter $(MACHINE),microvm)),)
all-nanvix: all-host-binaries all-nanvixd all-uservm all-nanvix-test all-test-kernel-ramfs
# Bundle daemon binaries into per-test multibinary images.
all-nanvix: standalone-images
endif

ifneq ($(strip $(filter $(MACHINE),microvm)),)
all-nanvix: all-nanvix-bench
endif

# Performs local initialization.
#
# Regenerate the bundled C headers from the libc_* Rust crate sources so that
# include/*.h stays in sync with every build. gen-headers only rewrites a
# header when its rendered contents change, so this is a no-op on incremental
# builds where the libc sources are unchanged.
init: init-repo gen-headers

init-repo:
	$(MKDIR_CMD) $(BINARIES_DIR)
	$(MKDIR_CMD) $(LIBRARIES_DIR)
	$(MKDIR_CMD) $(LOGS_DIR)
	@if [ -d .git ]; then git config --local core.hooksPath .githooks; fi

# Cleans build.
clean: \
	clean-guest-staticlibs \
	clean-guest-binaries \
	clean-kernel \
	clean-test-kernel \
	image-clean

ifneq ($(strip $(filter $(MACHINE),microvm)),)
clean: clean-host-binaries clean-nanvixd clean-uservm clean-nanvix-test clean-test-kernel-ramfs standalone-images-clean
clean: clean-nanvix-shim
endif

ifneq ($(strip $(filter $(MACHINE),microvm)),)
clean: clean-nanvix-bench
endif

# The bundled libc artifacts are always built; clean them too.
clean: clean-nanvix-libc-bundle

# The ported POSIX C test suites and their bootable/RAMFS images.
clean: clean-posix-tests

distclean: clean
ifeq ($(IS_WINDOWS),yes)
	$(FORCE_RM_CMD) "$(OBJECTS_DIR)"
else
	if mountpoint -q "$(OBJECTS_DIR)" 2>/dev/null; then \
		find "$(OBJECTS_DIR)" -mindepth 1 -delete || { echo "Error: failed to clean $(OBJECTS_DIR) with find" >&2; exit 1; }; \
	else \
		$(FORCE_RM_CMD) "$(OBJECTS_DIR)"; \
	fi
endif
	$(FORCE_RM_CMD) $(LIBRARIES_DIR)
	$(FORCE_RM_CMD) $(BINARIES_DIR)
	$(FORCE_RM_CMD) $(PYTHON_VENV_DIRECTORY)
	$(FORCE_RM_CMD) $(SYSROOT_DIR)
	$(FORCE_RM_CMD) $(SYSROOT_LINK)

# Installs build artifacts.
install: all-nanvix
	@echo "Installing Nanvix in ${SYSROOT_DIR}..."
	@mkdir -p ${SYSROOT_DIR}/bin
	@mkdir -p ${SYSROOT_DIR}/lib
	@mkdir -p ${SYSROOT_DIR}/etc/scripts
	@cp ${KERNEL} ${SYSROOT_DIR}/bin/
ifneq ($(strip $(filter $(MACHINE),microvm)),)
	@cp ${NANVIXD} ${SYSROOT_DIR}/bin/
	@cp ${MKIMAGE} ${SYSROOT_DIR}/bin/
	@cp ${MKRAMFS} ${SYSROOT_DIR}/bin/
	@cp ${MEMD} ${SYSROOT_DIR}/bin/
	@cp ${PROCD} ${SYSROOT_DIR}/bin/
	@cp ${VFSD} ${SYSROOT_DIR}/bin/
endif
	@cp ${LIBNVX_CRT0} ${SYSROOT_DIR}/lib/
	@cp ${NANVIX_LIBC_BUNDLE_INSTALL_ARTIFACTS} ${SYSROOT_DIR}/lib/
	@rm -rf ${SYSROOT_DIR}/include
	@mkdir -p ${SYSROOT_DIR}/include
	@cp -r ${INCLUDE_DIR}/. ${SYSROOT_DIR}/include/
	@mkdir -p ${SYSROOT_DIR}/etc/scripts/common
	@cp -r ${SCRIPTS_DIR}/common/* ${SYSROOT_DIR}/etc/scripts/common/
	@cp -r ${BUILD_DIR}/user/linker/$(TARGET)/user.ld ${SYSROOT_DIR}/lib/
	@$(MAKE_QUIET) update-sysroot-link

# Generates a JSON manifest with build metadata and git info.
.PHONY: release-generate-manifest
release-generate-manifest:
	@test -n "$(MEMORY_SIZE_MB)" || { echo "ERROR: MEMORY_SIZE is not set"; exit 1; }
	@test -n "$(MEMORY_SIZE_BYTES)" || { echo "ERROR: MEMORY_SIZE_BYTES is not set"; exit 1; }
	@echo "Generating manifest $(MANIFEST_FILE)..."
	@MEMORY_SIZE_MB="$(MEMORY_SIZE_MB)" MEMORY_SIZE_BYTES="$(MEMORY_SIZE_BYTES)" \
		bash $(SCRIPTS_DIR)/generate-manifest.sh $(MANIFEST_FILE) \
		$(RELEASE_VERSION) $(MACHINE) $(TARGET) $(RELEASE_BUILD_MODE) $(LOG_LEVEL)

release: all install release-generate-manifest
	@test -n "$(MEMORY_SIZE_MB)" || { echo "ERROR: MEMORY_SIZE is not set"; exit 1; }
	@echo "Creating release archive ${RELEASE_ARCHIVE} from ${SYSROOT_DIR}..."
	@$(RM_CMD) ${RELEASE_ARCHIVE}
	@tar -cjf ${RELEASE_ARCHIVE} --exclude=./src -C ${SYSROOT_DIR} .

# Shows available make targets and build parameters.
help:
	@echo ""
	@echo "Main Build Targets"
	@echo "  all          Build everything (default target)"
	@echo "  clean        Remove build artifacts and intermediate files"
	@echo "  distclean    Cleans everything"
	@echo "  help         Show this help message"
	@echo "  test         Run unit and system tests sequentially"
	@echo ""
	@echo "Development Targets"
	@echo "  check           Run all validation checks (syntax, compilation)"
	@echo "  format          Fix code formatting issues automatically"
	@echo "  format-check    Check code formatting without fixing"
	@echo "  install         Install build artifacts in the sysroot directory"
	@echo "  release         Create release archive from the sysroot directory"
	@echo "  lint            Fix code linting issues automatically"
	@echo "  lint-check      Check for linting issues without fixing"
	@echo "  spellcheck      Check for spelling errors in source code and documentation"
	@echo "  spellcheck-fix  Fix spelling errors in source code and documentation"
	@echo "  verify          Run Verus formal verification on annotated crates"
	@echo ""
	@echo "Testing Targets"
	@echo "  coverage             Measure the coverage of the unit tests with cargo-llvm-cov"
	@echo "  run-unit-tests       Run unit tests for libraries and components"
	@echo "  run-nanvix-tests     Run system integration tests using nanvix-test"
	@echo "  run-posix-tests      Run the ported POSIX C test suites (standalone)"
	@echo "  test-layout-check    Check that tests live in their own files, not in mainline source"
	@echo ""
	@echo "Execution Targets"
	@echo "  debug    Run system in debug mode"
	@echo "  image    Build system image for deployment"
	@echo "  run      Run system in release mode"
	@echo ""
	@echo "Build Parameters (override with VAR=value, see Parameter Values section below)"
	@echo "  GDB              Enable the GDB server, Linux only (default: $(GDB))"
	@echo "  LOG_LEVEL        Logging verbosity (default: $(LOG_LEVEL))"
	@echo "  MACHINE          Target machine type (default: $(MACHINE))"
	@echo "  MAKE_NO_PRINT    Suppress directory printing in recursive make (default: $(MAKE_NO_PRINT))"
	@echo "  PROFILER         Enable MicroVM profiler (default: $(PROFILER))"
	@echo "  RELEASE          Release build mode (default: $(RELEASE)) [impacts build time]"
	@echo "  SCCACHE          Path to compilation cache binary (default: auto-detected from PATH) [impacts build time]"
	@echo "  SYSROOT_DIR      Sysroot directory (default: $(SYSROOT_DIR))"
	@echo "  TARGET           Target architecture (default: $(TARGET))"
	@echo "  TIMEOUT          Execution timeout in seconds (default: $(TIMEOUT))"
	@echo "  MEMORY_SIZE      Memory size in megabytes (default: $(MEMORY_SIZE))"
	@echo "  VERUS_EXECUTABLE_DIR  Path to directory containing the verus binary (empty: skip verification)"
	@echo ""
	@echo "Parameter Values"
	@echo "  MACHINE         microvm"
	@echo "  TARGET          x86, x86_64"
	@echo "  RELEASE         yes, no"
	@echo "  LOG_LEVEL       trace, debug, info, warn, error, panic"
	@echo "  PROFILER        yes, no"
	@echo "  GDB             yes, no"
	@echo "  MAKE_NO_PRINT   yes, no"

# Verifies all Verus-annotated crates.
.PHONY: verify $(addprefix verify-,$(VERUS_CRATES))
verify: $(addprefix verify-,$(VERUS_CRATES))

# Ensures the correct Verus version is installed before verification.
# When VERUS_EXECUTABLE_DIR is explicitly empty, verification is skipped.
# Otherwise, validates that the verus binary exists at the configured path.
.PHONY: ensure-verus
ensure-verus:
ifeq ($(VERUS_EXECUTABLE_DIR),)
	@echo "VERUS_EXECUTABLE_DIR is empty; skipping verification."
else
	@verus_dir="$(VERUS_EXECUTABLE_DIR)"; \
	if command -v cygpath >/dev/null 2>&1; then \
		verus_dir="$$(cygpath -u "$$verus_dir")"; \
	fi; \
	verus_path="$$verus_dir/$(VERUS_BINARY)"; \
	if [ ! -f "$$verus_path" ]; then \
		echo "Error: VERUS_EXECUTABLE_DIR is set to '$(VERUS_EXECUTABLE_DIR)' but no $(VERUS_BINARY) found there."; \
		exit 1; \
	fi; \
	if [ "$(IS_WINDOWS)" != "yes" ] && [ ! -x "$$verus_path" ]; then \
		echo "Error: $(VERUS_BINARY) at '$$verus_path' is not executable."; \
		exit 1; \
	fi; \
	echo "Using Verus installation at $(VERUS_EXECUTABLE_DIR)."
endif

# Pattern rule for verifying individual library crates.
# Verification is skipped when VERUS_EXECUTABLE_DIR is explicitly empty.
$(filter-out verify-kernel,$(addprefix verify-,$(VERUS_CRATES))): verify-%: ensure-verus
ifeq ($(VERUS_EXECUTABLE_DIR),)
	@true
else
	$(VERUS_VERIFY_CMD) -p $* $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
endif

.PHONY: verify-kernel
verify-kernel: ensure-verus
ifeq ($(VERUS_EXECUTABLE_DIR),)
	@true
else
	$(VERUS_VERIFY_CMD) --features "$(VERUS_KERNEL_FEATURES)" -p kernel $(KERNEL_CARGO_FLAGS) $(KERNEL_CARGO_TARGET)
endif

# Fixes code linting issues.
lint: \
	rust-lint \
	shell-lint

# Checks for linting issues in the code.
lint-check: \
	rust-lint-check \
	shell-lint-check \
	python-lint

# Runs clippy.
rust-lint-check: \
	rust-lint-check-kernel \
	rust-lint-check-guest-binaries \
	rust-lint-check-guest-rlibs \
	rust-lint-check-guest-staticlibs

ifneq ($(strip $(filter $(MACHINE),microvm)),)
rust-lint-check: rust-lint-check-host-binaries rust-lint-check-host-rlibs rust-lint-check-nanvixd rust-lint-check-uservm rust-lint-check-nanvix-test
rust-lint-check: rust-lint-check-nanvix-shim
ifneq ($(IS_WINDOWS),yes)
# Lint the GDB server even when GDB=no, so that it does not break unnoticed.
rust-lint-check: rust-lint-check-uservm-gdb rust-lint-check-nanvixd-gdb
endif
endif

ifneq ($(strip $(filter $(MACHINE),microvm)),)
rust-lint-check: rust-lint-check-nanvix-bench
endif

# Fixes code linting issues.
rust-lint: \
	rust-lint-kernel \
	rust-lint-guest-binaries \
	rust-lint-guest-rlibs \
	rust-lint-guest-staticlibs

ifneq ($(strip $(filter $(MACHINE),microvm)),)
rust-lint: rust-lint-host-binaries rust-lint-host-rlibs rust-lint-nanvixd rust-lint-uservm rust-lint-nanvix-test
rust-lint: rust-lint-nanvix-shim
endif

ifneq ($(strip $(filter $(MACHINE),microvm)),)
rust-lint: rust-lint-nanvix-bench
endif

# Source file lists - use git ls-files if in a git repo, fall back to find.
# This is needed because Docker builds exclude the .git directory.
# On Windows (no sh.exe), the POSIX shell fallback is unavailable, so use
# git ls-files directly; the Docker find fallback is Linux-only regardless.
ifeq ($(IS_WINDOWS),yes)
PYTHON_FILES := $(shell git ls-files -- "*.py")
SHELL_FILES  := $(shell git ls-files -- "*.sh")
else
PYTHON_FILES := $(shell git ls-files -- "*.py" 2>/dev/null || find . -name "*.py" -not -path "*/venv/*" -not -path "*/.venv/*" -not -path "*/__pycache__/*" -not -path "*/toolchain/*" -not -path "*/target/*" -not -path "*/.cargo/*")
SHELL_FILES := $(shell git ls-files -- "*.sh" 2>/dev/null || find . -name "*.sh" -not -path "*/toolchain/*" -not -path "*/target/*" -not -path "*/.cargo/*")
endif

# Directories and patterns to skip during spell checking.  Duplicated on the
# command line with -S because codespell 2.2.x ignores the "skip" key when
# reading a config file via --config. Keep this list in sync with the "skip"
# entry in .codespellrc to avoid drift between the Makefile and config file.
CODESPELL_SKIP := .git,.venv,bin,lib,logs,build,target,toolchain,sysroot-debug,sysroot-release,*.pdf,*.png,*.jpg,*.jpeg,*.ico,*.svg,*.woff,*.woff2,*.eot,*.ttf

# Fixes spelling errors in source code and documentation.
# Run codespell from the Python virtual environment (see python-init), so that
# every host uses the version installed from requirements.txt.
# Pass --config explicitly so that .codespellrc is always honoured,
# even on codespell versions that do not auto-discover it (e.g. 2.2.x).
# Avoid passing $(ALL_SOURCE_FILES) to prevent exceeding the Windows
# command-line length limit.
spellcheck-fix: python-init
	$(PYTHON_VENV_PYTHON) -m codespell_lib --config .codespellrc -S "$(CODESPELL_SKIP)" \
		--write-changes .

# Checks for spelling errors in source code and documentation.
# Run codespell from the Python virtual environment (see python-init), so that
# every host uses the version installed from requirements.txt.
# Pass --config explicitly so that .codespellrc is always honoured,
# even on codespell versions that do not auto-discover it (e.g. 2.2.x).
# Avoid passing $(ALL_SOURCE_FILES) to prevent exceeding the Windows
# command-line length limit.
spellcheck: python-init
	$(PYTHON_VENV_PYTHON) -m codespell_lib --config .codespellrc -S "$(CODESPELL_SKIP)" .

# Checks that tests live in their own files instead of mainline source code (see doc/test.md).
# The checker only uses the Python standard library, so it does not need the virtual environment.
test-layout-check:
	@$(PYTHON) $(SCRIPTS_DIR)/check-test-layout.py

# Fixes code formatting issues.
format: \
	rust-format \
	python-format

# Checks for code formatting issues.
format-check: \
	gen-headers-check \
	rust-format-check \
	python-format-check

# Formats Rust code. rustfmt compiles nothing, so a single run covers every workspace package
# (guest, host, and kernel crates alike) on every host and machine, and a new crate needs no list
# entry. The per-component format targets in build/make/ remain available for direct invocation.
rust-format:
	$(CARGO) fmt --all

# Checks Rust code formatting of every workspace package (see rust-format).
rust-format-check:
	$(CARGO) fmt --all --check

# Python lint variables
PYTHON_VENV_DIRECTORY=$(ROOT_DIR)/.venv

# Detect venv layout: Scripts/ on Windows, bin/ on Linux.
ifeq ($(IS_WINDOWS),yes)
PYTHON_VENV_BIN := $(PYTHON_VENV_DIRECTORY)/Scripts
PYTHON_VENV_PIP := $(PYTHON_VENV_BIN)/pip
PYTHON_VENV_PYTHON := $(PYTHON_VENV_BIN)/python
else
PYTHON_VENV_BIN := $(PYTHON_VENV_DIRECTORY)/bin
PYTHON_VENV_PIP := $(PYTHON_VENV_BIN)/pip3
PYTHON_VENV_PYTHON := $(PYTHON_VENV_BIN)/python3
endif

PY_VERBOSE :=
ifneq ($(VERBOSE),yes)
ifneq ($(IS_WINDOWS),yes)
PY_VERBOSE += >> /dev/null 2>&1
endif
endif

PYTHON_STAMP=$(PYTHON_VENV_DIRECTORY)/.requirements.stamp

# Socket timeout of pip, in seconds. pip's default (15 s) fails a download from PyPI that stalls
# for longer than that. Like pip itself, honor PIP_TIMEOUT from the environment.
PIP_TIMEOUT ?= 60

# Number of attempts to install the Python requirements. pip's --retries does not cover a read
# timeout while pip streams a file, so retry the whole install, after 10 s, then 20 s, and so on.
PIP_INSTALL_ATTEMPTS := 3

PIP_INSTALL_CMD := $(PYTHON_VENV_PIP) install --timeout $(PIP_TIMEOUT) \
	-r $(ROOT_DIR)/requirements.txt

python-init: $(PYTHON_STAMP)

# PY_VERBOSE applies to every attempt but the last, which always shows pip's output, so that a
# persistent failure shows pip's error. The stamp is updated only after a successful install.
$(PYTHON_STAMP): $(ROOT_DIR)/requirements.txt
	@if [ ! -f "$(PYTHON_VENV_PIP)" ] && [ ! -f "$(PYTHON_VENV_PIP).exe" ]; then \
		$(FORCE_RM_CMD) $(PYTHON_VENV_DIRECTORY); \
		$(PYTHON) -m venv $(PYTHON_VENV_DIRECTORY); \
	fi
	@attempt=1; max=$(PIP_INSTALL_ATTEMPTS); \
	while [ $$attempt -lt $$max ]; do \
		if $(PIP_INSTALL_CMD) $(PY_VERBOSE); then exit 0; fi; \
		delay=$$((attempt * 10)); \
		echo "WARNING: pip install failed (attempt $$attempt/$$max), retrying in $${delay}s." >&2; \
		sleep $$delay; \
		attempt=$$((attempt + 1)); \
	done; \
	$(PIP_INSTALL_CMD) || { echo "ERROR: pip install failed (attempt $$attempt/$$max)." >&2; exit 1; }
	@touch $(PYTHON_STAMP)

python-format: python-init
	@$(PYTHON_VENV_PYTHON) -m black $(PYTHON_FILES) $(PY_VERBOSE)

python-format-check: python-init
	@$(PYTHON_VENV_PYTHON) -m black --check $(PYTHON_FILES) $(PY_VERBOSE)

python-lint: python-init
	@$(PYTHON_VENV_PYTHON) -m flake8 $(PYTHON_FILES) $(PY_VERBOSE)

# Runs Python unit tests for the build backend (z.py).
test-python: python-init
	@$(PYTHON_VENV_PYTHON) -m unittest discover -s tests -p "test_*.py" $(PY_VERBOSE)

# Header generator binary (always built with the default dev profile).
#
# The generator is built and run in separate steps rather than with `cargo run --quiet`: when a
# process spawned by Cargo fails (e.g., the rustc wrapper), `cargo run --quiet` exits with that
# process's status but suppresses its error output, leaving the failure undiagnosable.
GEN_HEADERS_BIN := $(OBJECTS_DIR)/debug/gen-headers$(CARGO_EXE_SUFFIX)

# Generates C headers from Rust libc crate sources.
.PHONY: gen-headers
gen-headers:
	@$(CARGO) build --locked --quiet -p gen-headers
	@$(GEN_HEADERS_BIN)

# Checks that generated C headers are up to date.
.PHONY: gen-headers-check
gen-headers-check:
	@$(CARGO) build --locked --quiet -p gen-headers
	@$(GEN_HEADERS_BIN) --check

# Checks for linting issues in shell scripts.
shell-lint-check:
	@command -v shellcheck >/dev/null 2>&1 || { \
		echo "ERROR: shell-lint-check needs 'shellcheck' on PATH (run setup to install it)."; \
		exit 1; \
	}
	@shellcheck -S warning $(SHELL_FILES)

# Fixes code linting issues in shell scripts.
# Run the script through /bin/bash rather than its shebang or a bare `bash`: on Windows, those may
# resolve to the WSL launcher instead of the MSYS bash from Git for Windows that runs the recipes.
shell-lint:
	@/bin/bash scripts/shell-lint-fix.sh

check: \
	check-kernel \
	check-guest-binaries \
	check-guest-rlibs \
	check-guest-staticlibs

ifneq ($(strip $(filter $(MACHINE),microvm)),)
check: check-host-binaries check-host-rlibs check-nanvixd check-uservm check-nanvix-test
check: check-nanvix-shim
endif

ifneq ($(strip $(filter $(MACHINE),microvm)),)
check: check-nanvix-bench
endif

#===================================================================================================
# Build Rules for Running and Debugging
#===================================================================================================

# Runs system in release mode.
run: image
	RUST_LOG=$(LOG_LEVEL) $(NANVIXD) -console-file /dev/stdout -log-dir $(LOGS_DIR) -- $(IMAGE)

# Runs system in debug mode.
debug: image
	RUST_LOG=$(LOG_LEVEL) $(NANVIXD) -console-file /dev/stdout -log-dir $(LOGS_DIR) -- $(IMAGE)

#===================================================================================================
# Build Rules for Test Kernel RAMFS Image
#===================================================================================================

# Seed directory used to build the test-kernel-ramfs.img.
TEST_KERNEL_RAMFS_SEED := $(BINARIES_DIR)/test-kernel-ramfs-seed
TEST_KERNEL_RAMFS_IMG  := $(BINARIES_DIR)/test-kernel-ramfs.img

# Generates a FAT32 RAMFS image for the test-kernel, test-mmio-fault, and test-mmio-revoke regression
# tests. The image is created from a small seed directory using mkramfs.
.PHONY: all-test-kernel-ramfs clean-test-kernel-ramfs
all-test-kernel-ramfs: $(TEST_KERNEL_RAMFS_IMG)

$(TEST_KERNEL_RAMFS_IMG): $(TEST_KERNEL_RAMFS_SEED)/marker.txt all-host-binaries-mkramfs
	$(MKRAMFS) -o $(TEST_KERNEL_RAMFS_IMG) $(TEST_KERNEL_RAMFS_SEED)

$(TEST_KERNEL_RAMFS_SEED)/marker.txt:
	@$(MKDIR_CMD) $(TEST_KERNEL_RAMFS_SEED)
	@echo "test-kernel ramfs marker" > $@

clean-test-kernel-ramfs:
	$(FORCE_RM_CMD) $(TEST_KERNEL_RAMFS_SEED)
	$(RM_CMD) $(TEST_KERNEL_RAMFS_IMG)

#===================================================================================================
# Build Rules for System Image
#===================================================================================================

# Builds the system image.
image: all-nanvix
	$(MKIMAGE) -o $(IMAGE) \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT)\;procd \
		$(BINARIES_DIR)/memd.$(EXEC_FORMAT)\;memd \
		$(BINARIES_DIR)/vfsd.$(EXEC_FORMAT)\;vfsd \
		$(BINARIES_DIR)/test-rust-testd.$(EXEC_FORMAT)\;testd

image-clean:
	$(RM_CMD) $(IMAGE)

# Standalone tests whose image bundles only procd. The kernel-interface test owns the RAMFS MMIO
# region directly, so vfsd must remain absent. It also runs as a bare ELF, without procd, where the
# kernel releases lifecycle records as they commit instead of retaining them for procd.
STANDALONE_PROCD_ONLY_TESTS := test-rust-kernel

# Guest binaries that are bundled into a ramfs image rather than launched directly, so they must
# not have a standalone .initrd of their own. The execv targets are loaded at runtime by
# test-rust-execv-test (the small target as `/target` in test-rust-execv-test.img, the large target as `/target` in
# test-rust-execv-big-test.img).
STANDALONE_RAMFS_ONLY_BINARIES := test-rust-execv-target test-rust-execv-big-target test-rust-fork-exec-vfsd-target test-rust-fork-exec-write-target test-rust-fork-exec-loop-target test-rust-fork-exec-pipe-bulk-target test-rust-fork-exec-pipe-loop-target test-rust-fork-exec-argv-space-target test-rust-session-target

# List of standalone test binaries that need multibinary images with daemons.
# Each image bundles procd, memd, vfsd, and the test binary itself.
# NOTE: ALL_POSIX_TESTS are intentionally NOT bundled here. The ported POSIX C
# test suites build their own standalone images (with custom argv[0]/env) in
# build/make/posix-tests.mk.
STANDALONE_TEST_BINARIES := $(filter-out $(STANDALONE_PROCD_ONLY_TESTS) $(STANDALONE_RAMFS_ONLY_BINARIES),$(ALL_GUEST_TESTS)) $(ALL_GUEST_BENCHMARKS) $(ALL_GUEST_APPLICATIONS)

.PHONY: standalone-images standalone-images-clean

# Resolved .initrd target paths.
#
# These are emitted as one-recipe-per-image rules so that each mkimage invocation is its own
# command line. The chained form blows past the Windows command-line length limit (8191 chars
# under cmd.exe-style argument passing) when absolute paths are long, truncating arguments
# mid-path and producing 'invalid entry' errors from mkimage.
STANDALONE_WITH_VFS_INITRDS := $(STANDALONE_TEST_BINARIES:%=$(BINARIES_DIR)/%.initrd)
STANDALONE_PROCD_ONLY_INITRDS := $(STANDALONE_PROCD_ONLY_TESTS:%=$(BINARIES_DIR)/%.initrd)

# Reuse the argument-reporting guest with baked arguments to test runtime replacement.
INITRD_ARGS_TEST_IMAGE := $(BINARIES_DIR)/test-initrd-args.initrd

$(INITRD_ARGS_TEST_IMAGE): \
		$(BINARIES_DIR)/test-rust-cmdline-env-nostd.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/memd.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/vfsd.$(EXEC_FORMAT) \
		$(MKIMAGE) \
		$(BINARIES_DIR)/.last-build-config
	$(MKIMAGE) -o $@ \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT)\;procd \
		$(BINARIES_DIR)/memd.$(EXEC_FORMAT)\;memd \
		$(BINARIES_DIR)/vfsd.$(EXEC_FORMAT)\;vfsd \
		"$(BINARIES_DIR)/test-rust-cmdline-env-nostd.$(EXEC_FORMAT);app baked arguments;BAKED=old"

# Build configuration guard.
#
# Staging preserves timestamps, so returning to an older Cargo configuration can leave newer
# shared-path images looking up to date. Invalidate those outputs when the configuration changes.
# The sentinel is a normal prerequisite: Make may have cached an output's mtime before the guard
# removes it, so deletion alone through an order-only prerequisite does not ensure a rebuild.
BUILD_CONFIG := $(TARGET)-$(BUILD_MODE)-$(LOG_LEVEL)-$(MEMORY_SIZE_MB)
BUILD_CONFIG_SENTINEL := $(BINARIES_DIR)/.last-build-config

.PHONY: build-config-guard
build-config-guard:
	@mkdir -p $(BINARIES_DIR)
	@if [ "$$(cat '$(BUILD_CONFIG_SENTINEL)' 2>/dev/null)" != "$(BUILD_CONFIG)" ]; then \
		echo "[build-config-guard] Configuration '$(BUILD_CONFIG)' differs from last build; removing stale guest test images from $(BINARIES_DIR)"; \
		$(RM_CMD) $(BINARIES_DIR)/*.initrd $(BINARIES_DIR)/test-c-*.elf $(BINARIES_DIR)/posix-tests-ramfs*.img && \
		printf '%s\n' '$(BUILD_CONFIG)' > '$(BUILD_CONFIG_SENTINEL)'; \
	fi

$(BUILD_CONFIG_SENTINEL): build-config-guard ;

# Bridge from the side-effect-producing build targets to the actual ELF/mkimage files they
# leave in $(BINARIES_DIR). These rules have an empty recipe (the trailing `;`) and a normal
# prerequisite on the underlying build target.
#
# For guest ELFs we depend on the batched `all-guest-binaries` target rather than on the
# per-package `all-guest-binaries-<pkg>` ones: requesting many .initrd outputs at once would
# otherwise spawn one `cargo build -p <pkg>` per bundled binary, which adds significant
# overhead (especially on Windows) even when each invocation is a cargo no-op. Depending on the
# batched target collapses this to a single cargo invocation per build.
#
# The build targets are pseudo-targets (they never produce a file matching their own name) and
# are therefore always considered out of date by Make. The recipes inside them invoke cargo,
# which handles source-level incrementality and only touches the ELF/mkimage binary when its
# Rust sources actually changed (CP_CMD preserves timestamps, see above). Downstream consumers
# (the per-image rules below) key off that mtime via normal prerequisites, giving us both
# correct rebuilds when sources change and minimal mkimage work when they don't.
$(BINARIES_DIR)/%.$(EXEC_FORMAT): all-guest-binaries ;
$(MKIMAGE): all-host-binaries-mkimage ;

# Per-image rules.
#
# Each .initrd lists the actual files it bundles (the daemons, the guest ELF, and mkimage
# itself) as normal prerequisites, so an incremental `make standalone-images` only re-runs
# mkimage for images whose inputs have actually changed.
#
# Do not depend on all-nanvix here because all-nanvix depends on standalone-images, which would
# create a circular dependency.
$(STANDALONE_WITH_VFS_INITRDS): $(BINARIES_DIR)/%.initrd: \
		$(BINARIES_DIR)/%.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/memd.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/vfsd.$(EXEC_FORMAT) \
		$(MKIMAGE) \
		$(BUILD_CONFIG_SENTINEL)
	$(MKIMAGE) -o $@ \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT)\;procd \
		$(BINARIES_DIR)/memd.$(EXEC_FORMAT)\;memd \
		$(BINARIES_DIR)/vfsd.$(EXEC_FORMAT)\;vfsd \
		$(BINARIES_DIR)/$*.$(EXEC_FORMAT)\;$*

$(STANDALONE_PROCD_ONLY_INITRDS): $(BINARIES_DIR)/%.initrd: \
		$(BINARIES_DIR)/%.$(EXEC_FORMAT) \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT) \
		$(MKIMAGE) \
		$(BUILD_CONFIG_SENTINEL)
	$(MKIMAGE) -o $@ \
		$(BINARIES_DIR)/procd.$(EXEC_FORMAT)\;procd \
		$(BINARIES_DIR)/$*.$(EXEC_FORMAT)\;$*

# Build standalone multibinary images for all test/benchmark/application binaries. Uses .initrd
# extension to avoid collisions with other build artifacts (e.g., vfs-test.img).
standalone-images: $(STANDALONE_WITH_VFS_INITRDS) $(STANDALONE_PROCD_ONLY_INITRDS) $(INITRD_ARGS_TEST_IMAGE)
	@echo "Standalone images built successfully."

standalone-images-clean:
	$(foreach bin,$(STANDALONE_TEST_BINARIES),$(RM_CMD) $(BINARIES_DIR)/$(bin).initrd ;)
	$(foreach bin,$(STANDALONE_PROCD_ONLY_TESTS),$(RM_CMD) $(BINARIES_DIR)/$(bin).initrd ;)
	$(RM_CMD) $(INITRD_ARGS_TEST_IMAGE)

#===================================================================================================
# Build Rules for Running Tests
#===================================================================================================

.PHONY: test
test:
	@$(MAKE) run-unit-tests
ifneq ($(strip $(filter $(MACHINE),microvm)),)
ifneq ($(IS_WINDOWS),yes)
	@$(MAKE) test-uservm
endif
	@$(MAKE) run-kernel-tests
	@$(MAKE) run-smoke-test
	@$(MAKE) run-nanvix-tests
	@$(MAKE) run-posix-tests
endif

# Targets of the Rust unit tests that run-unit-tests runs on the host. Add new ones here, rather than
# to run-unit-tests, so that the coverage target measures them too.
RUST_UNIT_TEST_TARGETS := test-guest-rlibs test-guest-daemons

ifneq ($(strip $(filter $(MACHINE),microvm)),)
RUST_UNIT_TEST_TARGETS += test-nanvix-bench test-nanvixd test-host-binaries-mkramfs

# On Windows, test selected host components (other host rlibs have Unix-only test dependencies).
ifeq ($(IS_WINDOWS),yes)
RUST_UNIT_TEST_TARGETS += test-uservm test-nanvix-test test-host-rlib-build-utils \
	test-host-rlib-hostfsd test-host-rlib-net-backend test-host-rlib-networkd test-nanvix-shim
else
RUST_UNIT_TEST_TARGETS += test-host-rlibs test-nanvix-shim test-nanvix-test
# The tests of the KVM backend of uservm need a KVM device, which the CI Build jobs lack, so the
# test target runs all uservm tests (test-uservm) instead, as does the CI Test Extras job. Test the
# GDB server here even when GDB=no, so that it does not break unnoticed.
RUST_UNIT_TEST_TARGETS += test-uservm-gdb
endif
endif

run-unit-tests: all-nanvix $(RUST_UNIT_TEST_TARGETS)

# Python unit tests for the build backend (z.py). Linux-only (venv not available on Windows).
ifneq ($(IS_WINDOWS),yes)
run-unit-tests: test-python
endif

# Test targets whose coverage the coverage target measures (by default, the Rust unit tests of
# run-unit-tests), and directory of its reports.
COVERAGE_TESTS ?= $(RUST_UNIT_TEST_TARGETS)
COVERAGE_DIR ?= $(OBJECTS_DIR)/llvm-cov

# cargo-llvm-cov leaves the sources of dependencies out of its reports by matching their paths with
# CARGO_HOME, which this Makefile rewrites with forward slashes on Windows: there, the reports get
# it back with backslashes, the separators of these paths.
ifeq ($(IS_WINDOWS),yes)
COVERAGE_REPORT_CMD := CARGO_HOME='$(subst /,\,$(CARGO_HOME))' $(CARGO) llvm-cov report
else
COVERAGE_REPORT_CMD := $(CARGO) llvm-cov report
endif

# cargo-llvm-cov also leaves test files out of its reports, but only those under tests/ and those
# named tests.rs or <name>_tests.rs: the reports leave out the other test files of the test layout
# too (test.rs, <name>_test.rs, and test_<name>.rs), with either path separator.
COVERAGE_REPORT_CMD += --ignore-filename-regex '[/\\](test|[^/\\]*_test|test_[^/\\]*)\.rs$$'

# Measures the coverage of host tests with cargo-llvm-cov, and writes an HTML report and an lcov
# file to COVERAGE_DIR (see doc/test.md). The tests run on the host, so the report covers the host
# crates, and the guest libraries and daemons built with std, but neither the kernel nor the code
# that runs only in guests.
.PHONY: coverage
coverage:
	@$(CARGO) llvm-cov --version >/dev/null 2>&1 || { \
		echo "ERROR: coverage needs cargo-llvm-cov (see Measuring Coverage in doc/test.md)."; \
		exit 1; \
	}
	$(CARGO) llvm-cov clean --workspace
	@$(MAKE_QUIET) COVERAGE=yes $(COVERAGE_TESTS)
	$(FORCE_RM_CMD) "$(COVERAGE_DIR)/html" "$(COVERAGE_DIR)/lcov.info"
	$(COVERAGE_REPORT_CMD) --html --output-dir "$(COVERAGE_DIR)"
	$(COVERAGE_REPORT_CMD) --lcov --output-path "$(COVERAGE_DIR)/lcov.info"
	$(COVERAGE_REPORT_CMD)
	@echo "Coverage reports: $(COVERAGE_DIR)/html/index.html and $(COVERAGE_DIR)/lcov.info"

# Share standalone test coverage across hosts.
NANVIX_TEST_CONFIG := test/test-standalone.toml

NANVIX_TEST_BIN := $(BINARIES_DIR)/nanvix-test.$(HOST_BIN_EXT)

# Log level of nanvix-test: that of the build, but at least info for nanvix-test itself, so that it
# names each test as it starts and reports how long it took. nanvixd inherits this variable, but
# the filter of nanvix-test does not apply to it, so it still logs at the level of the build.
NANVIX_TEST_RUST_LOG := $(LOG_LEVEL)
ifeq ($(filter trace debug info,$(LOG_LEVEL)),)
NANVIX_TEST_RUST_LOG := $(LOG_LEVEL),nanvix_test=info
endif

.PHONY: run-nanvix-tests
run-nanvix-tests: all-nanvix
	@echo "Running integration tests with configuration: $(NANVIX_TEST_CONFIG)"
	RUST_LOG=$(NANVIX_TEST_RUST_LOG) $(NANVIX_TEST_BIN) $(NANVIX_TEST_CONFIG)

# Expected VM exit code for the smoke test image.
# testd deliberately triggers a page fault as its final test; the kernel kills it
# with ErrorCode::Interrupted (4) and procd propagates that status as the VM exit code.
SMOKE_TEST_EXPECTED_EXIT_CODE := 4

# Kernel magic string emitted at debug log level during boot.
SMOKE_TEST_MAGIC_STRING := hello, world!

# Smoke test: boot the system image and verify correct behavior.
# - Release mode (RELEASE=yes): validates the VM exits with the expected status code.
# - Debug mode (RELEASE=no): validates the kernel magic string appears in console
#   output AND the VM exits with the expected status code (the magic string is
#   compiled out of release builds, so it can only be checked in debug builds).
#
# Driven by a single cross-platform Python helper (scripts/run-smoke-test.py)
# that auto-detects the host OS: on Linux it launches nanvixd directly; on
# Windows it launches nanvixd.exe under WHP.
.PHONY: run-smoke-test
SMOKE_TEST_CMD := $(PYTHON) $(SCRIPTS_DIR)/run-smoke-test.py \
	$(MACHINE) $(IMAGE) \
	--timeout $(TIMEOUT) \
	--magic-string "$(SMOKE_TEST_MAGIC_STRING)" \
	--expected-exit-code $(SMOKE_TEST_EXPECTED_EXIT_CODE) \
	--log-dir $(LOGS_DIR)

run-smoke-test: image
ifeq ($(RELEASE),yes)
	@echo "Running smoke test (expected exit code=$(SMOKE_TEST_EXPECTED_EXIT_CODE))..."
	@$(SMOKE_TEST_CMD) --release
else
	@echo "Running smoke test (magic string + expected exit code=$(SMOKE_TEST_EXPECTED_EXIT_CODE))..."
	@$(SMOKE_TEST_CMD)
endif

#===================================================================================================
# Build Rules for Generic Guest Static Libraries
#===================================================================================================

include build/make/generic-guest-staticlibs.mk

#===================================================================================================
# Build Rules for Bundled Nanvix C Library Artifacts (libc.a / libc.so)
#===================================================================================================

include build/make/nanvix-libc-artifacts.mk

#===================================================================================================
# Build Rules for the Guest C Toolchain and Ported POSIX C Test Suites
#===================================================================================================

# guest-c-apps.mk must come after nanvix-libc-artifacts.mk (it references
# NANVIX_LIBC_BUNDLE_AR). The dlfcn test libraries and POSIX tests then reuse the
# GUEST_C_APP_* toolchain definitions.
include build/make/guest-c-apps.mk
include build/make/dlfcn-test-libs.mk
include build/make/posix-tests.mk

#===================================================================================================
# Build Rules for Guest Rust Libraries
#===================================================================================================

include build/make/generic-guest-rlibs.mk

#===================================================================================================
# Build Rules for Generic Guest Binaries
#===================================================================================================

include build/make/generic-guest-binaries.mk

#===================================================================================================
# Build Rules for Kernel Binary
#===================================================================================================

include build/make/kernel.mk

#===================================================================================================
# Build Rules for Generic Host Rust Libraries
#===================================================================================================

include build/make/generic-host-rlibs.mk

#===================================================================================================
# Build Rules for Nanvix Bench
#===================================================================================================

include build/make/nanvix-bench.mk

#===================================================================================================
# Build Rules for Nanvix Test
#===================================================================================================

include build/make/nanvix-test.mk

#===================================================================================================
# Build Rules for Nanvix Daemon
#===================================================================================================

include build/make/nanvixd.mk

#===================================================================================================
# Build Rules for Generic Host Binaries
#===================================================================================================

include build/make/generic-host-binaries.mk

#===================================================================================================
# Build Rules for UserVM
#===================================================================================================

include build/make/uservm.mk

#===================================================================================================
# Build Rules for Nanvix Shim
#===================================================================================================

include build/make/nanvix-shim.mk
