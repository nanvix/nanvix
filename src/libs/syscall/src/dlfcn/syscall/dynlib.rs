// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//===================================================================================================

use crate::safe::{
    mem::segment::MemorySegment,
    FileSystem,
    FileSystemAttributes,
    FileSystemPath,
    FileType,
    RegularFile,
    RegularFileOffset,
    RegularFileOpenFlags,
};
use ::alloc::{
    collections::{
        btree_map::BTreeMap,
        btree_set::BTreeSet,
        vec_deque::VecDeque,
    },
    ffi::CString,
    fmt,
    string::{
        String,
        ToString,
    },
    sync::Arc,
    vec,
    vec::Vec,
};
use ::arch::mem::{
    PAGE_ALIGNMENT,
    PAGE_SIZE,
};
use ::core::{
    ffi::CStr,
    mem,
    ptr::NonNull,
    sync::atomic::{
        AtomicBool,
        AtomicI32,
        AtomicU32,
        Ordering,
    },
};
use ::elf::{
    GnuHashTable,
    Lookup,
    RelocationEntry,
    RelocationTable,
    RelocationType,
    StringTable,
    Symbol,
    SymbolHashTable,
    SymbolTable,
    SysvHashTable,
};
use ::goblin::elf::{
    header,
    Elf,
    Header,
    ProgramHeader,
    SectionHeader,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        self,
        AccessPermission,
        Address,
        VirtualAddress,
    },
};
use ::sysapi::ffi::{
    c_int,
    c_void,
};
use ::type_safe::UnalignedPointer;

//==================================================================================================
// DlHandle
//==================================================================================================

///
/// # Description
///
/// A structure that represents a handle to a dynamic library file.
///
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub struct DlHandle(c_int);

/// First loader-generated library handle.
const FIRST_GENERATED_HANDLE: u32 = 1;

/// Last loader-generated library handle, keeping [`DlHandle::GLOBAL`] reserved.
const LAST_GENERATED_HANDLE: u32 = c_int::MAX as u32 - 1;

/// Monotonically increasing source of loader-generated library handles.
static NEXT_HANDLE: AtomicU32 = AtomicU32::new(FIRST_GENERATED_HANDLE);

/// File name of the shared C library, whose definitions yield to the main executable's (see
/// [`DynamicLibrary::lookup`]).
const SHARED_LIBC_NAME: &str = "libc.so";

/// Class (`EI_CLASS`) of the ELF files of the guest ABI. The loader loads little-endian libraries of
/// that class and of its machine (see `ELF_MACHINE`) only: it reads their symbol and relocation
/// records as the native structs that the `elf` crate defines for the guest ABI, their addresses and
/// sizes into `usize`, which is only as wide as those of that class, and the types of their
/// relocations as those of that machine.
#[cfg(target_arch = "x86_64")]
const ELF_CLASS: u8 = header::ELFCLASS64;
#[cfg(not(target_arch = "x86_64"))]
const ELF_CLASS: u8 = header::ELFCLASS32;

/// Machine (`e_machine`) of the ELF files of the guest ABI (see `ELF_CLASS`).
#[cfg(target_arch = "x86_64")]
const ELF_MACHINE: u16 = header::EM_X86_64;
#[cfg(not(target_arch = "x86_64"))]
const ELF_MACHINE: u16 = header::EM_386;

impl DlHandle {
    /// Sentinel handle returned by `dlopen(NULL)` representing the global
    /// symbol scope (main executable + pre-loaded libraries). It is drawn from
    /// the very top of the handle space, so it never collides with a
    /// loader-generated handle.
    pub const GLOBAL: Self = DlHandle(c_int::MAX);

    /// Allocates a fresh handle that is unique for the lifetime of the process.
    fn allocate() -> Result<Self, Error> {
        match NEXT_HANDLE.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            if next <= LAST_GENERATED_HANDLE {
                Some(next + 1)
            } else {
                None
            }
        }) {
            Ok(handle) => Ok(DlHandle(handle as c_int)),
            Err(_) => {
                let reason: &str = "dynamic library handle space exhausted";
                ::syslog::warn!("allocate(): {}", reason);
                Err(Error::new(ErrorCode::ValueOverflow, reason))
            },
        }
    }

    /// Casts the target handle to a pointer.
    pub fn as_mut_ptr(&self) -> *mut c_void {
        self.0 as *mut c_void
    }

    /// Casts a mutable pointer to the target handle.
    pub fn from_mut_ptr(ptr: *mut c_void) -> Self {
        DlHandle(ptr as c_int)
    }
}

//==================================================================================================
// InitState
//==================================================================================================

///
/// # Description
///
/// Shared, lock-free construction state for a dynamically loaded library.
///
/// `dlopen` releases [`DYNAMIC_LIBRARY_REGISTRY`](super::DYNAMIC_LIBRARY_REGISTRY)
/// before running a newly loaded library's `.init_array` constructors, so that a
/// constructor may legally call back into the loader (`dlsym`, and — for a
/// re-entrant open of the same library from its own constructor — `dlopen`)
/// without deadlocking. That released window let a *concurrent* `dlopen` of the
/// same filename observe the library as "loaded" on the dedup fast path and
/// return its handle before the constructors had run.
///
/// This state closes the window. The dedup fast path waits on
/// [`constructors_done`](Self::constructors_done) before handing back a handle,
/// while a re-entrant open from the *constructing* thread itself is detected via
/// [`constructor_tid`](Self::constructor_tid) and returns immediately — matching
/// the System V gABI rule that constructors run exactly once, on the loading
/// thread (and avoiding a self-deadlock).
///
/// The state lives behind an [`Arc`] so a waiting `dlopen` can hold on to it and
/// poll it after dropping every dlfcn lock.
///
/// The child of `fork()` has a single thread, the one that forked, which keeps
/// running the constructors that it was running. No thread finishes those that
/// other threads of the parent were running, so they are interrupted, and the
/// child fails to open their libraries (see
/// [`forget_other_threads`](Self::forget_other_threads)).
///
pub struct InitState {
    /// Set to `true` once this library's `.init_array` constructors have
    /// finished running. Observed with `Acquire` ordering by a concurrent
    /// `dlopen` so the constructors' writes are visible once it returns.
    constructors_done: AtomicBool,
    /// Raw identifier of the thread that is running (or is about to run) this
    /// library's constructors. Valid only while `constructors_done` is `false`;
    /// initialized to [`Self::NO_THREAD`] when no owner is known, and set to
    /// [`Self::INTERRUPTED`] when no thread can finish them.
    constructor_tid: AtomicI32,
}

impl InitState {
    /// Sentinel meaning "no constructing thread recorded yet". Distinct from
    /// every real (non-negative) thread identifier.
    const NO_THREAD: i32 = -1;

    /// Sentinel meaning that the constructors were interrupted by `fork()`:
    /// another thread of the parent was running them, or about to.
    const INTERRUPTED: i32 = -2;

    /// Creates a fresh state for a library whose constructors have not run.
    fn new() -> Self {
        Self {
            constructors_done: AtomicBool::new(false),
            constructor_tid: AtomicI32::new(Self::NO_THREAD),
        }
    }

    /// Records the thread that will run this library's constructors.
    ///
    /// `dlopen` calls this while `DYNAMIC_LIBRARY_REGISTRY` is held — before the
    /// lock is released and constructors begin — so no concurrent observer can
    /// see the pre-set [`Self::NO_THREAD`] sentinel.
    pub fn set_constructor_thread(&self, tid: i32) {
        self.constructor_tid.store(tid, Ordering::Relaxed);
    }

    /// Marks this library's constructors as finished, releasing any concurrent
    /// `dlopen` blocked in [`wait_until_constructed`](Self::wait_until_constructed).
    pub fn mark_constructed(&self) {
        self.constructors_done.store(true, Ordering::Release);
    }

    /// Updates this state in the child of `fork()`, if the constructors are not
    /// finished. The thread that forked keeps running them in the child, under
    /// the identifier that it has there, if it was running them in the parent;
    /// otherwise they are interrupted.
    ///
    /// # Parameters
    ///
    /// - `forking_tid`: Identifier of the thread that forked, in the parent.
    /// - `child_tid`: Identifier of the same thread, in the child.
    pub fn forget_other_threads(&self, forking_tid: Option<i32>, child_tid: Option<i32>) {
        if self.constructors_done.load(Ordering::Acquire) {
            return;
        }
        let constructor_tid: i32 = self.constructor_tid.load(Ordering::Relaxed);
        let owner: i32 = match (forking_tid, child_tid) {
            (Some(forking_tid), Some(child_tid)) if constructor_tid == forking_tid => child_tid,
            _ => Self::INTERRUPTED,
        };
        self.constructor_tid.store(owner, Ordering::Relaxed);
    }

    /// Checks that the constructors can still finish.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::UnrecoverableState`]: The constructors were interrupted by
    ///   `fork()` (see [`forget_other_threads`](Self::forget_other_threads)).
    pub fn check_not_interrupted(&self) -> Result<(), Error> {
        if !self.constructors_done.load(Ordering::Acquire)
            && self.constructor_tid.load(Ordering::Relaxed) == Self::INTERRUPTED
        {
            let reason: &str = "constructors interrupted by fork()";
            ::syslog::warn!("check_not_interrupted(): {reason}");
            return Err(Error::new(ErrorCode::UnrecoverableState, reason));
        }
        Ok(())
    }

    /// Blocks until this library's constructors have finished.
    ///
    /// Returns immediately if the constructors are already done, or if the
    /// calling thread is the very thread running them — a re-entrant `dlopen`
    /// from a constructor must not wait on itself. Otherwise it spins, yielding
    /// the CPU so the constructing thread is scheduled, until the constructors
    /// complete. The calling thread is identified again at each check, because
    /// a signal handler may fork meanwhile, and the thread has another
    /// identifier in the child.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::UnrecoverableState`]: The constructors were interrupted by
    ///   `fork()`, as the calling thread forked from a signal handler.
    /// - Any error of `current_tid()`, which identifies the calling thread.
    pub fn wait_until_constructed(&self) -> Result<(), Error> {
        while !self.constructors_done.load(Ordering::Acquire) {
            if self.constructor_tid.load(Ordering::Relaxed) == super::dlopen::current_tid()? {
                break;
            }
            self.check_not_interrupted()?;
            // Yield so the constructing thread makes progress; fall back to a
            // spin hint if the scheduler kernel call is unavailable.
            let _ = ::sys::kcall::sched::__kcall_sched_yield();
            ::core::hint::spin_loop();
        }
        Ok(())
    }
}

//==================================================================================================
// LoadImage
//==================================================================================================

///
/// # Description
///
/// Memory image of a dynamic library: the range of the unified mmap region that is reserved for the
/// library, and the memory segments that are mapped in it.
///
/// Dropping the image unmaps its segments, and then releases its range to the virtual address
/// allocator, so that neither unloading a library nor failing to load it leaks address space. The
/// range stays reserved if a page could not be unmapped: the allocator must not hand out a page
/// that is still mapped, because the next owner of the page expects to map it.
///
struct LoadImage {
    /// Base address of the range.
    base: VirtualAddress,
    /// Size of the range in bytes.
    size: usize,
    /// Load address of the library: the address at which its lowest loadable segment starts. It is
    /// the base of the range, unless the range keeps space below the library that aligning the
    /// library left unused (see [`LoadImage::reserve()`]).
    load_address: VirtualAddress,
    /// Memory segments mapped in the range.
    segments: Vec<MemorySegment>,
    /// Start address and size of the sections that the loader reads as tables (see `table()`).
    tables: Vec<(usize, usize)>,
    /// Whether the image is loaded, and how its range is released when it is unloaded.
    state: ImageState,
}

/// State of the memory image of a dynamic library.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageState {
    /// The segments are mapped, and the range is released to the virtual address allocator once
    /// they are unmapped.
    Loaded,
    /// The segments are mapped, and the range is in flight in the map of memory segments, which
    /// releases it once they are unmapped (see [`LoadImage::record_unloading()`]).
    Unloading,
    /// The segments are unmapped, and the range is released, unless a page could not be unmapped.
    Unloaded,
}

impl LoadImage {
    ///
    /// # Description
    ///
    /// Reserves a range of the unified mmap region for the image of a dynamic library, and chooses
    /// the load address of the library in it: the lowest address of the range that has the residue
    /// of the link base of the library modulo its alignment. The load bias of the library is then a
    /// multiple of that alignment, so that each loadable segment lies at an address congruent to
    /// its link-time address modulo its own alignment, as glibc loads libraries since 2.35. A
    /// library aligned to more than a page needs up to its alignment minus a page more space,
    /// which is released once the load address is chosen. A part of that space that cannot be
    /// released stays in the range, which the image releases once it is unloaded.
    ///
    /// # Parameters
    ///
    /// - `size`: Size of the image of the library in bytes, a multiple of the page size.
    /// - `alignment`: Alignment of the library, a power of two that is no smaller than a page.
    /// - `link_base`: Link base of the library, which is page-aligned.
    ///
    /// # Returns
    ///
    /// On success, this function returns the image, which has no segment yet. On failure, it
    /// returns an `Error` indicating the reason for the failure.
    ///
    fn reserve(size: usize, alignment: usize, link_base: usize) -> Result<Self, Error> {
        // The base of the range and the link base are page-aligned, so the load address lies at
        // most `slack` bytes above the base of the range.
        let slack: usize = alignment - PAGE_SIZE;
        let length: usize = size.checked_add(slack).ok_or_else(|| {
            let reason: &str = "library alignment is too large";
            ::syslog::warn!("reserve(): {reason} (size={size:#x}, alignment={alignment:#x})");
            Error::new(ErrorCode::OutOfMemory, reason)
        })?;
        let base: usize = ::sysalloc::vaddr::reserve(length)?.into_raw_value();
        let load_address: usize = base + (link_base.wrapping_sub(base) & (alignment - 1));
        let mut image: Self = Self {
            base: VirtualAddress::from_raw_value(base),
            size: length,
            load_address: VirtualAddress::from_raw_value(load_address),
            segments: Vec::new(),
            tables: Vec::new(),
            state: ImageState::Loaded,
        };

        // Release the space above and below the image of the library. The virtual address allocator
        // logs a failure to release it.
        let end: usize = load_address + size;
        let range_end: usize = base + length;
        if end < range_end
            && ::sysalloc::vaddr::release(VirtualAddress::from_raw_value(end), range_end - end)
                .is_ok()
        {
            image.size -= range_end - end;
        }
        if base < load_address
            && ::sysalloc::vaddr::release(image.base, load_address - base).is_ok()
        {
            image.base = image.load_address;
            image.size -= load_address - base;
        }

        Ok(image)
    }

    ///
    /// # Description
    ///
    /// Records the range of the image as in flight in the map of memory segments, before the image
    /// is unloaded with the registry of libraries unlocked, so that the child of a `fork()` that
    /// duplicates the process meanwhile unmaps the segments and releases the range. The caller holds
    /// the registry, from which it removed the library, and keeps the signals that it could catch
    /// blocked until the image is unloaded (see `crate::sys::mman::record_unmapping()`).
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead, and the range is not
    /// recorded.
    ///
    fn record_unloading(&mut self) -> Result<(), Error> {
        crate::sys::mman::record_unmapping(
            self.base,
            self.size,
            self.segments
                .iter()
                .map(|segment| (segment.base(), segment.capacity())),
        )?;
        self.state = ImageState::Unloading;
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Checks whether a segment of the image backs a range of addresses, so that the loader can
    /// access the range without touching memory that does not belong to the library. Each segment
    /// is a mapping of its own, so a range that spans two segments is not backed, even if they are
    /// adjacent: a slice or an unaligned access must stay within one allocation.
    ///
    /// # Parameters
    ///
    /// - `start`: Start address of the range.
    /// - `len`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// Whether the range does not wrap around the address space, and each of its bytes lies in the
    /// same segment of the image.
    ///
    fn backs(&self, start: usize, len: usize) -> bool {
        crate::sys::mman::segments::covers(
            self.segments
                .iter()
                .map(|segment| (segment.base(), segment.capacity())),
            VirtualAddress::from_raw_value(start),
            len,
        )
    }

    ///
    /// # Description
    ///
    /// Locates a section of the library in the image, so that the loader can read the section as an
    /// array of `T`. The address and size that the header of the section declares are not trusted:
    /// the section must lie in one segment of the image, at an address aligned for `T`.
    ///
    /// # Parameters
    ///
    /// - `name`: Name of the section.
    /// - `header`: Header of the section.
    /// - `load_bias`: Load bias of the library.
    ///
    /// # Returns
    ///
    /// On success, a pointer to the section is returned, which is dangling, but aligned, if the
    /// section is empty. On failure, an error is returned instead.
    ///
    fn section<T>(
        &self,
        name: &str,
        header: &SectionHeader,
        load_bias: usize,
    ) -> Result<*mut T, Error> {
        // An empty section is never read, wherever it lies.
        if header.sh_size == 0 {
            return Ok(NonNull::dangling().as_ptr());
        }
        // The ELF file is of the class of the guest ABI (see `DynamicLibrary::open()`), so the
        // address and size of the section fit in `usize`.
        let start: usize = load_bias
            .checked_add(header.sh_addr as usize)
            .filter(|start| self.backs(*start, header.sh_size as usize))
            .ok_or_else(|| {
                let reason: &str = "section lies outside the library image";
                ::syslog::warn!("section(): {reason} (name={name:?}, header={header:?})");
                Error::new(ErrorCode::BadFile, reason)
            })?;
        if !start.is_multiple_of(mem::align_of::<T>()) {
            let reason: &str = "misaligned section";
            ::syslog::warn!("section(): {reason} (name={name:?}, header={header:?})");
            return Err(Error::new(ErrorCode::BadFile, reason));
        }
        Ok(start as *mut T)
    }

    ///
    /// # Description
    ///
    /// Locates a table of the library in the image, as `section()` does, and records its range, so
    /// that no relocation patches it (see `overlaps_table()`): the loader reads the table through
    /// shared slices while it relocates the library, and after.
    ///
    /// # Parameters
    ///
    /// - `name`: Name of the section that holds the table.
    /// - `header`: Header of the section.
    /// - `load_bias`: Load bias of the library.
    ///
    /// # Returns
    ///
    /// On success, a pointer to the table is returned. On failure, an error is returned instead.
    ///
    fn table<T>(
        &mut self,
        name: &str,
        header: &SectionHeader,
        load_bias: usize,
    ) -> Result<*mut T, Error> {
        let start: *mut T = self.section(name, header, load_bias)?;
        if header.sh_size != 0 {
            self.tables.push((start as usize, header.sh_size as usize));
        }
        Ok(start)
    }

    ///
    /// # Description
    ///
    /// Checks whether a range of addresses overlaps a table of the library (see `table()`).
    ///
    /// # Parameters
    ///
    /// - `start`: Start address of the range.
    /// - `len`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// Whether a byte of the range lies in a table of the library.
    ///
    fn overlaps_table(&self, start: usize, len: usize) -> bool {
        self.tables.iter().any(|&(table, size)| {
            start < table.saturating_add(size) && table < start.saturating_add(len)
        })
    }

    ///
    /// # Description
    ///
    /// Unloads the image, unless it is unloaded already: unmaps its segments, each from its lowest
    /// page up, and then releases its range to the virtual address allocator, so that neither
    /// unloading a library nor failing to load it leaks address space. The range stays reserved if
    /// a page could not be unmapped: the allocator must not hand out a page that is still mapped,
    /// because the next owner of the page expects to map it. A range in flight is released in the
    /// same critical section of the map of memory segments as its records are removed.
    ///
    fn unload(&mut self) {
        let state: ImageState = mem::replace(&mut self.state, ImageState::Unloaded);
        if state == ImageState::Unloaded {
            return;
        }

        let mut unmapped: bool = true;
        for segment in self.segments.drain(..) {
            let _base: VirtualAddress = segment.base();
            if let Err(_error) = segment.unmap() {
                ::syslog::warn!(
                    "unload(): failed to unmap segment (base={_base:?}, error={_error:?})"
                );
                unmapped = false;
            }
        }
        if !unmapped {
            ::syslog::warn!(
                "unload(): leaking range of library image (base={:?}, size={})",
                self.base,
                self.size
            );
        }

        if state == ImageState::Unloading {
            crate::sys::mman::release_unmapped(self.base, self.size, unmapped);
        } else if unmapped {
            if let Err(_error) = ::sysalloc::vaddr::release(self.base, self.size) {
                ::syslog::warn!(
                    "unload(): failed to release range of library image (base={:?}, size={}, \
                     error={_error:?})",
                    self.base,
                    self.size
                );
            }
        }
    }
}

impl Drop for LoadImage {
    fn drop(&mut self) {
        self.unload();
    }
}

//==================================================================================================
// DlFile
//==================================================================================================

///
/// # Description
///
/// A structure representing a dynamic library file.
///
pub struct DynamicLibrary {
    /// Library name.
    filename: CString,
    /// Stable, loader-generated handle that uniquely identifies this library
    /// for its whole lifetime.
    handle: DlHandle,
    /// Load bias: the difference between the load address of the library and the address at which
    /// it is linked. Adding it to a link-time address of the library, such as the value of a symbol
    /// or the address of a section, yields the address at which the library uses it.
    load_bias: usize,
    /// Memory image, whose segments stay mapped as long as the library is loaded, and which is
    /// unmapped and released when the library is dropped.
    image: LoadImage,
    /// Dependencies, in `DT_NEEDED` order.
    ///
    /// Stored as an ordered list rather than a map so symbol resolution can
    /// search dependencies in the exact order the linker recorded them — the
    /// order glibc walks when it builds an object's `l_searchlist` — instead of
    /// an arbitrary alphabetical order.
    dependencies: Vec<(String, Option<Arc<Mutex<Self>>>)>,
    /// Dynamic symbols.
    dynsym: SymbolTable,
    /// Dynamic symbols names.
    dynstr: StringTable,
    /// Symbol-lookup accelerator (`DT_HASH` / `DT_GNU_HASH`), when the object
    /// carries a usable hash section. `None` falls back to a linear `.dynsym`
    /// scan in [`find`](DynamicLibrary::find).
    hash: Option<SymbolHashTable>,
    /// Relocation table for global functions.
    dynplt: Option<RelocationTable>,
    /// Relocation table for global variables.
    dynrel: Option<RelocationTable>,
    /// Absolute address of the `.init_array` section and the number of entries.
    init_array: Option<(usize, usize)>,
    /// Absolute address of the `.fini_array` section and the number of entries.
    fini_array: Option<(usize, usize)>,
    /// `DT_RUNPATH` directories of this library, already split on `:`.
    runpaths: Vec<String>,
    /// Shared construction state, used to serialize concurrent `dlopen` calls
    /// against this library's `.init_array` constructors.
    init_state: Arc<InitState>,
    /// Number of outstanding direct `dlopen()` handles that name this library.
    ///
    /// Mirrors glibc's `l_direct_opencount`: every `dlopen()` that resolves to
    /// this file — including a cache hit that returns an already-loaded handle —
    /// increments it, and every matching `dlclose()` decrements it. The library
    /// only becomes a candidate for unloading once this count reaches zero.
    /// Dependencies pulled in transitively are tracked by their `Arc` edges and
    /// are not reflected here.
    open_count: usize,
    /// Whether this library is the shared C library ([`SHARED_LIBC_NAME`]).
    is_shared_libc: bool,
}

/// A symbol definition found in a load group.
struct LoadGroupDefinition {
    /// Load bias of the library that defines the symbol.
    base: usize,
    /// Value of the symbol in that library.
    value: usize,
    /// Whether that library is the shared C library.
    in_shared_libc: bool,
}

impl DynamicLibrary {
    /// Opens a dynamic library file, and loads the library from it. The file is closed once it is
    /// read, so that the library holds no file descriptor while it is loaded. The caller must hold
    /// the registry of libraries, whose holders block the signals that they could catch, so that no
    /// handler forks while the file is open: a child that went on with this call would close
    /// another descriptor that the child got with the number of the descriptor of the file, which
    /// the child does not inherit.
    pub fn open(filename: &str) -> Result<Self, Error> {
        ::syslog::trace!("open(): filename={}", filename);
        // Attempt to open file, close-on-fork and close-on-exec: nothing in a child or in a new
        // image would close the descriptor. Holding the registry, which `fork()` takes, does not
        // keep a child from inheriting it, because the filesystem daemon duplicates the
        // descriptors of the parent once `fork()` released its locks.
        let fd: RegularFile = FileSystem::open_regular_file(
            &FileSystemPath::new(filename)?,
            &RegularFileOpenFlags::read_only()
                .set_close_on_fork(true)
                .set_close_on_exec(true),
            None,
        )?;

        // The shared C library is recognized by the final component of its path.
        let is_shared_libc: bool = filename.rsplit('/').next() == Some(SHARED_LIBC_NAME);

        // Convert filename to a C string.
        let filename: CString = match CString::new(filename) {
            Ok(cstr) => cstr,
            Err(_) => {
                let reason: &str = "failed to convert filename to C string";
                ::syslog::warn!("open(): {}", reason);
                return Err(Error::new(ErrorCode::BadFile, reason));
            },
        };

        // Retrieve file information.
        let attr: FileSystemAttributes = fd.attributes()?;

        // Check if file is not a regular file.
        if attr.file_type() != FileType::RegularFile {
            let reason: &str = "file is not a regular file";
            ::syslog::warn!("open(): {}", reason);
            return Err(Error::new(ErrorCode::BadFile, reason));
        }

        // Load the whole file. A read may return fewer bytes than requested, so read until the
        // buffer is full or the file ends.
        let file_size: RegularFileOffset = attr.size();
        let mut bytes: Vec<u8> = vec![0; file_size.try_into()?];
        let mut loaded: usize = 0;
        while loaded < bytes.len() {
            match fd.read(&mut bytes[loaded..])? {
                0 => break,
                count => loaded += count,
            }
        }
        // A file that shrank since its size was queried is parsed as it is now: the checks below
        // reject segments past its end.
        bytes.truncate(loaded);

        // Close the file, which the loader no longer needs, so that the library does not hold a
        // descriptor, which counts against the descriptor limit of the process, for as long as it
        // is loaded.
        drop(fd);

        // Check that the file is an ELF file of the guest ABI before parsing the rest of it, which
        // is parsed in the byte order that its header declares. A file whose header cannot be
        // parsed fails to parse below.
        if let Ok(elf_header) = Elf::parse_header(&bytes) {
            Self::check_header(&elf_header)?;
        }

        // Parse ELF file.
        match Elf::parse(&bytes) {
            Ok(elf) => {
                // Check if ELF file is not a dynamic library.
                if !elf.is_lib {
                    let reason: &str = "file is not a dynamic library";
                    ::syslog::warn!("load(): {}", reason);
                    return Err(Error::new(ErrorCode::BadFile, reason));
                }

                // First pass: compute the link-time range of the loadable segments, and the
                // alignment of the library.
                let (link_base, total_size, alignment): (usize, usize, usize) =
                    Self::compute_load_range(&elf)?;

                // Reserve virtual address space from the unified mmap region, at a load address
                // that keeps every loadable segment aligned. Dropping the image unmaps its segments
                // and releases the range, if loading fails below, or once the library is unloaded.
                let mut image: LoadImage = LoadImage::reserve(total_size, alignment, link_base)?;
                let load_address: VirtualAddress = image.load_address;
                let load_end: usize = load_address.into_raw_value() + total_size;
                let mut end_address: VirtualAddress = load_address;

                // Load the library with a bias, so that its lowest loadable segment starts at the
                // load address, and every other one at the same distance from it as at link time.
                // The bias applies to every link-time address of the library, and cannot be
                // negative.
                let load_bias: usize = load_address
                    .into_raw_value()
                    .checked_sub(link_base)
                    .ok_or_else(|| {
                        let reason: &str = "library is linked above its load address";
                        ::syslog::warn!(
                            "load(): {reason} (link_base={link_base:#x}, \
                             load_address={load_address:?})"
                        );
                        Error::new(ErrorCode::BadFile, reason)
                    })?;

                // Second pass: load segments at their biased addresses, in the reserved range.
                for phdr in elf.program_headers.iter() {
                    // Check if program header is loadable.
                    if phdr.p_type == goblin::elf::program_header::PT_LOAD {
                        // Skip empty loadable segments. They contribute nothing to the
                        // in-memory image, and mapping a zero-capacity region would fail.
                        // Some linkers (e.g. lld at higher optimization levels) emit an empty
                        // PT_LOAD as section-alignment padding between the text and data
                        // segments; a conforming loader ignores such entries. A valid PT_LOAD
                        // satisfies p_filesz <= p_memsz, so p_memsz == 0 implies p_filesz == 0.
                        // Reject the inconsistent p_memsz == 0 && p_filesz != 0 case instead of
                        // silently dropping the on-disk bytes it claims to carry.
                        if phdr.p_memsz == 0 {
                            if phdr.p_filesz != 0 {
                                let reason: &str = "PT_LOAD has p_memsz == 0 but non-zero p_filesz";
                                ::syslog::warn!(
                                    "load(): {reason} (vaddr={:#x}, filesz={})",
                                    phdr.p_vaddr,
                                    phdr.p_filesz
                                );
                                return Err(Error::new(ErrorCode::BadFile, reason));
                            }

                            ::syslog::debug!(
                                "load(): skipping empty PT_LOAD (vaddr={:#x})",
                                phdr.p_vaddr
                            );
                            continue;
                        }

                        // A valid PT_LOAD satisfies p_filesz <= p_memsz. Reject the
                        // inconsistent case instead of deferring it to MemorySegment::load().
                        if phdr.p_filesz > phdr.p_memsz {
                            let reason: &str = "PT_LOAD has p_filesz greater than p_memsz";
                            ::syslog::warn!(
                                "load(): {reason} (vaddr={:#x}, filesz={}, memsz={})",
                                phdr.p_vaddr,
                                phdr.p_filesz,
                                phdr.p_memsz
                            );
                            return Err(Error::new(ErrorCode::BadFile, reason));
                        }

                        // Validate that the on-disk range [p_offset, p_offset + p_filesz)
                        // lies within the file before using it to slice bytes[...]. This
                        // guards against overflow and out-of-range panics on malformed ELFs.
                        let file_end: usize = phdr
                            .p_offset
                            .checked_add(phdr.p_filesz)
                            .filter(|end| *end <= bytes.len() as u64)
                            .map(|end| end as usize)
                            .ok_or_else(|| {
                                let reason: &str = "PT_LOAD file range out of bounds";
                                ::syslog::warn!(
                                    "load(): {reason} (offset={}, filesz={}, file_size={})",
                                    phdr.p_offset,
                                    phdr.p_filesz,
                                    bytes.len()
                                );
                                Error::new(ErrorCode::BadFile, reason)
                            })?;

                        ::syslog::debug!(
                            "load(): loadable program header (vaddr={:#x}, paddr={:#x}, \
                             filesz={}, memsz={})",
                            phdr.p_vaddr,
                            phdr.p_paddr,
                            phdr.p_filesz,
                            phdr.p_memsz
                        );

                        let (base, offset, capacity): (VirtualAddress, usize, usize) = {
                            // The segment lies in the range (see `compute_load_range()`), so its
                            // address does not overflow.
                            let unaligned_base: usize = load_bias + phdr.p_vaddr as usize;
                            let base: usize = mm::align_down(unaligned_base, PAGE_ALIGNMENT);

                            // Check if program headers overlap.
                            if base < end_address.into_raw_value() {
                                let reason: &str = "program headers overlap";
                                ::syslog::warn!("load(): {} (phdr={:#x?}", reason, phdr);
                                return Err(Error::new(ErrorCode::BadFile, reason));
                            }

                            let base: VirtualAddress = VirtualAddress::from_raw_value(base);
                            let offset: usize = unaligned_base - base.into_raw_value();
                            let capacity: usize =
                                mm::align_up(offset + phdr.p_memsz as usize, PAGE_ALIGNMENT)
                                    .ok_or_else(|| {
                                        let reason: &str = "align_up overflow";
                                        ::syslog::warn!(
                                            "load(): {reason} (p_memsz={}, vaddr={:#x}, \
                                             base={:#x})",
                                            phdr.p_memsz,
                                            phdr.p_vaddr,
                                            base.into_raw_value()
                                        );
                                        Error::new(ErrorCode::BadFile, reason)
                                    })?;
                            let end_raw: usize =
                                base.into_raw_value().checked_add(capacity).ok_or_else(|| {
                                    let reason: &str = "end_address overflow";
                                    ::syslog::warn!(
                                        "load(): {reason} (base={:#x}, capacity={capacity})",
                                        base.into_raw_value()
                                    );
                                    Error::new(ErrorCode::BadFile, reason)
                                })?;

                            // The range spans every loadable segment, so none may end past it.
                            if end_raw > load_end {
                                let reason: &str = "segment ends past the reserved range";
                                ::syslog::warn!(
                                    "load(): {reason} (end={end_raw:#x}, load_end={load_end:#x})"
                                );
                                return Err(Error::new(ErrorCode::BadFile, reason));
                            }

                            end_address = VirtualAddress::from_raw_value(end_raw);
                            (base, offset, capacity)
                        };

                        // Create memory segment.
                        let mut segment: MemorySegment =
                            MemorySegment::new(base, capacity, AccessPermission::RDWR)?;
                        segment.load(offset, &bytes[phdr.p_offset as usize..file_end])?;

                        image.segments.push(segment);
                    }
                }

                // Collect dependencies, preserving the `DT_NEEDED` order the
                // linker recorded them in. Symbol resolution searches this list
                // in order, so the order must not be lost. Duplicate entries are
                // dropped: a repeated `DT_NEEDED` name refers to the same
                // dependency and must occupy a single slot.
                let mut dependencies: Vec<(String, Option<Arc<Mutex<Self>>>)> = Vec::new();
                for library in elf.libraries.iter() {
                    ::syslog::debug!("load(): depends on library '{}'", library);
                    let name: String = library.to_string();
                    if dependencies.iter().any(|(existing, _)| existing == &name) {
                        continue;
                    }
                    dependencies.push((name, None));
                }

                // Collect section headers.
                let mut section_headers: BTreeMap<String, SectionHeader> = BTreeMap::new();
                for section in elf.section_headers.iter() {
                    ::syslog::debug!("load(): {:?}", section);
                    let section_name = elf.shdr_strtab.get_at(section.sh_name).unwrap_or("");
                    if let Some(_section) =
                        section_headers.insert(section_name.to_string(), section.clone())
                    {
                        let reason: &str = "duplicate section header";
                        ::syslog::warn!("load(): {} (section.name={:?})", reason, section_name);
                        return Err(Error::new(ErrorCode::BadFile, reason));
                    }
                }

                // Collect sections. Each one must lie in the image (see `LoadImage::section()`), and
                // no relocation may patch the tables (see `LoadImage::table()`).
                let dynsym: SymbolTable =
                    match Self::get_dynsym(&section_headers, &mut image, load_bias)? {
                        Some(dynsym) => dynsym,
                        None => {
                            let reason: &str = "missing dynamic symbol table";
                            ::syslog::warn!("load(): {}", reason);
                            return Err(Error::new(ErrorCode::BadFile, reason));
                        },
                    };
                // Each symbol that the library defines must have an address, which lookups through
                // the library and the global scope compute (see `symbol_address()`).
                for sym in dynsym.iter().filter(|sym| !sym.is_undefined()) {
                    Self::symbol_address(
                        Self::definition_base(load_bias, sym),
                        sym.value() as usize,
                    )?;
                }
                let dynstr: StringTable =
                    match Self::get_dynstr(&section_headers, &mut image, load_bias)? {
                        Some(dynstr) => dynstr,
                        None => {
                            let reason: &str = "missing dynamic string table";
                            ::syslog::warn!("load(): {}", reason);
                            return Err(Error::new(ErrorCode::BadFile, reason));
                        },
                    };
                let dynplt: Option<RelocationTable> =
                    Self::get_dynplt(&section_headers, &mut image, load_bias)?;
                let dynrel: Option<RelocationTable> =
                    Self::get_dynrel(&section_headers, &mut image, load_bias)?;
                let init_array: Option<(usize, usize)> =
                    Self::get_init_array(&section_headers, &image, load_bias)?;
                let fini_array: Option<(usize, usize)> =
                    Self::get_fini_array(&section_headers, &image, load_bias)?;

                // Build the symbol-lookup accelerator from the object's ELF hash
                // table, if it carries a usable one. `dynsym.len()` bounds the
                // hash chains; a `None` result means `find()` scans linearly.
                let hash: Option<SymbolHashTable> =
                    Self::get_symbol_hash(&section_headers, &mut image, load_bias, dynsym.len())?;

                // Collect `DT_RUNPATH` entries (goblin exposes them already
                // resolved against `.dynstr`). Each entry may be a colon-
                // separated list of directories; split here so the search
                // path probe can iterate them directly.
                let mut runpaths: Vec<String> = Vec::new();
                for raw in elf.runpaths.iter() {
                    for component in raw.split(':') {
                        if !component.is_empty() {
                            runpaths.push(component.to_string());
                        }
                    }
                }

                Ok(DynamicLibrary {
                    filename,
                    handle: DlHandle::allocate()?,
                    load_bias,
                    dependencies,
                    image,
                    dynsym,
                    dynstr,
                    hash,
                    dynplt,
                    dynrel,
                    init_array,
                    fini_array,
                    runpaths,
                    init_state: Arc::new(InitState::new()),
                    open_count: 0,
                    is_shared_libc,
                })
            },
            Err(error) => {
                let reason: &str = "failed to parse ELF file";
                ::syslog::warn!("load(): {} (error={:?})", reason, error);
                Err(Error::new(ErrorCode::IoErr, reason))
            },
        }
    }

    ///
    /// # Description
    ///
    /// Checks that the header of an ELF file declares the class, byte order and machine of the
    /// guest ABI (see `ELF_CLASS`).
    ///
    /// # Parameters
    ///
    /// - `elf_header`: Header of the ELF file.
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead.
    ///
    fn check_header(elf_header: &Header) -> Result<(), Error> {
        let reason: &str = if elf_header.e_ident[header::EI_CLASS] != ELF_CLASS {
            "wrong ELF class"
        } else if elf_header.e_ident[header::EI_DATA] != header::ELFDATA2LSB {
            "wrong ELF byte order"
        } else if elf_header.e_machine != ELF_MACHINE {
            "wrong ELF machine"
        } else {
            return Ok(());
        };
        ::syslog::warn!("check_header(): {reason} (header={elf_header:?})");
        Err(Error::new(ErrorCode::BadFile, reason))
    }

    ///
    /// # Description
    ///
    /// Computes the link-time range of the loadable segments of the ELF, from the lowest page of the
    /// lowest segment to the end of the highest page of the highest one, and the alignment of the
    /// library: the largest alignment of its loadable segments, and at least a page. The range
    /// includes the gaps between segments (e.g., between .text and .data), because the loader maps
    /// every segment at the same distance from the lowest one as at link time. Empty segments are
    /// skipped, because the loader does not map them.
    ///
    /// # Parameters
    ///
    /// - `elf`: A parsed ELF binary.
    ///
    /// # Returns
    ///
    /// On success, returns the base address of the range, which is the page-aligned link-time
    /// address of the lowest segment, the size of the range in bytes, and the alignment of the
    /// library. On failure, returns an [`Error`].
    ///
    fn compute_load_range(elf: &Elf) -> Result<(usize, usize, usize), Error> {
        let mut min_base: usize = usize::MAX;
        let mut max_end: usize = 0;
        let mut alignment: usize = PAGE_SIZE;
        for phdr in elf.program_headers.iter() {
            if phdr.p_type == goblin::elf::program_header::PT_LOAD && phdr.p_memsz != 0 {
                // The ELF file is of the class of the guest ABI (see `open()`), so its addresses
                // and sizes fit in `usize`.
                let seg_base: usize = mm::align_down(phdr.p_vaddr as usize, PAGE_ALIGNMENT);
                if seg_base < min_base {
                    min_base = seg_base;
                }
                let aligned_end: usize = (phdr.p_vaddr as usize)
                    .checked_add(phdr.p_memsz as usize)
                    .and_then(|end| mm::align_up(end, PAGE_ALIGNMENT))
                    .ok_or_else(|| {
                        let reason: &str = "segment end overflow";
                        ::syslog::warn!(
                            "compute_load_range(): {reason} (vaddr={:#x}, memsz={})",
                            phdr.p_vaddr,
                            phdr.p_memsz
                        );
                        Error::new(ErrorCode::BadFile, reason)
                    })?;
                if aligned_end > max_end {
                    max_end = aligned_end;
                }
                alignment = alignment.max(Self::segment_alignment(phdr)?);
            }
        }
        if max_end == 0 {
            let reason: &str = "no loadable segments found";
            ::syslog::warn!("compute_load_range(): {}", reason);
            return Err(Error::new(ErrorCode::BadFile, reason));
        }
        Ok((min_base, max_end - min_base, alignment))
    }

    ///
    /// # Description
    ///
    /// Checks the alignment of a loadable segment as the System V ABI specifies it: 0 or 1 if the
    /// segment needs no alignment, and otherwise a power of two that divides the difference between
    /// the address and the offset of the segment.
    ///
    /// # Parameters
    ///
    /// - `phdr`: Program header of the segment.
    ///
    /// # Returns
    ///
    /// On success, returns the alignment of the segment, which is 1 if the segment needs no
    /// alignment. On failure, returns an [`Error`].
    ///
    fn segment_alignment(phdr: &ProgramHeader) -> Result<usize, Error> {
        // Alignments of 0 and 1 mean that the segment needs no alignment.
        if phdr.p_align <= 1 {
            return Ok(1);
        }
        let reason: &str = if !phdr.p_align.is_power_of_two() {
            "PT_LOAD alignment is not a power of two"
        } else if (phdr.p_vaddr.wrapping_sub(phdr.p_offset) & (phdr.p_align - 1)) != 0 {
            "PT_LOAD address is not congruent to its offset"
        } else {
            // The ELF file is of the class of the guest ABI (see `open()`), so its alignments fit
            // in `usize`.
            return Ok(phdr.p_align as usize);
        };
        ::syslog::warn!(
            "segment_alignment(): {reason} (vaddr={:#x}, offset={:#x}, align={:#x})",
            phdr.p_vaddr,
            phdr.p_offset,
            phdr.p_align
        );
        Err(Error::new(ErrorCode::BadFile, reason))
    }

    /// Returns the name of the dynamic library.
    pub fn name(&self) -> &str {
        // FIXME: this function should return a reference to a c-string.
        self.filename.to_str().unwrap_or("")
    }

    /// Returns the stable handle that uniquely identifies this dynamic library.
    pub fn handle(&self) -> DlHandle {
        self.handle
    }

    /// Returns whether a segment of the dynamic library contains an address.
    pub fn contains(&self, address: VirtualAddress) -> bool {
        self.image.segments.iter().any(|segment| {
            address
                .into_raw_value()
                .checked_sub(segment.base().into_raw_value())
                .is_some_and(|offset| offset < segment.capacity())
        })
    }

    /// Gets the relocation table for global variables (`.rel.dyn).
    fn get_dynrel(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &mut LoadImage,
        load_bias: usize,
    ) -> Result<Option<RelocationTable>, Error> {
        // i386 objects carry REL relocations (`.rel.dyn`); x86-64 objects carry RELA relocations
        // (`.rela.dyn`) with explicit addends. The entry stride follows `RelocationEntry`, which is
        // the ABI-selected record, so only the section name differs.
        #[cfg(not(target_arch = "x86_64"))]
        let section_name: &str = ".rel.dyn";
        #[cfg(target_arch = "x86_64")]
        let section_name: &str = ".rela.dyn";
        if let Some(pltrel_header) = section_headers.get(section_name) {
            let dynrel_size: usize =
                pltrel_header.sh_size as usize / mem::size_of::<RelocationEntry>();
            let dynrel_table_ptr: *mut RelocationEntry =
                image.table(section_name, pltrel_header, load_bias)?;

            // SAFETY: `ptr` is a valid pointer to a relocation table of `len`.
            Ok(Some(unsafe { RelocationTable::from_raw_parts(dynrel_table_ptr, dynrel_size) }))
        } else {
            Ok(None)
        }
    }

    /// Gets a mutable reference to the relocation table for global functions (`.rel.plt`).
    fn get_dynplt(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &mut LoadImage,
        load_bias: usize,
    ) -> Result<Option<RelocationTable>, Error> {
        // i386 objects carry REL relocations (`.rel.plt`); x86-64 objects carry RELA relocations
        // (`.rela.plt`) with explicit addends.
        #[cfg(not(target_arch = "x86_64"))]
        let section_name: &str = ".rel.plt";
        #[cfg(target_arch = "x86_64")]
        let section_name: &str = ".rela.plt";
        if let Some(pltrel_header) = section_headers.get(section_name) {
            let len: usize = pltrel_header.sh_size as usize / mem::size_of::<RelocationEntry>();
            let ptr: *mut RelocationEntry = image.table(section_name, pltrel_header, load_bias)?;

            // SAFETY: `ptr` is a valid pointer to a relocation table of `len`.
            Ok(Some(unsafe { RelocationTable::from_raw_parts(ptr, len) }))
        } else {
            Ok(None)
        }
    }

    /// Gets a reference to the string table (`.dynstr`).
    fn get_dynstr(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &mut LoadImage,
        load_bias: usize,
    ) -> Result<Option<StringTable>, Error> {
        if let Some(dynstr_header) = section_headers.get(".dynstr") {
            let len: usize = dynstr_header.sh_size as usize;
            let ptr: *mut u8 = image.table(".dynstr", dynstr_header, load_bias)?;

            // SAFETY: `ptr` is a valid pointer to a string table of `len`.
            Ok(Some(unsafe { StringTable::from_raw_parts(ptr, len) }))
        } else {
            Ok(None)
        }
    }

    /// Gets a reference to the symbol table (`.dynsym`).
    fn get_dynsym(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &mut LoadImage,
        load_bias: usize,
    ) -> Result<Option<SymbolTable>, Error> {
        if let Some(dynsym_header) = section_headers.get(".dynsym") {
            let len: usize = dynsym_header.sh_size as usize / mem::size_of::<Symbol>();
            let ptr: *mut Symbol = image.table(".dynsym", dynsym_header, load_bias)?;
            // SAFETY: `ptr` is a valid pointer to a symbol table of `len`.
            Ok(Some(unsafe { SymbolTable::from_raw_parts(ptr, len) }))
        } else {
            Ok(None)
        }
    }

    /// Builds a symbol-lookup accelerator from the object's ELF hash table.
    ///
    /// Prefers `.gnu.hash` (`DT_GNU_HASH`) over `.hash` (`DT_HASH`) when both are
    /// present, since the GNU table's Bloom filter makes it the faster of the
    /// two. Returns `None` when neither section is present or usable (for
    /// example an older object linked without a hash table), in which case
    /// [`find`](Self::find) falls back to a linear `.dynsym` scan. Both hash
    /// tables index the same `.dynsym`, whose length bounds their chains.
    fn get_symbol_hash(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &mut LoadImage,
        load_bias: usize,
        symtab_len: usize,
    ) -> Result<Option<SymbolHashTable>, Error> {
        // Prefer the GNU hash table.
        if let Some(header) = section_headers.get(".gnu.hash") {
            if header.sh_addr != 0 {
                let base: *const u8 = image.table::<u8>(".gnu.hash", header, load_bias)?;
                let len: usize = header.sh_size as usize;
                // SAFETY: `base` points to the `.gnu.hash` section, which spans `len` bytes in
                // the image (see `LoadImage::section()`); `from_raw_parts`
                // validates the declared layout against `len` before use.
                if let Some(table) = unsafe { GnuHashTable::from_raw_parts(base, len, symtab_len) }
                {
                    return Ok(Some(SymbolHashTable::Gnu(table)));
                }
            }
        }

        // Fall back to the SysV hash table.
        if let Some(header) = section_headers.get(".hash") {
            if header.sh_addr != 0 {
                let base: *const u8 = image.table::<u8>(".hash", header, load_bias)?;
                let len: usize = header.sh_size as usize;
                // SAFETY: `base` points to the `.hash` section, which spans `len` bytes in the
                // image (see `LoadImage::section()`); `from_raw_parts`
                // validates the declared layout against `len` before use.
                if let Some(table) = unsafe { SysvHashTable::from_raw_parts(base, len) } {
                    return Ok(Some(SymbolHashTable::Sysv(table)));
                }
            }
        }

        Ok(None)
    }

    /// Looks up a function-pointer array section (`.init_array` / `.fini_array`)
    /// by name, returning the absolute address of the first entry and the
    /// number of `usize`-sized entries it contains.
    ///
    /// Returns `None` when the section is missing or empty. Entries are
    /// always 4 bytes on i386; if `sh_size` is not a multiple of `usize`
    /// the trailing bytes are silently truncated (a well-formed ELF should
    /// never trigger this).
    fn get_function_pointer_array(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &LoadImage,
        load_bias: usize,
        section_name: &str,
    ) -> Result<Option<(usize, usize)>, Error> {
        let Some(header) = section_headers.get(section_name) else {
            return Ok(None);
        };
        let count: usize = (header.sh_size as usize) / mem::size_of::<usize>();
        if count == 0 {
            return Ok(None);
        }
        // The entries are read unaligned (see `invoke_init_array()`).
        let base: usize = image.section::<u8>(section_name, header, load_bias)? as usize;
        Ok(Some((base, count)))
    }

    /// Gets the `.init_array` section descriptor, if present.
    fn get_init_array(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &LoadImage,
        load_bias: usize,
    ) -> Result<Option<(usize, usize)>, Error> {
        Self::get_function_pointer_array(section_headers, image, load_bias, ".init_array")
    }

    /// Gets the `.fini_array` section descriptor, if present.
    fn get_fini_array(
        section_headers: &BTreeMap<String, SectionHeader>,
        image: &LoadImage,
        load_bias: usize,
    ) -> Result<Option<(usize, usize)>, Error> {
        Self::get_function_pointer_array(section_headers, image, load_bias, ".fini_array")
    }

    /// Finds a symbol in the dynamic library.
    ///
    /// Uses the `DT_HASH` / `DT_GNU_HASH` accelerator when the object provides
    /// one, walking a short hash-bucket chain instead of the whole `.dynsym`.
    /// The chain narrows the candidates by hash; the actual name is still
    /// compared to reject hash collisions, so the result is identical to the
    /// linear scan. Objects without a usable hash section - or whose table
    /// proves inconsistent during the walk - fall back to
    /// [`find_linear`](Self::find_linear).
    ///
    /// NOTE: a `DT_GNU_HASH` table does not index undefined symbols, so a name
    /// that is only *referenced* (not defined) by this object is reported as
    /// absent here. That matches the sole caller's needs: it treats an undefined
    /// match the same as no match, resolving the symbol from the dependency tree
    /// or the global scope regardless.
    fn find(&self, symbol_name: &str) -> Option<&Symbol> {
        ::syslog::trace!("find(): symbol={} in dlname={:?}", symbol_name, self.filename);

        // Fast path: hash-bucket walk over the accelerator.
        if let Some(hash) = self.hash.as_ref() {
            match hash.lookup(symbol_name.as_bytes(), self.dynsym.len(), |idx| {
                self.dynsym
                    .get(idx as usize)
                    .and_then(|sym| self.dynstr.get_name(sym.name_offset()).ok())
                    .is_some_and(|name| !name.is_empty() && name == symbol_name)
            }) {
                Lookup::Found(index) => return self.dynsym.get(index as usize),
                Lookup::NotFound => return None,
                // An inconsistent hash table falls through to the linear scan, so
                // a malformed `.hash`/`.gnu.hash` cannot hide a symbol that this
                // object really defines.
                Lookup::Inconsistent => {},
            }
        }

        // Slow path: linear scan for objects without a usable hash section, or
        // when the accelerator proved inconsistent above.
        self.find_linear(symbol_name)
    }

    /// Linear fallback for [`find`](Self::find): scans `.dynsym` for a symbol
    /// whose name matches `symbol_name`. Used when the object carries no usable
    /// ELF hash table.
    fn find_linear(&self, symbol_name: &str) -> Option<&Symbol> {
        for sym in self.dynsym.iter() {
            if let Ok(lookup_symbol_name) = self.dynstr.get_name(sym.name_offset()) {
                if !lookup_symbol_name.is_empty() && lookup_symbol_name == symbol_name {
                    return Some(sym);
                }
            }
        }

        None
    }

    /// Looks up a symbol for **relocation resolution**, with global fallback.
    ///
    /// Search order:
    /// 1. The library itself (defined symbols).
    /// 2. The library's DT_NEEDED dependency tree (recursive).
    /// 3. The global symbol table (main executable + `RTLD_GLOBAL` symbols).
    ///
    /// Step 3 is required when binding a library's relocations against symbols
    /// exported by the main executable (`--export-dynamic`) or by libraries
    /// promoted with `RTLD_GLOBAL`. This global fallback is correct for
    /// relocation resolution but MUST NOT be used to service
    /// `dlsym(handle, ...)`: per POSIX, a request against a specific handle
    /// only searches the object's own load group. `dlsym()` therefore calls
    /// [`lookup_load_group`](Self::lookup_load_group) instead.
    ///
    /// A definition that steps 1-2 find in the shared C library (`libc.so`)
    /// yields to the main executable's own definition of the same name, when
    /// the executable exports one. The executable links `libc.a` statically and
    /// its start-of-day code sets up only that copy of the C library state
    /// (heap, stdio, errno, ...), so libraries that record `DT_NEEDED` on
    /// `libc.so`, and `libc.so` itself, then share the executable's state
    /// instead of the uninitialized copy in `libc.so`. Symbols that the
    /// executable does not define still bind to `libc.so`, and every other
    /// lookup is unchanged.
    pub fn lookup(&self, symbol_name: &str) -> Result<Option<(usize, usize)>, Error> {
        ::syslog::trace!("lookup(): symbol={}, dlname={:?}", symbol_name, self.filename);

        // Search self and dependency tree (the load group) without global
        // fallback first.
        if let Some(definition) = self.find_in_load_group(symbol_name)? {
            if definition.in_shared_libc {
                if let Some(addr) = super::executable_symbol_lookup(symbol_name) {
                    ::syslog::trace!(
                        "lookup(): binding {} to the executable instead of libc.so",
                        symbol_name
                    );
                    // Global symbols are absolute addresses, so base is 0.
                    return Ok(Some((0, addr)));
                }
            }
            return Ok(Some((definition.base, definition.value)));
        }

        // Fall back to the global symbol table (symbols from the main
        // executable, registered via --export-dynamic, plus any library
        // promoted with RTLD_GLOBAL). This fallback is performed only once at
        // the top level, not during recursive dependency traversal.
        if let Some(addr) = super::global_symbol_lookup(symbol_name) {
            // Global symbols are absolute addresses, so base is 0.
            return Ok(Some((0, addr)));
        }

        Ok(None)
    }

    /// Looks up a symbol in this library's **load group only**: the object
    /// itself plus its `DT_NEEDED` dependency tree — with NO global-scope
    /// fallback.
    ///
    /// This is the lookup path POSIX mandates for `dlsym(handle, name)`: a
    /// request against a specific handle must resolve only within the object
    /// and the objects it was loaded with, never the global scope. Using the
    /// global-fallback [`lookup`](Self::lookup) here would incorrectly resolve
    /// symbols exported by the main executable (`--export-dynamic`) or by other
    /// libraries promoted with `RTLD_GLOBAL`. Global-scope searches are reserved
    /// for the `RTLD_DEFAULT` / `dlopen(NULL)` handle, which `dlsym()` routes to
    /// `global_symbol_lookup()` separately.
    pub fn lookup_load_group(&self, symbol_name: &str) -> Result<Option<(usize, usize)>, Error> {
        ::syslog::trace!("lookup_load_group(): symbol={}, dlname={:?}", symbol_name, self.filename);

        Ok(self
            .find_in_load_group(symbol_name)?
            .map(|definition| (definition.base, definition.value)))
    }

    /// Finds the first definition of a symbol in this library's load group
    /// (see [`lookup_load_group`](Self::lookup_load_group)), and records which
    /// library provides it.
    fn find_in_load_group(&self, symbol_name: &str) -> Result<Option<LoadGroupDefinition>, Error> {
        // POSIX / System V symbol resolution searches a load group in
        // breadth-first `DT_NEEDED` order: the object itself first, then its
        // direct dependencies in the order the linker recorded them, then the
        // dependencies of those, and so on. This mirrors the order glibc walks
        // when it services a lookup against an object's `l_searchlist`, so a
        // symbol defined by more than one object in the group resolves to the
        // first definition in `DT_NEEDED` order rather than to an
        // alphabetically-first one.

        // The root object itself is the head of the search list.
        if let Some(symbol) = self.find(symbol_name) {
            if !symbol.is_undefined() {
                return Ok(Some(LoadGroupDefinition {
                    base: Self::definition_base(self.load_bias, symbol),
                    value: symbol.value() as usize,
                    in_shared_libc: self.is_shared_libc,
                }));
            }
        }

        // `visited` records the `Arc` allocation addresses of dependencies
        // already searched in this lookup, so a diamond-shaped graph searches
        // each object at most once. `queue` drives the breadth-first walk:
        // direct dependencies are enqueued in `DT_NEEDED` order and each searched
        // object appends its own dependencies to the back, so shallower and
        // earlier `DT_NEEDED` objects are always searched first. A `DT_NEEDED`
        // cycle is rejected at load time, so the bound graph is acyclic and the
        // queue is bounded by the number of dependency edges.
        let mut visited: BTreeSet<usize> = BTreeSet::new();
        let mut queue: VecDeque<Arc<Mutex<Self>>> = VecDeque::new();
        for dependency in self.dependencies.iter().filter_map(|(_, dep)| dep.as_ref()) {
            queue.push_back(dependency.clone());
        }

        while let Some(dlfile) = queue.pop_front() {
            // Skip a dependency already searched via a shorter or earlier path
            // (diamond-shaped graph).
            let id: usize = Arc::as_ptr(&dlfile) as usize;
            if visited.contains(&id) {
                continue;
            }

            // Guard against deadlock: if the mutex is held by an ancestor in our
            // call chain (a cycle back to a locked parent) or by a concurrent
            // lookup, skip rather than spinning forever. Leave it unmarked so
            // another queued edge may still search it once it is free.
            if dlfile.is_locked() {
                continue;
            }
            visited.insert(id);

            let dlfile: MutexGuard<'_, DynamicLibrary> = dlfile.lock();

            if let Some(symbol) = dlfile.find(symbol_name) {
                if !symbol.is_undefined() {
                    return Ok(Some(LoadGroupDefinition {
                        base: Self::definition_base(dlfile.load_bias, symbol),
                        value: symbol.value() as usize,
                        in_shared_libc: dlfile.is_shared_libc,
                    }));
                }
            }

            // Append this object's dependencies to the back of the queue in
            // `DT_NEEDED` order, preserving the breadth-first search order.
            for dependency in dlfile
                .dependencies
                .iter()
                .filter_map(|(_, dep)| dep.as_ref())
            {
                queue.push_back(dependency.clone());
            }
        }

        Ok(None)
    }

    ///
    /// # Description
    ///
    /// Computes the address of a symbol that a library defines: the load bias of the library plus
    /// the value of the symbol, which must not overflow.
    ///
    /// # Parameters
    ///
    /// - `load_bias`: Load bias of the library, or 0 if `value` is an address already.
    /// - `value`: Value of the symbol.
    ///
    /// # Returns
    ///
    /// On success, the address of the symbol is returned. On failure, an error is returned instead.
    ///
    pub(super) fn symbol_address(load_bias: usize, value: usize) -> Result<usize, Error> {
        load_bias.checked_add(value).ok_or_else(|| {
            let reason: &str = "symbol address overflows";
            ::syslog::warn!(
                "symbol_address(): {reason} (load_bias={load_bias:#x}, value={value:#x})"
            );
            Error::new(ErrorCode::BadFile, reason)
        })
    }

    ///
    /// # Description
    ///
    /// Gets the base that the value of a symbol that a library defines is relative to: the load
    /// bias of the library, or 0 for an absolute symbol (`SHN_ABS`), whose value is an address
    /// already (see `symbol_address()`).
    ///
    /// # Parameters
    ///
    /// - `load_bias`: Load bias of the library.
    /// - `sym`: Symbol that the library defines.
    ///
    /// # Returns
    ///
    /// The base that the value of the symbol is relative to.
    ///
    fn definition_base(load_bias: usize, sym: &Symbol) -> usize {
        if sym.is_absolute() {
            0
        } else {
            load_bias
        }
    }

    fn get_symbol(&self, rel: &RelocationEntry) -> Result<&Symbol, Error> {
        if let Some(sym) = self.dynsym.get(rel.symbol_index() as usize) {
            Ok(sym)
        } else {
            let reason: &str = "invalid symbol index";
            ::syslog::warn!("get_symbol(): {} (rel={:?})", reason, rel);
            Err(Error::new(ErrorCode::BadFile, reason))
        }
    }

    fn get_symbol_value(&self, sym: &Symbol) -> Result<usize, Error> {
        let symbol_name: &str = self.dynstr.get_name(sym.name_offset())?;
        let symbol_value: usize = match self.lookup(symbol_name)? {
            Some((base, symbol_value)) => Self::symbol_address(base, symbol_value)?,
            None => {
                // Per the System V ABI (gABI, chapter "Symbol Table"), an undefined
                // symbol whose binding is `STB_WEAK` and which cannot be resolved at
                // dynamic-link time is silently taken to have the value zero (or `NULL`
                // for function symbols). Every mainstream ELF dynamic loader (glibc
                // `elf/dl-lookup.c`, musl `ldso/dynlink.c`, FreeBSD `rtld-elf/rtld.c`,
                // Android Bionic `linker/linker_relocate.cpp`) implements this rule,
                // and we follow them here.
                //
                // Substituting zero is safe across the relocation types we currently
                // handle (R_386_32, R_386_PC32, R_386_JMP_SLOT, R_386_GLOB_DAT): the
                // resulting GOT/PLT entry or in-place 32-bit slot will be null, so any
                // code path that actually dereferences the symbol traps deterministically
                // — matching the contract the spec puts on the program (it must
                // null-check before use).
                if sym.is_undefined() && sym.is_weak() {
                    ::syslog::debug!(
                        "get_symbol_value(): resolving unresolved weak undefined symbol to zero \
                         per System V ABI (symbol_name={:?})",
                        symbol_name
                    );
                    return Ok(0);
                }

                let reason: &str = "symbol not found";
                ::syslog::warn!(
                    "get_symbol_value(): {} (symbol_name={:?}, symbol={:?})",
                    reason,
                    symbol_name,
                    sym
                );
                return Err(Error::new(ErrorCode::BadFile, reason));
            },
        };

        Ok(symbol_value)
    }

    /// Queries for the nearest symbol lower than the given address in the dynamic library, and
    /// returns the name and load address of the library, and the name and address of the symbol.
    /// The name of the symbol is a C string that ends within the string table of the library:
    /// symbols whose names do not end with a NUL within the table are skipped.
    pub fn query(
        &self,
        symbol_addr: VirtualAddress,
    ) -> Option<(*const i8, VirtualAddress, *const i8, VirtualAddress)> {
        ::syslog::trace!("query(): symbol_addr={:#X?} in dlname={:?}", symbol_addr, self.filename);

        let mut nearest_symbol: Option<(*const i8, VirtualAddress, *const i8, VirtualAddress)> =
            None;

        for sym in self.dynsym.iter() {
            // Skip undefined symbols: with the STB_WEAK handling in
            // `get_symbol_value()`, an unresolved weak undefined symbol resolves
            // to 0 — that's the right behaviour for relocation but would cause
            // `dladdr()` to report a ghost symbol at address 0 for every weak
            // undefined entry in the dynsym.  Symbols that have an in-module
            // definition (or that resolved to a real address elsewhere) are
            // never `SHN_UNDEF` in this DSO's dynsym, so this filter only
            // excludes references the loader had to substitute zero for.
            // Absolute symbols (`SHN_ABS`) are skipped too: their values are
            // not addresses in the library.
            if sym.is_undefined() || sym.is_absolute() {
                continue;
            }
            // The symbol is defined in this library, so its address is computed
            // directly rather than through `get_symbol_value()`, which may bind
            // a `libc.so` definition to the executable's (see `lookup()`).
            if let Some(symbol_value) = self.load_bias.checked_add(sym.value() as usize) {
                let sym_addr: VirtualAddress = VirtualAddress::from_raw_value(symbol_value);
                if sym_addr <= symbol_addr {
                    // The caller reads the name as a C string, which must not run past the end of
                    // the string table.
                    if let Some(name) = self
                        .dynstr
                        .get_name_bytes(sym.name_offset())
                        .and_then(|bytes| CStr::from_bytes_until_nul(bytes).ok())
                    {
                        if let Some((_, _, _, nearest_addr)) = &nearest_symbol {
                            if sym_addr > *nearest_addr {
                                nearest_symbol = Some((
                                    self.filename.as_ptr(),
                                    self.image.load_address,
                                    name.as_ptr(),
                                    sym_addr,
                                ));
                            }
                        } else {
                            nearest_symbol = Some((
                                self.filename.as_ptr(),
                                self.image.load_address,
                                name.as_ptr(),
                                sym_addr,
                            ));
                        }
                    }
                }
            }
        }

        nearest_symbol
    }

    /// Resolves a symbol in the dynamic library.
    pub fn resolve_all(&self) -> Result<(), Error> {
        ::syslog::trace!("resolve()");

        if let Some(rel) = self.dynplt.as_ref() {
            for rel in rel.iter() {
                self.resolve(rel)?;
            }
        }
        if let Some(rel) = self.dynrel.as_ref() {
            for rel in rel.iter() {
                self.resolve(rel)?;
            }
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Locates the storage unit that a relocation patches. The offset of the relocation is not
    /// trusted: the storage unit must lie in a segment of the image of the library, and overlap none
    /// of its tables, which the loader reads while it relocates the library (see
    /// `LoadImage::table()`).
    ///
    /// # Parameters
    ///
    /// - `rel`: Relocation entry.
    ///
    /// # Returns
    ///
    /// On success, a pointer to the storage unit is returned. On failure, an error is returned
    /// instead.
    ///
    fn storage_unit<T>(&self, rel: &RelocationEntry) -> Result<UnalignedPointer<T>, Error> {
        let len: usize = mem::size_of::<T>();
        let reason: &str = match self.load_bias.checked_add(rel.offset() as usize) {
            Some(target) if self.image.backs(target, len) => {
                if !self.image.overlaps_table(target, len) {
                    return Ok(UnalignedPointer::new(target as *mut T));
                }
                "relocation target overlaps a table of the library"
            },
            _ => "relocation target lies outside the library image",
        };
        ::syslog::warn!("storage_unit(): {reason} (rel={rel:?})");
        Err(Error::new(ErrorCode::BadFile, reason))
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn resolve(&self, rel: &RelocationEntry) -> Result<(), Error> {
        let storage_unit: UnalignedPointer<u32> = self.storage_unit(rel)?;

        match rel.typ()? {
            RelocationType::R_386_RELATIVE => {
                // R_386_RELATIVE relocation must have a zero symbol index.
                if rel.symbol_index() != 0 {
                    let reason: &str = "invalid R_386_RELATIVE relocation";
                    ::syslog::warn!("resolve(): {} (rel={:?})", reason, rel);
                    return Err(Error::new(ErrorCode::BadFile, reason));
                }

                unsafe {
                    Self::resolve_r_386_relative(storage_unit, self.load_bias as u32);
                }
            },

            RelocationType::R_386_32 => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;
                unsafe {
                    Self::resolve_r_386_32(storage_unit, symbol_value as u32);
                }
            },

            RelocationType::R_386_PC32 => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;

                unsafe {
                    Self::resolve_r_386_pc32(storage_unit, symbol_value as u32);
                }
            },
            RelocationType::R_386_JMP_SLOT => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;

                unsafe {
                    Self::resolve_r_386_jmp_slot(storage_unit, symbol_value as u32);
                }
            },
            RelocationType::R_386_GLOB_DAT => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;

                unsafe {
                    Self::resolve_r_386_glob_dat(storage_unit, symbol_value as u32);
                }
            },

            relocation_entry_type => {
                let reason: &str = "unsupported relocation type";
                ::syslog::warn!(
                    "resolve(): {} (relocation_type={:?}, rel={:?})",
                    reason,
                    relocation_entry_type,
                    rel
                );
                return Err(Error::new(ErrorCode::BadFile, reason));
            },
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Resolves a R_386_RELATIVE relocation.
    ///
    /// # Parameters
    ///
    /// - `storage_unit` - A pointer to the storage unit being relocated.
    /// - `load_bias` - The load bias of the shared object: the difference between its load address
    ///   and the address at which it is linked.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it performs pointer arithmetic and dereferences raw pointers.
    ///
    /// This function is safe to use if and only if all the following conditions are met:
    /// - The `storage_unit` points to the storage unit of a valid R_386_RELATIVE relocation entry.
    ///
    #[cfg(not(target_arch = "x86_64"))]
    unsafe fn resolve_r_386_relative(mut storage_unit: UnalignedPointer<u32>, load_bias: u32) {
        // ELF arithmetic (System V ABI): `B + A` is performed with wrapping 32-bit semantics. The
        // addend is a link-time address, which does not fit in an `i32` if the shared object is
        // linked at 2 GiB or above.
        let symbol_addend: u32 = storage_unit.read_unaligned();
        let relocation_value: u32 = load_bias.wrapping_add(symbol_addend);
        storage_unit.write_unaligned(relocation_value);
    }

    ///
    /// # Description
    ///
    /// Resolves a R_386_32 relocation.
    ///
    /// # Parameters
    ///
    /// - `storage_unit` - A pointer to the storage unit being relocated.
    /// - `symbol_value` - The value of the symbol being relocated.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it performs pointer arithmetic and dereferences raw pointers.
    ///
    /// This function is safe to use if and only if all the following conditions are met:
    /// - The `storage_unit` points to the storage unit of a valid R_386_32 relocation entry.
    ///
    #[cfg(not(target_arch = "x86_64"))]
    unsafe fn resolve_r_386_32(mut storage_unit: UnalignedPointer<u32>, symbol_value: u32) {
        let symbol_addend: i32 = storage_unit.read_unaligned() as i32;
        // ELF arithmetic (System V ABI): `S + A` is performed with wrapping
        // 32-bit semantics.  Use `wrapping_add_signed` instead of
        // `strict_add_signed` so that the loader does not panic when
        // resolving a weak undefined symbol (`S == 0`) against a negative
        // addend, which is legal per spec.
        let final_value: u32 = symbol_value.wrapping_add_signed(symbol_addend);
        storage_unit.write_unaligned(final_value);
    }

    ///
    /// # Description
    ///
    /// Resolves a R_386_JMP_SLOT relocation.
    ///
    /// # Parameters
    ///
    /// - `storage_unit` - A pointer to the storage unit being relocated.
    /// - `symbol_value` - The value of the symbol being relocated.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it performs pointer arithmetic and dereferences raw pointers.
    ///
    /// This function is safe to use if and only if all the following conditions are met:
    /// - The `storage_unit` points to the storage unit of a valid R_386_JMP_SLOT relocation entry.
    ///
    #[cfg(not(target_arch = "x86_64"))]
    unsafe fn resolve_r_386_jmp_slot(mut storage_unit: UnalignedPointer<u32>, symbol_value: u32) {
        storage_unit.write_unaligned(symbol_value);
    }

    ///
    /// # Description
    ///
    /// Resolves a R_386_GLOB_DAT relocation.
    ///
    /// # Parameters
    ///
    /// - `storage_unit` - A pointer to the storage unit being relocated.
    /// - `symbol_value` - The value of the symbol being relocated.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it performs pointer arithmetic and dereferences raw pointers.
    ///
    /// This function is safe to use if and only if all the following conditions are met:
    /// - The `storage_unit` points to the storage unit of a valid R_386_GLOB_DAT relocation entry.
    ///
    #[cfg(not(target_arch = "x86_64"))]
    unsafe fn resolve_r_386_glob_dat(mut storage_unit: UnalignedPointer<u32>, symbol_value: u32) {
        storage_unit.write_unaligned(symbol_value);
    }

    ///
    /// # Description
    ///
    /// Resolves a R_386_PC32 relocation.
    ///
    /// # Parameters
    ///
    /// - `storage_unit` - A pointer to the storage unit being relocated.
    /// - `symbol_value` - The value of the symbol being relocated.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it performs pointer arithmetic and dereferences raw pointers.
    ///
    /// This function is safe to use if and only if all the following conditions are met:
    /// - The `storage_unit` points to the storage unit of a valid R_386_PC32 relocation entry.
    ///
    #[cfg(not(target_arch = "x86_64"))]
    unsafe fn resolve_r_386_pc32(mut storage_unit: UnalignedPointer<u32>, symbol_value: u32) {
        let symbol_addend: i32 = storage_unit.read_unaligned() as i32;
        let relocation_offset: u32 = storage_unit.as_ptr() as u32;
        let final_value: u32 =
            crate::dlfcn::relocation::r_386_pc32(symbol_value, symbol_addend, relocation_offset);
        storage_unit.write_unaligned(final_value);
    }

    /// Resolves the relocations of an x86-64 (RELA) dynamic object. Mirrors the i386 REL path but
    /// reads the explicit `r_addend` from each entry instead of an in-place addend, and writes
    /// 64-bit-wide GOT / relative slots.
    #[cfg(target_arch = "x86_64")]
    fn resolve(&self, rel: &RelocationEntry) -> Result<(), Error> {
        let storage_unit: UnalignedPointer<u64> = self.storage_unit(rel)?;
        let addend: i64 = rel.addend();

        match rel.typ()? {
            RelocationType::R_X86_64_RELATIVE => {
                // R_X86_64_RELATIVE relocation must have a zero symbol index.
                if rel.symbol_index() != 0 {
                    let reason: &str = "invalid R_X86_64_RELATIVE relocation";
                    ::syslog::warn!("resolve(): {} (rel={:?})", reason, rel);
                    return Err(Error::new(ErrorCode::BadFile, reason));
                }

                unsafe {
                    Self::resolve_r_x86_64_relative(storage_unit, self.load_bias as u64, addend);
                }
            },
            RelocationType::R_X86_64_64 => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;
                unsafe {
                    Self::resolve_r_x86_64_64(storage_unit, symbol_value as u64, addend);
                }
            },
            RelocationType::R_X86_64_GLOB_DAT => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;
                unsafe {
                    Self::resolve_r_x86_64_glob_dat(storage_unit, symbol_value as u64);
                }
            },
            RelocationType::R_X86_64_JUMP_SLOT => {
                let sym: &Symbol = self.get_symbol(rel)?;
                let symbol_value: usize = self.get_symbol_value(sym)?;
                unsafe {
                    Self::resolve_r_x86_64_jump_slot(storage_unit, symbol_value as u64);
                }
            },

            relocation_entry_type => {
                let reason: &str = "unsupported relocation type";
                ::syslog::warn!(
                    "resolve(): {} (relocation_type={:?}, rel={:?})",
                    reason,
                    relocation_entry_type,
                    rel
                );
                return Err(Error::new(ErrorCode::BadFile, reason));
            },
        }

        Ok(())
    }

    ///
    /// # Description
    ///
    /// Resolves an R_X86_64_RELATIVE relocation (`B + A`, written as a 64-bit value). `B` is the
    /// load bias of the shared object, and `A` is the explicit RELA addend.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it dereferences a raw pointer.
    ///
    /// This function is safe to use if and only if the `storage_unit` points to the 8-byte storage
    /// unit of a valid R_X86_64_RELATIVE relocation entry.
    ///
    #[cfg(target_arch = "x86_64")]
    unsafe fn resolve_r_x86_64_relative(
        mut storage_unit: UnalignedPointer<u64>,
        load_bias: u64,
        addend: i64,
    ) {
        let relocation_value: u64 = load_bias.wrapping_add_signed(addend);
        storage_unit.write_unaligned(relocation_value);
    }

    ///
    /// # Description
    ///
    /// Resolves an R_X86_64_64 relocation (`S + A`, written as a 64-bit value). `A` is the explicit
    /// RELA addend.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it dereferences a raw pointer.
    ///
    /// This function is safe to use if and only if the `storage_unit` points to the 8-byte storage
    /// unit of a valid R_X86_64_64 relocation entry.
    ///
    #[cfg(target_arch = "x86_64")]
    unsafe fn resolve_r_x86_64_64(
        mut storage_unit: UnalignedPointer<u64>,
        symbol_value: u64,
        addend: i64,
    ) {
        // ELF arithmetic (System V ABI): `S + A` with wrapping 64-bit semantics so that resolving a
        // weak undefined symbol (`S == 0`) against a negative addend does not panic.
        let final_value: u64 = symbol_value.wrapping_add_signed(addend);
        storage_unit.write_unaligned(final_value);
    }

    ///
    /// # Description
    ///
    /// Resolves an R_X86_64_GLOB_DAT relocation (`S`, written into a 64-bit GOT slot).
    ///
    /// # Safety
    ///
    /// This function is unsafe because it dereferences a raw pointer.
    ///
    /// This function is safe to use if and only if the `storage_unit` points to the 8-byte storage
    /// unit of a valid R_X86_64_GLOB_DAT relocation entry.
    ///
    #[cfg(target_arch = "x86_64")]
    unsafe fn resolve_r_x86_64_glob_dat(
        mut storage_unit: UnalignedPointer<u64>,
        symbol_value: u64,
    ) {
        storage_unit.write_unaligned(symbol_value);
    }

    ///
    /// # Description
    ///
    /// Resolves an R_X86_64_JUMP_SLOT relocation (`S`, written into a 64-bit PLT/GOT slot).
    ///
    /// # Safety
    ///
    /// This function is unsafe because it dereferences a raw pointer.
    ///
    /// This function is safe to use if and only if the `storage_unit` points to the 8-byte storage
    /// unit of a valid R_X86_64_JUMP_SLOT relocation entry.
    ///
    #[cfg(target_arch = "x86_64")]
    unsafe fn resolve_r_x86_64_jump_slot(
        mut storage_unit: UnalignedPointer<u64>,
        symbol_value: u64,
    ) {
        storage_unit.write_unaligned(symbol_value);
    }

    /// Returns a clone of this library's dependency list, in `DT_NEEDED` order.
    pub fn dependencies(&self) -> Vec<(String, Option<Arc<Mutex<Self>>>)> {
        self.dependencies.clone()
    }

    /// Returns the handles of all bound dependencies.
    pub fn dependency_handles(&self) -> Vec<DlHandle> {
        self.dependencies
            .iter()
            .filter_map(|(_, dep)| dep.as_ref().map(|d| d.lock().handle()))
            .collect()
    }

    /// Iterates over all defined (non-undefined) symbols exported by this
    /// library, yielding `(name, absolute_address)` pairs.
    pub fn exported_symbols(&self) -> Vec<(&str, usize)> {
        let mut result: Vec<(&str, usize)> = Vec::new();
        for sym in self.dynsym.iter() {
            if sym.is_undefined() {
                continue;
            }
            match self.dynstr.get_name(sym.name_offset()) {
                Ok(name) if !name.is_empty() => {
                    // `open()` rejects a library that defines a symbol without an address.
                    let base: usize = Self::definition_base(self.load_bias, sym);
                    if let Ok(addr) = Self::symbol_address(base, sym.value() as usize) {
                        result.push((name, addr));
                    }
                },
                Err(e) => {
                    ::syslog::warn!(
                        "exported_symbols(): skipping symbol at offset {} (error={:?})",
                        sym.name_offset(),
                        e
                    );
                },
                _ => {},
            }
        }
        result
    }

    /// Binds a dependency to the dynamic library.
    pub fn bind_dependency(
        &mut self,
        name: String,
        library: Arc<Mutex<Self>>,
    ) -> Result<(), Error> {
        match self.dependencies.iter_mut().find(|entry| entry.0 == name) {
            Some(entry) => {
                if entry.1.is_some() {
                    let reason: &str = "dependency already loaded";
                    ::syslog::warn!("bind_dependency(): {}", reason);
                    return Err(Error::new(ErrorCode::BadFile, reason));
                }
                entry.1 = Some(library);
                Ok(())
            },
            None => {
                let reason: &str = "dependency not listed";
                ::syslog::warn!("bind_dependency(): {}", reason);
                Err(Error::new(ErrorCode::BadFile, reason))
            },
        }
    }

    /// Detaches and returns all bound dependencies of the dynamic library.
    ///
    /// Each returned dependency edge is removed from this library, so the
    /// `Arc` references it held are released to the caller. `dlclose` relies
    /// on this to drop a dependent's hold on its dependencies before deciding
    /// whether those dependencies have become unreferenced and can be
    /// unloaded.
    pub fn take_dependencies(&mut self) -> Vec<(String, Arc<Mutex<Self>>)> {
        let mut dependencies: Vec<(String, Arc<Mutex<Self>>)> = Vec::new();
        for (name, library) in self.dependencies.iter_mut() {
            if let Some(library) = library.take() {
                dependencies.push((name.clone(), library));
            }
        }
        dependencies
    }

    ///
    /// # Description
    ///
    /// Prepares the memory image of the library to be unloaded once `dlclose()` drops the library,
    /// which it removed from the registry of libraries that the caller still holds. The range of the
    /// image is recorded as in flight, so that the child of a `fork()` that duplicates the process
    /// before the library is dropped unmaps and releases it. Recording the range requires that the
    /// signals that the calling thread could catch stay blocked until the library is dropped.
    /// Otherwise, or if the range cannot be recorded, the image is unloaded at once, which no
    /// `fork()` interleaves with, as `fork()` takes the registry.
    ///
    /// # Parameters
    ///
    /// - `signals_blocked`: Whether the signals that the calling thread could catch stay blocked
    ///   until the library is dropped.
    ///
    pub fn prepare_unload(&mut self, signals_blocked: bool) {
        if !signals_blocked || self.image.record_unloading().is_err() {
            self.image.unload();
        }
    }

    /// Returns the `DT_RUNPATH` directories of the library, split on `:`.
    pub fn runpaths(&self) -> &[String] {
        &self.runpaths
    }

    /// Returns a cloneable handle to this library's construction state so a
    /// concurrent `dlopen` can wait for its constructors to finish without
    /// holding any dlfcn lock.
    pub fn init_state(&self) -> Arc<InitState> {
        self.init_state.clone()
    }

    /// Returns the number of outstanding direct `dlopen()` handles for this
    /// library (glibc's `l_direct_opencount`).
    pub fn open_count(&self) -> usize {
        self.open_count
    }

    /// Records an additional direct `dlopen()` of this library and returns the
    /// updated open count. Invoked on both the initial load and every
    /// subsequent cache hit so that staggered open/close sequences keep the
    /// library loaded while any handle is still live.
    pub fn increment_open_count(&mut self) -> usize {
        self.open_count = self.open_count.saturating_add(1);
        self.open_count
    }

    /// Balances a direct `dlopen()` with a `dlclose()` and returns the updated
    /// open count. Saturates at zero so an unbalanced `dlclose()` cannot
    /// underflow the counter.
    pub fn decrement_open_count(&mut self) -> usize {
        self.open_count = self.open_count.saturating_sub(1);
        self.open_count
    }

    /// Returns the loaded `.init_array` descriptor as `(base_address,
    /// entry_count)`, or `None` if the library has no constructors.
    ///
    /// Callers should snapshot this under the library's mutex, drop the
    /// mutex, and then invoke the entries via [`invoke_init_array`]. The
    /// descriptor remains valid for as long as the owning
    /// `Arc<Mutex<DynamicLibrary>>` is alive.
    pub fn init_array_descriptor(&self) -> Option<(usize, usize)> {
        self.init_array
    }

    /// Returns the loaded `.fini_array` descriptor as `(base_address,
    /// entry_count)`, or `None` if the library has no destructors.
    ///
    /// See [`init_array_descriptor`](Self::init_array_descriptor) for the
    /// expected lock-handling pattern.
    pub fn fini_array_descriptor(&self) -> Option<(usize, usize)> {
        self.fini_array
    }

    /// Invokes every function pointer in the supplied `.init_array`
    /// descriptor in order, as required by the System V ABI for shared-
    /// object constructor execution.
    ///
    /// `name` is purely for diagnostic logging.
    ///
    /// # Locking
    ///
    /// This function must be called with **no** dlfcn locks held — neither
    /// `DYNAMIC_LIBRARY_REGISTRY` nor the per-library mutex. Constructors
    /// may legally call `dlsym` (and, in a future relaxation, `dlopen`),
    /// both of which would otherwise re-enter the same locks and deadlock.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that `descriptor` was produced by
    /// [`init_array_descriptor`](Self::init_array_descriptor) from a
    /// `DynamicLibrary` whose memory segments are still mapped, that
    /// `resolve_all` has already applied any `R_386_RELATIVE` patches to
    /// the section, and that the holding `Arc` lives until this call
    /// returns. Entry values equal to `0` or `usize::MAX` are treated as
    /// sentinels and skipped, matching the glibc loader behaviour.
    pub unsafe fn invoke_init_array(descriptor: Option<(usize, usize)>, name: &str) {
        let (base, count): (usize, usize) = match descriptor {
            Some(range) => range,
            None => return,
        };
        ::syslog::debug!("invoke_init_array(): library={:?} entries={}", name, count);
        for index in 0..count {
            // SAFETY: `base` points to the loaded `.init_array` section of
            // the originating library and `count` is the number of
            // `usize`-sized entries it contains.
            let entry_ptr: *const usize = (base + index * mem::size_of::<usize>()) as *const usize;
            let entry: usize = unsafe { entry_ptr.read_unaligned() };
            if entry == 0 || entry == usize::MAX {
                continue;
            }
            // SAFETY: the .init_array entry is a function pointer with C
            // calling convention and no arguments per the System V ABI.
            let func: extern "C" fn() = unsafe { mem::transmute::<usize, extern "C" fn()>(entry) };
            func();
        }
    }

    /// Invokes every function pointer in the supplied `.fini_array`
    /// descriptor in reverse order, as required by the System V ABI for
    /// shared-object destructor execution. Must be called before the
    /// library's memory segments are unmapped.
    ///
    /// `name` is purely for diagnostic logging.
    ///
    /// # Locking
    ///
    /// This function must be called with **no** dlfcn locks held -- neither
    /// `DYNAMIC_LIBRARY_REGISTRY` nor the per-library mutex of the
    /// originating library. The `dlclose()` caller releases
    /// `DYNAMIC_LIBRARY_REGISTRY` before invoking any destructor, so a
    /// destructor may legally call back into `dlopen`/`dlclose`/`dlsym`
    /// without deadlocking. The libraries being unloaded are left in the
    /// registry, with their dependency edges intact, until *every* destructor
    /// has run (see `dlclose`); therefore `dlsym(self_handle, ...)` and a
    /// re-entrant `dlopen` of the closing library (or of one of its
    /// still-loaded dependencies) resolve correctly during teardown instead
    /// of failing or mapping a second copy.
    ///
    /// # Safety
    ///
    /// See [`invoke_init_array`](Self::invoke_init_array).
    pub unsafe fn invoke_fini_array(descriptor: Option<(usize, usize)>, name: &str) {
        let (base, count): (usize, usize) = match descriptor {
            Some(range) => range,
            None => return,
        };
        ::syslog::debug!("invoke_fini_array(): library={:?} entries={}", name, count);
        for index in (0..count).rev() {
            // SAFETY: see `invoke_init_array`.
            let entry_ptr: *const usize = (base + index * mem::size_of::<usize>()) as *const usize;
            let entry: usize = unsafe { entry_ptr.read_unaligned() };
            if entry == 0 || entry == usize::MAX {
                continue;
            }
            let func: extern "C" fn() = unsafe { mem::transmute::<usize, extern "C" fn()>(entry) };
            func();
        }
    }
}

impl fmt::Debug for DynamicLibrary {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "DlFile {{ name={:?} }}", self.filename)
    }
}
