# Virtual Memory Layout

Processes in Nanvix have the following virtual memory layout.

| Address Range (start, end)                                    | Owner  | Description                                           |
|---------------------------------------------------------------|--------|-------------------------------------------------------|
| [`KERNEL_BASE_RAW`, `KPOOL_BASE_RAW`)                         | Kernel | Kernel binary                                         |
| [`KPOOL_BASE_RAW`, `USER_BASE_RAW`)                           | Kernel | Kernel page pool                                      |
| [`USER_BASE_RAW`, `USER_MMAP_BASE_RAW`)                       | User   | User binary                                           |
| [`USER_MMAP_BASE_RAW`, `USER_MMAP_END_RAW`)                   | User   | User heap, shared libraries, and memory-mapped object |
| [`USER_MMAP_END_RAW`, `USER_STACK_TOP_RAW`)                   | User   | Guard region                                          |
| [`USER_STACK_TOP_RAW`, `USER_STACK_BASE_RAW`)                 | User   | User stack                                            |
| [`USER_STACK_BASE_RAW`, `USER_END_RAW`)                       | User   | Unused                                                |

## Address Validation

The kernel checks addresses against this layout with two types, defined in
`src/kernel/src/hal/mem/types/address/space.rs`:

- `UserAddress` holds an address in [`USER_BASE_RAW`, `USER_END_RAW`).
- `KernelAddress` holds any other address: kernel space spans the ranges below and above user
  space, and the range above user space holds memory-mapped devices.

Their constructors also check memory regions: a region is valid when it is not empty, does not
wrap around the end of the address space, and lies entirely in the address space of the type.
