# Virtual Memory Layout

Processes in Nanvix have the following virtual memory layout.

| Address Range (start, end)                                    | Owner  | Description                                           |
|---------------------------------------------------------------|--------|-------------------------------------------------------|
| [`KERNEL_BASE_RAW`, `KPOOL_BASE_RAW`)                         | Kernel | Kernel binary                                         |
| [`KPOOL_BASE_RAW`, `USER_BASE_RAW`)                           | Kernel | Kernel page pool                                      |
| [`USER_BASE_RAW`, `USER_MMAP_BASE_RAW`)                       | User   | User binary                                           |
| [`USER_MMAP_BASE_RAW`, `USER_MMAP_END_RAW`)                   | User   | User heap, shared libraries, and memory-mapped object |
| [`USER_MMAP_END_RAW`, `USER_MMIO_BASE_RAW`)                   | User   | Guard region                                          |
| [`USER_MMIO_BASE_RAW`, `USER_MMIO_END_RAW`)                   | User   | MMIO window                                           |
| [`USER_MMIO_END_RAW`, `USER_STACK_TOP_RAW`)                   | User   | Guard region                                          |
| [`USER_STACK_TOP_RAW`, `USER_STACK_BASE_RAW`)                 | User   | User stack                                            |
| [`USER_STACK_BASE_RAW`, `USER_END_RAW`)                       | User   | Unused                                                |

## User Stacks

The kernel maps the pages of the stacks of a process on demand, zeroed, as they are used. A stack
is either the stack region of the main thread, of which the kernel maps only the top
`USER_STACK_MIN_SIZE` bytes when it builds the process image, or the stack range that a thread gets
from `create_thread()`, which the kernel keeps until the thread exits. The thread of a child of
`duplicate()` gets both the stack that it starts on and the range of the thread that duplicated the
process, on whose copy it resumes, and `execv()` drops the ranges of the threads of the old image.
The C library maps the top page of the stack of each thread that it creates, which the thread
touches first, so that the thread does not start with a page fault.

A page of a stack is mapped when a user access to it faults, when the kernel builds a signal frame
on it, or when a kernel call copies data to or from it, so that a buffer on a page that the thread
never touched is no bad address. No other page is mapped this way: an access to the guard area
below the stack of a thread still faults. The kernel looks the stacks up only when a page is not
mapped, so accesses to mapped pages cost nothing more. The pages of the stack of a thread stay
mapped until the thread that joins it unmaps the range, which skips the pages that were never
touched.

## MMIO Window

The MMIO window holds the memory-mapped I/O regions that the kernel maps into a process. It spans
500 MiB, and a guard region of 4 MiB separates it from the mmap region and from the user stack.

The kernel maps each region that a process attaches with `mmio_alloc()` only into that process, at
the first range of its window that is free, with the access permissions and the cache policy of the
region, and `mmio_info()` reports that address. The region stays mapped until the process detaches
it with `mmio_free()` or terminates, and the size of the window bounds the size of a region that a
process attaches. The kernel keeps its own, supervisor-only mapping of each region.

Only memory-mapped I/O regions are mapped in the window: the kernel rejects other user pages in it,
and keeps the page tables of the window apart from those of the other user pages, so that unmapping
user pages, changing their access permissions, sharing them copy-on-write, and copying data from or
to them never reach a device frame.

## Address Validation

The kernel checks addresses against this layout with two types, defined in
`src/kernel/src/hal/mem/types/address/space.rs`:

- `UserAddress` holds an address in [`USER_BASE_RAW`, `USER_END_RAW`).
- `KernelAddress` holds any other address: kernel space spans the ranges below and above user
  space, and the range above user space holds memory-mapped devices.

Their constructors also check memory regions: a region is valid when it is not empty, does not
wrap around the end of the address space, and lies entirely in the address space of the type.
