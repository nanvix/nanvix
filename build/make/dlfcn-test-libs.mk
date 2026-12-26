# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

#===================================================================================================
# Dynamic-Linking Test Libraries
#===================================================================================================
#
# Builds the libmul shared-library fixtures used by the Rust and POSIX dlfcn
# integration suites. The fixtures follow the active guest ABI and are staged
# in lib/ for inclusion in the standalone and POSIX RAMFS images.

DLFCN_TEST_LIB_SOURCE := $(SOURCES_DIR)/tests/integration/test-rust-dlfcn/libs/mul.c
DLFCN_TEST_LIB_PROBE_SOURCE := $(SOURCES_DIR)/tests/integration/test-c-dlfcn/libs/probe.c
DLFCN_TEST_LIB_ALIGNED_SOURCE := $(SOURCES_DIR)/tests/integration/test-c-dlfcn/libs/aligned.c
DLFCN_TEST_LIB_SLOWDTOR_SOURCE := $(SOURCES_DIR)/tests/integration/test-c-fork-locks/libs/slowdtor.c
DLFCN_TEST_LIB_OBJDIR := $(OBJECTS_DIR)/dlfcn-test-libs/$(TARGET)
DLFCN_TEST_LIB_OBJECT := $(DLFCN_TEST_LIB_OBJDIR)/mul.o
DLFCN_TEST_LIB_PROBE_OBJECT := $(DLFCN_TEST_LIB_OBJDIR)/probe.o
DLFCN_TEST_LIB_ALIGNED_OBJECT := $(DLFCN_TEST_LIB_OBJDIR)/aligned.o
DLFCN_TEST_LIB_SLOWDTOR_OBJECT := $(DLFCN_TEST_LIB_OBJDIR)/slowdtor.o
DLFCN_TEST_LIB_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul.so
DLFCN_TEST_LIB_PIE_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul-pie.so
DLFCN_TEST_LIB_HIGH_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul-high.so
DLFCN_TEST_LIB_HIGH_GNU_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul-high-gnu.so
DLFCN_TEST_LIB_TOO_HIGH_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul-too-high.so
DLFCN_TEST_LIB_ALIGNED_SO := $(DLFCN_TEST_LIB_OBJDIR)/libmul-aligned.so
DLFCN_TEST_LIB_SLOWDTOR_SO := $(DLFCN_TEST_LIB_OBJDIR)/libslowdtor.so

ifeq ($(TARGET),x86_64)
DLFCN_TEST_LIB_CFLAGS := -m64 -march=x86-64 -mno-red-zone
else
DLFCN_TEST_LIB_CFLAGS := -m32 -march=pentiumpro
endif
# Project headers only, as for the guest C applications (see guest-c-apps.mk):
# -nostdinc drops the compiler's resource-directory headers, and the freestanding
# headers that the fixtures include (stdint.h) come from the vendored include/.
DLFCN_TEST_LIB_CFLAGS += -nostdlib -ffreestanding -nostdinc -isystem $(ROOT_DIR)/include \
	-fPIC -fno-builtin -fno-stack-protector -O0 -std=c17
DLFCN_TEST_LIB_LDFLAGS := -shared -m$(NANVIX_LIBC_ELF_EMULATION) -z notext \
	--hash-style=sysv

# Every rule of this file that compiles or links a fixture also depends on this
# file, which defines their commands and flags (as do the fixtures of
# test-c-dlfcn-init-runpath that posix-tests.mk links at a nonzero address, with
# the option that this file selects): make tracks prerequisites, not recipes, so
# this rebuilds them in an existing build when one of these commands or flags
# changes. The file is not a linker input: the recipes name their inputs.
DLFCN_TEST_LIBS_MAKEFILE := $(BUILD_DIR)/make/dlfcn-test-libs.mk

$(DLFCN_TEST_LIB_OBJECT): $(DLFCN_TEST_LIB_SOURCE) $(DLFCN_TEST_LIBS_MAKEFILE)
	@command -v $(firstword $(GUEST_C_APP_CC)) >/dev/null 2>&1 || { \
		echo "ERROR: dlfcn tests need '$(firstword $(GUEST_C_APP_CC))' on PATH to build libmul."; \
		exit 1; \
	}
	@$(MKDIR_CMD) $(dir $@)
	@echo "[dlfcn-test] compiling libmul for $(TARGET)"
	$(GUEST_C_APP_CC) $(DLFCN_TEST_LIB_CFLAGS) -c $< -o $@

$(DLFCN_TEST_LIB_SO): $(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libmul.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(DLFCN_TEST_LIB_LDFLAGS) $< -o $@

# Both test paths intentionally load the same shared object under different
# names. The second name distinguishes the executable-mode test case.
$(DLFCN_TEST_LIB_PIE_SO): $(DLFCN_TEST_LIB_SO)
	$(CP_CMD) $< $@

# Copies of libmul whose lowest loadable segment is linked at a nonzero address:
# below the unified mmap region, so that the loader can load the library at a
# higher address, and above it, so that the loader cannot load it at all. The
# first copy also carries a relocation probe, a relative relocation whose addend
# has the sign bit set (see test-c-dlfcn/libs/probe.c). The option that sets
# the base address follows the linker in NANVIX_LIBC_LD, as its --version
# reports it: ld.lld rejects -Ttext-segment, and GNU ld accepts --image-base for
# ELF only since binutils 2.44. Both variables are expanded, and the linker
# probed, only when a copy is linked. Set DLFCN_TEST_LIB_BASE_OPTION to use
# another linker. The copy of libctor.so that test-c-dlfcn-init-runpath loads
# from a nonzero address is linked the same way (see posix-tests.mk).
DLFCN_TEST_LIB_LD_VERSION = $(shell $(NANVIX_LIBC_LD) --version 2>/dev/null)
DLFCN_TEST_LIB_BASE_OPTION ?= \
	$(if $(findstring LLD,$(DLFCN_TEST_LIB_LD_VERSION)),--image-base,-Ttext-segment)

$(DLFCN_TEST_LIB_PROBE_OBJECT): $(DLFCN_TEST_LIB_PROBE_SOURCE) $(DLFCN_TEST_LIBS_MAKEFILE)
	@$(MKDIR_CMD) $(dir $@)
	@echo "[dlfcn-test] compiling the relocation probe for $(TARGET)"
	$(GUEST_C_APP_CC) $(DLFCN_TEST_LIB_CFLAGS) -c $< -o $@

$(DLFCN_TEST_LIB_HIGH_SO): $(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIB_PROBE_OBJECT) \
		$(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libmul-high.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(DLFCN_TEST_LIB_LDFLAGS) $(DLFCN_TEST_LIB_BASE_OPTION)=0x10000000 \
		$(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIB_PROBE_OBJECT) -o $@

$(DLFCN_TEST_LIB_TOO_HIGH_SO): $(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libmul-too-high.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(DLFCN_TEST_LIB_LDFLAGS) $(DLFCN_TEST_LIB_BASE_OPTION)=0xf0000000 $< -o $@

# A copy of libmul linked at 0x10000000 with a GNU hash table only (.gnu.hash),
# which the loader prefers to the SysV one, so that test-c-dlfcn can also check
# the bounds of that table in a malformed copy.
$(DLFCN_TEST_LIB_HIGH_GNU_SO): $(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libmul-high-gnu.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(filter-out --hash-style=sysv,$(DLFCN_TEST_LIB_LDFLAGS)) --hash-style=gnu \
		$(DLFCN_TEST_LIB_BASE_OPTION)=0x10000000 $< -o $@

# A copy of libmul with an object aligned to 64 KiB (see test-c-dlfcn/libs/aligned.c), linked with a
# maximum page size of 64 KiB, so that every linker aligns each of its loadable segments (p_align)
# to 64 KiB: the loader must load the library at an address that keeps the object aligned.
$(DLFCN_TEST_LIB_ALIGNED_OBJECT): $(DLFCN_TEST_LIB_ALIGNED_SOURCE) $(DLFCN_TEST_LIBS_MAKEFILE)
	@$(MKDIR_CMD) $(dir $@)
	@echo "[dlfcn-test] compiling the aligned object for $(TARGET)"
	$(GUEST_C_APP_CC) $(DLFCN_TEST_LIB_CFLAGS) -c $< -o $@

$(DLFCN_TEST_LIB_ALIGNED_SO): $(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIB_ALIGNED_OBJECT) \
		$(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libmul-aligned.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(DLFCN_TEST_LIB_LDFLAGS) -z max-page-size=0x10000 \
		$(DLFCN_TEST_LIB_OBJECT) $(DLFCN_TEST_LIB_ALIGNED_OBJECT) -o $@

# A library whose destructor the test can hold (see test-c-fork-locks/libs/slowdtor.c), which cases
# 19 and 20 of test-c-fork-locks load and unload while they fork children.
$(DLFCN_TEST_LIB_SLOWDTOR_OBJECT): $(DLFCN_TEST_LIB_SLOWDTOR_SOURCE) $(DLFCN_TEST_LIBS_MAKEFILE)
	@$(MKDIR_CMD) $(dir $@)
	@echo "[dlfcn-test] compiling libslowdtor for $(TARGET)"
	$(GUEST_C_APP_CC) $(DLFCN_TEST_LIB_CFLAGS) -c $< -o $@

$(DLFCN_TEST_LIB_SLOWDTOR_SO): $(DLFCN_TEST_LIB_SLOWDTOR_OBJECT) $(DLFCN_TEST_LIBS_MAKEFILE)
	@echo "[dlfcn-test] linking libslowdtor.so for $(TARGET)"
	$(NANVIX_LIBC_LD) $(DLFCN_TEST_LIB_LDFLAGS) $< -o $@

.PHONY: all-dlfcn-test-libs clean-dlfcn-test-libs

all-dlfcn-test-libs: $(DLFCN_TEST_LIB_SO) $(DLFCN_TEST_LIB_PIE_SO) $(DLFCN_TEST_LIB_HIGH_SO) \
		$(DLFCN_TEST_LIB_HIGH_GNU_SO) $(DLFCN_TEST_LIB_TOO_HIGH_SO) $(DLFCN_TEST_LIB_ALIGNED_SO) \
		$(DLFCN_TEST_LIB_SLOWDTOR_SO)
	@$(MKDIR_CMD) $(LIBRARIES_DIR)
	$(CP_CMD) $(DLFCN_TEST_LIB_SO) $(LIBRARIES_DIR)/libmul.so
	$(CP_CMD) $(DLFCN_TEST_LIB_PIE_SO) $(LIBRARIES_DIR)/libmul-pie.so
	$(CP_CMD) $(DLFCN_TEST_LIB_HIGH_SO) $(LIBRARIES_DIR)/libmul-high.so
	$(CP_CMD) $(DLFCN_TEST_LIB_HIGH_GNU_SO) $(LIBRARIES_DIR)/libmul-high-gnu.so
	$(CP_CMD) $(DLFCN_TEST_LIB_TOO_HIGH_SO) $(LIBRARIES_DIR)/libmul-too-high.so
	$(CP_CMD) $(DLFCN_TEST_LIB_ALIGNED_SO) $(LIBRARIES_DIR)/libmul-aligned.so
	$(CP_CMD) $(DLFCN_TEST_LIB_SLOWDTOR_SO) $(LIBRARIES_DIR)/libslowdtor.so

clean-dlfcn-test-libs:
	$(FORCE_RM_CMD) $(OBJECTS_DIR)/dlfcn-test-libs
	$(RM_CMD) $(LIBRARIES_DIR)/libmul.so $(LIBRARIES_DIR)/libmul-pie.so \
		$(LIBRARIES_DIR)/libmul-high.so $(LIBRARIES_DIR)/libmul-high-gnu.so \
		$(LIBRARIES_DIR)/libmul-too-high.so $(LIBRARIES_DIR)/libmul-aligned.so \
		$(LIBRARIES_DIR)/libslowdtor.so

# Direct Rust dlfcn builds and the test RAMFS images consume the staged fixtures.
# Keep this dependency off all-guest-binaries: production and benchmark builds do
# not package the fixtures and should not require a guest C compiler.
all-guest-binaries-test-rust-dlfcn: all-dlfcn-test-libs
clean: clean-dlfcn-test-libs
