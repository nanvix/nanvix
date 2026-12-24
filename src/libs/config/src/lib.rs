// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Modules
//==================================================================================================

pub mod constants;
pub mod daemons;
pub mod fds;
pub mod region_tags;

//==================================================================================================
// Kernel
//==================================================================================================

// Note: Kernel constants are generated from kernel_config.toml via a build.rs file.
// This is to allow these values to be easily used outside Rust code (e.g., in a Shell script).
include!(concat!(env!("OUT_DIR"), "/kernel_config.rs"));

// Compile-time assertions on kernel build-time constants.
//
// Mirrored from `build.rs` so misuse of the generated constants is caught at the use site too.
static_assert::assert_eq!(kernel::MAX_PROCESSES >= 1);
static_assert::assert_eq!(kernel::MAX_PROCESSES <= u8::MAX as usize);

//==================================================================================================
// System
//==================================================================================================

pub mod system {
    /// Default system name.
    pub const DEFAULT_SYSTEM_NAME: &str = "nanvix";

    /// Default target architecture name.
    pub const DEFAULT_TARGET_NAME: &str = "x86";

    cfg_if::cfg_if! {
        if #[cfg(feature = "microvm")] {
            /// Default machine name.
            pub const DEFAULT_MACHINE_NAME: &str = "microvm";
        } else {
            /// Default machine name.
            pub const DEFAULT_MACHINE_NAME: &str = "unknown";
        }
    }

    /// Default node name.
    pub const DEFAULT_NODE_NAME: &str = "localhost";

    /// Maximum length (in bytes) of guest command-line arguments.
    ///
    /// This value must not exceed `PAGE_SIZE - 1` (4095 on i686) because the kernel
    /// allocates a single page for the argument string plus its null terminator.
    /// We use 4092 to leave a small margin.
    pub const MAX_CMDLINE_ARGS_LEN: usize = 4092;

    ///
    /// # Description
    ///
    /// Strongly-typed length of guest command-line arguments.
    ///
    /// This wrapper guarantees that the value fits in a `u16` and does not exceed
    /// [`MAX_CMDLINE_ARGS_LEN`]. It is used as the wire type in the guest memory protocol.
    ///
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CmdlineArgsLen(u16);

    impl CmdlineArgsLen {
        /// Wire size of the length field in guest memory (2 bytes, little-endian).
        pub const WIRE_SIZE: usize = core::mem::size_of::<u16>();

        /// Creates a new [`CmdlineArgsLen`] from the byte length of a command-line string.
        ///
        /// # Returns
        ///
        /// Returns `Some(Self)` if `len <= MAX_CMDLINE_ARGS_LEN`, otherwise `None`.
        pub const fn new(len: usize) -> Option<Self> {
            if len > MAX_CMDLINE_ARGS_LEN {
                None
            } else {
                Some(Self(len as u16))
            }
        }

        /// Returns the length as a `usize`.
        pub const fn as_usize(self) -> usize {
            self.0 as usize
        }

        /// Encodes the length as little-endian bytes for the guest memory protocol.
        pub const fn to_le_bytes(self) -> [u8; Self::WIRE_SIZE] {
            self.0.to_le_bytes()
        }

        /// Decodes a length from little-endian bytes read from guest memory.
        ///
        /// Returns `None` if the decoded value exceeds [`MAX_CMDLINE_ARGS_LEN`].
        pub const fn from_le_bytes(bytes: [u8; Self::WIRE_SIZE]) -> Option<Self> {
            let val = u16::from_le_bytes(bytes);
            if (val as usize) > MAX_CMDLINE_ARGS_LEN {
                None
            } else {
                Some(Self(val))
            }
        }
    }

    impl core::fmt::Display for CmdlineArgsLen {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
}

//==================================================================================================
// User Memory Layout
//==================================================================================================

pub mod memory_layout {

    ///
    /// # Description
    ///
    /// Provides the raw value for [`KERNEL_BASE`], which can be used in constant-value expressions.
    ///
    pub const KERNEL_BASE_RAW: usize = 0x0000_0000;

    ///
    /// # Description
    ///
    /// Provides the raw value for [`KERNEL_END`], which can be used in constant-value expressions.
    ///
    pub const KERNEL_END_RAW: usize = 0x4000_0000;

    ///
    /// # Description
    ///
    /// Provides the raw value for [`USER_BASE`], which can be used in constant-value expressions.
    ///
    pub const USER_BASE_RAW: usize = KERNEL_END_RAW;

    ///
    /// # Description
    ///
    /// Exclusive upper bound of the user virtual address space.
    ///
    pub const USER_END_RAW: usize = 0xf0000000;

    // Verify that USER_END_RAW stays above the kernel region and fixed user-space regions.
    const _: () = assert!(USER_END_RAW > USER_BASE_RAW, "USER_END_RAW underflows into kernel");
    const _: () =
        assert!(USER_END_RAW > USER_MMAP_END_RAW, "USER_END_RAW overlaps fixed user-space regions");

    ///
    /// # Description
    ///
    /// High address of the user stack region (initial stack pointer).
    /// The stack grows downward from this address.
    ///
    /// # Notes
    ///
    /// - This should be aligned to page and page table boundaries.
    ///
    pub const USER_STACK_BASE_RAW: usize = USER_END_RAW;

    ///
    /// # Description
    ///
    /// Low address of the user stack region.
    /// The stack occupies [`USER_STACK_TOP_RAW`, [`USER_STACK_BASE_RAW`).
    ///
    pub const USER_STACK_TOP_RAW: usize = USER_STACK_BASE_RAW - USER_STACK_SIZE;

    ///
    /// # Description
    ///
    /// Size of the user stack.
    ///
    /// # Notes:
    ///
    /// - This size should be a multiple of a page size.
    ///
    pub const USER_STACK_SIZE: usize = 4 * crate::constants::MEGABYTE;

    ///
    /// # Description
    ///
    /// Minimum number of stack bytes mapped at process creation.
    /// Additional pages up to [`USER_STACK_SIZE`] are demand-paged on stack growth faults.
    ///
    /// # Notes:
    ///
    /// - This size should be a multiple of a page size.
    ///
    pub const USER_STACK_MIN_SIZE: usize = 32 * crate::constants::KILOBYTE;

    ///
    /// # Description
    ///
    /// Default stack size for spawned threads.
    ///
    /// Like the stack of the main thread, which is demand-paged within the [`USER_STACK_SIZE`]
    /// virtual region, the stacks of additional threads are demand-paged, in ranges of the unified
    /// mmap region, so this default bounds the virtual address space that a thread takes rather
    /// than its memory.
    ///
    /// # Notes:
    ///
    /// - This size should be a multiple of a page size.
    /// - Must be at least [`USER_STACK_MIN_SIZE`].
    ///
    pub const USER_THREAD_STACK_SIZE: usize = 512 * crate::constants::KILOBYTE;

    ///
    /// # Description
    ///
    /// Default size of the guard area below the stacks of spawned threads.
    ///
    /// The pages of a guard area are never mapped, so that a stack overflow faults instead of
    /// corrupting the memory below the stack. Spawned threads get no guard area by default.
    ///
    /// # Notes:
    ///
    /// - This size should be a multiple of a page size.
    ///
    pub const USER_THREAD_GUARD_SIZE: usize = 0;

    ///
    /// # Description
    ///
    /// Base address for the unified mmap region.
    ///
    /// All dynamic memory allocations (heap, shared libraries, and explicit memory mappings) are
    /// backed by this unified region.
    ///
    /// # Notes
    ///
    /// - This should be aligned to page and page table boundaries.
    ///
    pub const USER_MMAP_BASE_RAW: usize = 0x6000_0000;

    ///
    /// # Description
    ///
    /// End address for the unified mmap region.
    ///
    /// # Notes
    ///
    /// - This should be aligned to page and page table boundaries.
    ///
    pub const USER_MMAP_END_RAW: usize = 0xd000_0000;

    ///
    /// # Description
    ///
    /// Size of the unified mmap region in bytes.
    ///
    pub const USER_MMAP_SIZE: usize = USER_MMAP_END_RAW - USER_MMAP_BASE_RAW;

    ///
    /// # Description
    ///
    /// Size of each of the two guard areas around the MMIO window: one separates the window from
    /// the unified mmap region below it, and the other separates it from the user stack above it.
    ///
    /// # Notes
    ///
    /// - This should be a multiple of the page table size.
    ///
    pub const USER_MMIO_GUARD_SIZE: usize = 4 * crate::constants::MEGABYTE;

    ///
    /// # Description
    ///
    /// Base address of the MMIO window.
    ///
    /// The kernel maps each memory-mapped I/O region that a process attaches in the MMIO window of
    /// that process, at an address that the kernel chooses, so that no other process can reach the
    /// region. Nothing else is mapped in this window.
    ///
    /// # Notes
    ///
    /// - This should be aligned to page and page table boundaries.
    ///
    pub const USER_MMIO_BASE_RAW: usize = USER_MMAP_END_RAW + USER_MMIO_GUARD_SIZE;

    ///
    /// # Description
    ///
    /// End address of the MMIO window.
    ///
    /// # Notes
    ///
    /// - This should be aligned to page and page table boundaries.
    ///
    pub const USER_MMIO_END_RAW: usize = USER_STACK_TOP_RAW - USER_MMIO_GUARD_SIZE;

    ///
    /// # Description
    ///
    /// Size of the MMIO window in bytes, which bounds the size of a memory-mapped I/O region that a
    /// process attaches.
    ///
    pub const USER_MMIO_SIZE: usize = USER_MMIO_END_RAW - USER_MMIO_BASE_RAW;

    // Verify that the MMIO window is not empty.
    const _: () = assert!(USER_MMIO_BASE_RAW < USER_MMIO_END_RAW, "MMIO window is empty");

    ///
    /// # Description
    ///
    /// Maximum capacity of the user heap in bytes. The heap is backed by the unified mmap region
    /// and grows lazily on demand.
    ///
    /// Derived as half of the VM's physical memory (`MEMORY_SIZE`) to leave room for the kernel,
    /// page tables, user stacks, and program text while still allowing large single-operation
    /// allocations.
    ///
    pub const USER_HEAP_CAPACITY: usize = crate::kernel::MEMORY_SIZE / 2;

    // Compile-time assertion: USER_HEAP_CAPACITY must be strictly less than MEMORY_SIZE.
    static_assert::assert_eq!(USER_HEAP_CAPACITY < crate::kernel::MEMORY_SIZE);

    ///
    /// # Description
    ///
    /// Minimum number of bytes by which a large user heap grows when it runs out of memory.
    ///
    /// Every heap growth maps (and zeroes) the new pages through a kernel call. To amortize that
    /// cost, a heap that has committed at least this many bytes grows by at least this many bytes,
    /// so a workload that allocates `N` bytes triggers roughly `N / USER_HEAP_MIN_GROWTH` heap
    /// growths instead of one growth per allocation that does not fit into the heap. A smaller
    /// heap grows by as many bytes as it has committed instead (i.e., it doubles), so that
    /// programs that need just a few pages of heap do not pay for mapping a full chunk at startup.
    ///
    /// The trade-off is physical memory: a heap commits up to this many bytes more than it uses.
    /// Larger values favor allocation-heavy workloads (e.g. LLM inference), while smaller values
    /// favor many small processes. When a chunk cannot be committed, either because it would
    /// exceed [`USER_HEAP_CAPACITY`] or because physical memory is short, the heap grows by just
    /// what the failing allocation needs instead.
    ///
    /// # Notes
    ///
    /// - This size should be a multiple of a page size.
    ///
    pub const USER_HEAP_MIN_GROWTH: usize = 4 * crate::constants::MEGABYTE;

    // Compile-time assertion: USER_HEAP_MIN_GROWTH must be non-zero.
    static_assert::assert_eq!(USER_HEAP_MIN_GROWTH > 0);
}

//==================================================================================================
// Hardware Abstraction Layer
//==================================================================================================

#[cfg(feature = "microvm")]
pub mod microvm {
    /// Magic value that identifies the virtual machine monitor.
    pub const DEFAULT_BOOT_MAGIC: u32 = 0x0c00ffee;

    /// Base address of the RAM disk.
    pub const DEFAULT_INITRD_BASE: usize = 0x00c00000;

    /// I/O port that is connected to the standard output of the virtual machine.
    pub const DEFAULT_STDOUT_PORT: u16 = 0xe9;

    /// I/O port that is connected to the standard input of the virtual machine.
    pub const DEFAULT_STDIN_PORT: u16 = 0xea;

    /// I/O port used by the kernel to flush its log buffer to the host console in a single block
    /// transfer (Dword width). The guest writes the address of a [`VmBusMessage`] envelope
    /// describing the buffer, so a whole `KlogBuffer` flush costs one VM exit instead of one exit
    /// per byte on [`DEFAULT_STDOUT_PORT`].
    pub const DEFAULT_KLOG_PORT: u16 = 0xeb;

    /// I/O port used by the kernel to request a seed for its CSPRNG (Dword width). The kernel writes
    /// the guest physical address of a buffer of [`ENTROPY_SEED_SIZE`] bytes, which the VMM fills
    /// with entropy from the host before it resumes the vCPU. The seed thus stays in kernel memory,
    /// out of the pages that processes can map.
    pub const DEFAULT_ENTROPY_PORT: u16 = 0xec;

    /// Size of a seed that the VMM supplies through [`DEFAULT_ENTROPY_PORT`] (in bytes).
    pub const ENTROPY_SEED_SIZE: usize = 32;

    /// Timer period in microseconds, derived from the kernel timer frequency.
    pub const TIMER_PERIOD_US: u64 =
        (crate::constants::MICROSECONDS_PER_SECOND as u64) / (crate::kernel::TIMER_FREQ as u64);

    /// I/O port that enables the guest to invoke functionalities of the virtual machine monitor.
    pub const DEFAULT_VMM_PORT: u16 = 0x604;

    /// Default VMM shutdown command
    pub const DEFAULT_VMM_SHUTDOWN_CMD: u16 = 0x2000;

    /// Default VMM pause command. This MUST be a value that's never an exit code.
    pub const DEFAULT_VMM_PAUSE_CMD: u16 = 0x3000;

    /// Default VMM snapshot command. Triggers a guest-initiated VM snapshot.
    pub const DEFAULT_VMM_SNAPSHOT_CMD: u16 = 0x4000;

    /// Default VMM boot-complete command. Sent by the kernel after boot finishes.
    pub const DEFAULT_VMM_BOOT_COMPLETE_CMD: u16 = 0x5000;

    /// Default base address for MicroVM control registers.
    pub const DEFAULT_MICROVM_CTRL_BASE: usize = 0x00000000;

    /// Default base address for MicroVM null register. (32-bit wide read-only register)
    pub const DEFAULT_MICROVM_CTRL_NULL: usize = 0x00000000;

    /// Default base address for MicroVM credits register (32-bit wide read-only register)
    pub const DEFAULT_MICROVM_CTRL_CREDITS: usize = 0x00000004;

    /// Default base address for MicroVM pause-requested register (32-bit wide read-only register)
    pub const DEFAULT_MICROVM_CTRL_PAUSE_REQUESTED: usize = 0x00000008;

    /// Default base address for RAMFS base register (32-bit wide read-only register)
    pub const DEFAULT_MICROVM_CTRL_RAMFS_BASE: usize = 0x0000000c;

    /// Default base address for RAMFS size register (32-bit wide read-only register)
    pub const DEFAULT_MICROVM_CTRL_RAMFS_SIZE: usize = 0x00000010;

    /// Default base address for TSC base frequency register (32-bit wide read-only register).
    /// The VMM writes the host TSC base frequency (in MHz) here before boot so the kernel
    /// can use RDTSC-based LAPIC timer calibration without requiring CPUID leaf 0x16.
    pub const DEFAULT_MICROVM_CTRL_TSC_FREQ_MHZ: usize = 0x00000014;

    /// Default base address for the entropy generation register (32-bit wide read-only
    /// register). The VMM increments it, skipping zero, at boot and after each snapshot restore,
    /// while the vCPU is stopped. When it changes, the kernel requests a fresh seed for its CSPRNG
    /// through [`DEFAULT_ENTROPY_PORT`]. Zero means that the VMM supplies no entropy.
    pub const DEFAULT_MICROVM_CTRL_ENTROPY_GENERATION: usize = 0x00000018;

    /// Default base address for the snapshot status register (32-bit wide read-only register).
    /// The VMM writes the outcome of a snapshot request of the guest there before the vCPU
    /// resumes: [`SNAPSHOT_STATUS_TAKEN`], which a snapshot holds, so that a VM restored from it
    /// reads it, or [`SNAPSHOT_STATUS_BUSY`].
    pub const DEFAULT_MICROVM_CTRL_SNAPSHOT_STATUS: usize = 0x0000001c;

    /// Snapshot status: the VMM took the snapshot, and the guest runs on from it.
    pub const SNAPSHOT_STATUS_TAKEN: u32 = 0;

    /// Snapshot status: the VMM did not take the snapshot, as host I/O of the guest that settles
    /// once the guest runs on was live, such as replies in transit to the guest. The guest may
    /// request the snapshot again.
    pub const SNAPSHOT_STATUS_BUSY: u32 = 1;

    /// Default base address for the console subscription register (32-bit wide register, which
    /// only the VMM uses). Before it takes a snapshot, the VMM writes there whether `vfsd` took the
    /// console-input subscription of the guest, which the snapshot then holds, so that the host of
    /// a VM restored from it keeps the subscription, which `vfsd` does not take again.
    pub const DEFAULT_MICROVM_CTRL_CONSOLE_SUBSCRIBED: usize = 0x00000020;

    /// Offset of the kernel arguments length field (u16, little-endian).
    pub const DEFAULT_MICROVM_CTRL_KERNEL_ARGS_LEN: usize = 0x00000efc;

    /// Offset where the kernel arguments string data begins.
    pub const DEFAULT_MICROVM_CTRL_KERNEL_ARGS_DATA: usize = 0x00000f00;

    /// Maximum length (in bytes) of the kernel arguments.
    pub const MAX_KERNEL_ARGS_LEN: usize =
        DEFAULT_PVCLOCK_PAGE - DEFAULT_MICROVM_CTRL_KERNEL_ARGS_DATA;

    // Ensure MAX_KERNEL_ARGS_LEN fits in the u16 length field written to guest memory.
    ::static_assert::assert_eq!(MAX_KERNEL_ARGS_LEN <= u16::MAX as usize);

    /// Magic value that identifies the running state in the pause-requested register.
    pub const RUNNING: u32 = 0x00000000;

    /// Magic value that flags that the VMM requested the guest OS to pause MicroVM execution.
    pub const PAUSE_REQUEST: u32 = 0x00000001;

    /// Guest physical address of the pvclock page (page-aligned, 4KB).
    /// KVM populates this page with the `KvmPvclockVcpuTimeInfo` structure
    /// when the `MSR_KVM_SYSTEM_TIME_NEW` MSR is enabled.
    pub const DEFAULT_PVCLOCK_PAGE: usize = 0x00001000;

    /// Offset within the pvclock page for the boot time in nanoseconds since
    /// the Unix epoch (u64). The VMM writes this value during VM initialization.
    pub const PVCLOCK_BOOT_TIME_NS_OFFSET: usize = 0x20;

    /// Base address of the local APIC MMIO register page.
    #[cfg(feature = "whp")]
    pub const DEFAULT_LAPIC_BASE: usize = 0xFEE0_0000;
}
