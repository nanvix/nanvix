# Copyright(c) The Maintainers of Nanvix.
# Licensed under the MIT License.

USERVM_FEATURES :=
USERVM_FEATURES += $(if $(filter yes,$(PROFILER)),profile-time,)
USERVM_FEATURES += $(if $(filter microvm,$(MACHINE)),microvm,)
USERVM_FEATURES += $(if $(filter yes,$(WHP)),whp,)
USERVM_FEATURES += $(if $(filter yes,$(RELEASE)),nightly-performance-optimizations,)
USERVM_FEATURES += $(if $(filter yes,$(GDB)),gdb,)
USERVM_FEATURES := $(strip $(USERVM_FEATURES))
USERVM_CARGO_FEATURES := $(if $(USERVM_FEATURES),--features "$(USERVM_FEATURES)")

# Features with the GDB server, which the *-uservm-gdb targets use even when GDB=no.
USERVM_GDB_CARGO_FEATURES := --features "$(strip $(filter-out gdb,$(USERVM_FEATURES)) gdb)"

# PDB filename for Windows symbol resolution (debuggers, xperf, WPA).
USERVM_PDB := uservm.pdb

all-uservm: init
	$(HOST_CARGO_BUILD_CMD) $(USERVM_CARGO_FEATURES) -p uservm
	$(CP_CMD) $(OBJECTS_DIR)/$(BUILD_MODE)/uservm$(CARGO_EXE_SUFFIX) $(BINARIES_DIR)/uservm.$(HOST_BIN_EXT)
ifeq ($(IS_WINDOWS),yes)
	# Copy PDB alongside the exe for symbol resolution.
	@if [ -f "$(OBJECTS_DIR)/$(BUILD_MODE)/$(USERVM_PDB)" ]; then \
		cp -f "$(OBJECTS_DIR)/$(BUILD_MODE)/$(USERVM_PDB)" "$(BINARIES_DIR)/$(USERVM_PDB)"; \
	fi
endif

check-uservm:
	@$(HOST_CARGO_CHECK_CMD) $(USERVM_CARGO_FEATURES) -p uservm

format-uservm:
	$(HOST_CARGO_FMT_CMD) -p uservm

format-check-uservm:
	$(HOST_CARGO_FMT_CMD) -p uservm --check

clean-uservm:
	$(HOST_CARGO_CLEAN_CMD) -p uservm
	$(RM_CMD) $(BINARIES_DIR)/uservm.$(HOST_BIN_EXT)
	$(RM_CMD) $(BINARIES_DIR)/$(USERVM_PDB)

rust-lint-uservm:
	$(HOST_CARGO_CLIPPY_CMD) --tests $(USERVM_CARGO_FEATURES) -p uservm --fix --allow-dirty --allow-no-vcs

rust-lint-check-uservm:
	$(HOST_CARGO_CLIPPY_CMD) --tests $(USERVM_CARGO_FEATURES) -p uservm -- -D warnings

# Lints the GDB server (Linux only).
rust-lint-check-uservm-gdb:
	$(HOST_CARGO_CLIPPY_CMD) --tests $(USERVM_GDB_CARGO_FEATURES) -p uservm -- -D warnings

test-uservm:
	$(HOST_CARGO_TEST_CMD) $(USERVM_CARGO_FEATURES) -p uservm

# Runs the unit tests of the GDB server (Linux only): those with gdb in their names. It runs no other
# test, as most tests of the KVM backend need a KVM device.
test-uservm-gdb:
	$(HOST_CARGO_TEST_CMD) $(USERVM_GDB_CARGO_FEATURES) --lib -p uservm -- gdb
