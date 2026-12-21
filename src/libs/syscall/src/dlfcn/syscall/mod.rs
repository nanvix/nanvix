// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Lint Configuration
//====================================================================================================

#![forbid(clippy::unwrap_used)]
#![forbid(clippy::expect_used)]

//==================================================================================================
// Modules
//==================================================================================================

mod dladdr;
mod dlclose;
mod dlerror;
mod dlopen;
mod dlsym;
mod dynlib;
mod exe_link;

//==================================================================================================
// Imports
//===================================================================================================

pub use self::dynlib::DlHandle;

use self::dynlib::DynamicLibrary;
use crate::{
    fork_handlers::{
        self,
        lock_masked,
        MaskedGuard,
    },
    rpc::SignalMaskGuard,
};
use ::alloc::{
    collections::btree_map::BTreeMap,
    string::String,
    sync::Arc,
    vec::Vec,
};
use ::core::sync::atomic::{
    AtomicI32,
    Ordering,
};
use ::elf::{
    StringTable,
    SymbolTable,
};
use ::spin::{
    Lazy,
    Mutex,
    MutexGuard,
    Once,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};

//==================================================================================================

/// Registry of the loaded libraries, keyed by handle. `fork()` takes the lock, so its holders block
/// the signals that they could catch (see [`lock_masked()`]), as do the holders of the other locks
/// of the loader below. A holder of the registry may wait for the lock of a library, so the threads
/// that lock a library without the registry block these signals too. The threads that load or
/// unload libraries, which hold the registry across kernel calls, take it with
/// [`lock_registry_for_update()`].
static DYNAMIC_LIBRARY_REGISTRY: Lazy<Mutex<BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

/// A definition recorded in the global symbol table.
struct GlobalSymbol {
    /// Absolute address of the definition.
    address: usize,
    /// Whether the definition comes from the main executable, rather than from a library loaded
    /// with `RTLD_GLOBAL`.
    in_executable: bool,
}

/// Global symbol table for symbols available to dynamically loaded libraries.
///
/// This table is populated from two sources:
/// 1. The main executable's `.dynsym`/`.dynstr` sections (populated via
///    `dlinit()` when the executable is linked with `--export-dynamic`).
/// 2. Shared libraries loaded with `RTLD_GLOBAL` (populated via
///    `register_library_in_global_scope()`).
///
/// When a dynamically loaded library has unresolved symbols, this table
/// is consulted as a last resort, enabling symbol resolution across
/// independently loaded libraries. The first definition of a name wins, and
/// `dlinit()` always runs first, so a name that the executable defines always
/// maps to the executable's definition.
static GLOBAL_SYMBOL_TABLE: Lazy<Mutex<BTreeMap<String, GlobalSymbol>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

/// Pinned references to libraries loaded with `RTLD_GLOBAL`.
///
/// When a library is registered in the global scope, an extra `Arc` reference
/// is stored here. This prevents `dlclose()` from actually unloading the
/// library (the `Arc::strong_count` check in `dlclose` will see the extra
/// reference), ensuring that the absolute addresses recorded in
/// `GLOBAL_SYMBOL_TABLE` remain valid for the lifetime of the process.
/// This is equivalent to Linux's `RTLD_NODELETE` behavior for global libraries.
static GLOBAL_PINNED_LIBRARIES: Lazy<Mutex<Vec<Arc<Mutex<DynamicLibrary>>>>> =
    Lazy::new(|| Mutex::new(Vec::new()));

/// Pinned references to the libraries that contain fork handlers registered with
/// `pthread_atfork()`.
///
/// Fork handlers cannot be unregistered, so `fork()` calls them for the lifetime of the process.
/// The extra `Arc` reference stored here keeps `dlclose()` from unloading such a library, as
/// [`GLOBAL_PINNED_LIBRARIES`] does for the libraries loaded with `RTLD_GLOBAL`. The lists are kept
/// apart, because only the libraries in the global scope publish their symbols and run their
/// destructors at exit: a library pinned here runs its destructors neither when it is closed nor at
/// exit, like a library that is still open when the process exits.
static ATFORK_PINNED_LIBRARIES: Mutex<Vec<Arc<Mutex<DynamicLibrary>>>> = Mutex::new(Vec::new());

/// Default directories searched when a `DT_NEEDED` entry contains a bare
/// library name (no path separator). Modelled after Linux's default search
/// paths (`/lib`, `/usr/lib`), but simplified to the single `lib/` directory
/// that Nanvix uses for shared libraries.
static LIBRARY_SEARCH_PATHS: Lazy<Mutex<Vec<String>>> =
    Lazy::new(|| Mutex::new(alloc::vec!["lib/".into()]));

/// Ensures `dlinit` runs at most once.
static DLINIT_ONCE: Once = Once::new();

/// Ensures the global-scope `.fini_array` destructors run at most once.
static GLOBAL_FINI_ONCE: Once = Once::new();

/// Identifier, in the parent, of the thread that forks, which the `prepare` fork handler of the
/// loader records for its `child` handler while it holds the registry, or a negative value if it
/// could not be resolved.
static FORKING_TID: AtomicI32 = AtomicI32::new(-1);

/// Resolves a library filename to a canonical path.
///
/// If `filename` contains a path separator (`/`), it is treated as an explicit
/// path (absolute or relative with directory component) and is only
/// normalized by [`canonicalize`], which keeps the leading `/` of an absolute
/// path. This matches Linux behavior, where absolute and relative paths bypass
/// `LD_LIBRARY_PATH` and are passed straight through to `open()`.
///
/// If `filename` is a bare name (no `/`), the function tries each directory in
/// the following order, returning the first path for which the file exists:
///
/// 1. The directories listed in `runpaths` (caller-supplied, typically the
///    `DT_RUNPATH` entries of the library whose dependency is being resolved).
///    `$ORIGIN` inside an entry is substituted with `"."` (the current
///    working directory). This is a temporary approximation; the System V
///    `ld.so` convention is to substitute the directory of the loading
///    library, which Nanvix does not yet track per-library.
/// 2. The directories in [`LIBRARY_SEARCH_PATHS`] (currently just `"lib/"`).
///
/// If no match is found the bare name is returned so that the subsequent
/// `open_regular_file` call produces the appropriate error.
///
/// # Absolute paths must stay absolute
///
/// Earlier revisions of this function also called `.trim_start_matches('/')`
/// on absolute paths, on the assumption that the VFS accepted both forms
/// and that this produced a more canonical form for the
/// already-loaded-library lookup in `dlopen`.  In practice that conversion
/// makes the subsequent `openat()` resolve the path against the caller's
/// CWD instead of the filesystem root, which silently breaks
/// `dlopen("/lib/foo.so")` for any caller whose CWD is not `/`.
/// CPython's `regrtest` (which sets `TMPDIR=/tmp` and `chdir`s before
/// running tests) is the canonical reproducer.
///
/// NOTE: The probe opens and immediately closes a file descriptor per
/// candidate path. The matched file is re-opened by `DynamicLibrary::open()`.
/// This double-open is accepted for simplicity; a stat-based probe would
/// avoid it but is not currently available in the Nanvix VFS API.
///
/// `DT_RPATH` (the predecessor to `DT_RUNPATH`) is intentionally not consulted:
/// it is deprecated by the System V gABI and modern toolchains emit
/// `DT_RUNPATH` instead.
pub(super) fn resolve_library_path(filename: &str, runpaths: Option<&[String]>) -> String {
    // If the original filename contains a path separator, the caller provided
    // an explicit path (absolute or relative with directory). Normalize it
    // but do NOT search configured directories — matching Linux behavior
    // where absolute/relative paths bypass `LD_LIBRARY_PATH`.
    if filename.contains('/') {
        return canonicalize(filename);
    }

    // Bare library name (no path separator) — search runpaths first, then
    // the configured default directories.
    if let Some(runpaths) = runpaths {
        for dir in runpaths.iter() {
            let dir: String = substitute_origin(dir);
            let candidate: String = join_dir(&dir, filename);
            if probe_exists(&candidate) {
                // Apply the same canonicalization as the explicit-path
                // branch above so callers that compare against already-
                // loaded library names (which are stored canonically)
                // don't see duplicates like `"./libfoo.so"` vs
                // `"libfoo.so"`. Canonicalization keeps a leading "/" so
                // that an absolute DT_RUNPATH entry (e.g. `"/usr/lib"`)
                // keeps resolving against the filesystem root rather than
                // the caller's CWD.
                let canonical: String = canonicalize(&candidate);
                ::syslog::debug!(
                    "resolve_library_path(): resolved '{}' via DT_RUNPATH -> '{}'",
                    filename,
                    canonical
                );
                return canonical;
            }
        }
    }

    // Clone the path list under the lock, then release it before probing
    // the filesystem (which involves I/O and should not hold a spinlock).
    let search_paths: Vec<String> = lock_masked(&LIBRARY_SEARCH_PATHS).clone();
    for dir in search_paths.iter() {
        let candidate: String = join_dir(dir, filename);
        if probe_exists(&candidate) {
            let canonical: String = canonicalize(&candidate);
            ::syslog::debug!("resolve_library_path(): resolved '{}' -> '{}'", filename, canonical);
            return canonical;
        }
    }

    // Fall back to the original name (will produce a clear error at open time).
    ::syslog::debug!("resolve_library_path(): no match for '{}', using as-is", filename);
    String::from(filename)
}

/// Normalizes a library path to the canonical form used throughout the dlfcn
/// layer (e.g. `"lib/libc.so"`), so that equivalent spellings such as
/// `"./lib//libc.so"` share one entry in the already-loaded-library lookup.
///
/// The canonical path is also what `open()` receives, so only rewrites that
/// keep the file it names are applied (see [`fs_core::path::normalize`]):
/// redundant separators and `.` components are removed, but a leading `/`
/// keeps an absolute path resolving against the filesystem root regardless of
/// the caller's CWD. `..` components are kept, because on a hostfs mount the
/// name before one may be a symbolic link, whose parent only the host can
/// resolve. A trailing separator is kept so that opening the path still fails
/// with `ENOTDIR`, as a library is not a directory.
fn canonicalize(path: &str) -> String {
    ::fs_core::path::normalize(path)
}

/// Joins a directory and filename without introducing duplicate separators.
fn join_dir(dir: &str, filename: &str) -> String {
    if dir.is_empty() {
        return String::from(filename);
    }
    if dir.ends_with('/') {
        alloc::format!("{}{}", dir, filename)
    } else {
        alloc::format!("{}/{}", dir, filename)
    }
}

/// Substitutes `$ORIGIN` in a runpath entry. Nanvix has no per-process loader
/// directory concept yet, so `$ORIGIN` is currently expanded to `"."` (the
/// current working directory). This is a temporary approximation: the System V
/// `ld.so` convention is to expand `$ORIGIN` to the directory containing the
/// loading library, which Nanvix does not yet track per-library. Keeping a
/// well-formed substitution (rather than the empty string) avoids producing
/// invalid paths like `"//lib"` from entries such as `"$ORIGIN/lib"`.
fn substitute_origin(entry: &str) -> String {
    if !entry.contains("$ORIGIN") {
        return String::from(entry);
    }
    entry.replace("$ORIGIN", ".")
}

/// Returns `true` if a regular file exists at `candidate`. The probe opens the file close-on-fork
/// and close-on-exec, as [`DynamicLibrary::open()`] does. The caller may not hold the registry,
/// whose holders block the signals that they could catch, so the probe blocks them itself until it
/// closed the file. Otherwise, a handler could fork while the file is open, and a child that went
/// on with the probe, which does not inherit its descriptor, would close another descriptor that
/// the child got with the same number.
fn probe_exists(candidate: &str) -> bool {
    let path: crate::safe::FileSystemPath = match crate::safe::FileSystemPath::new(candidate) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let _signal_mask: Option<SignalMaskGuard> = match SignalMaskGuard::block_all() {
        Ok(signal_mask) => Some(signal_mask),
        Err(_error) => {
            ::syslog::warn!("probe_exists(): failed to block signals (error={_error:?})");
            None
        },
    };
    // The file closes at the end of this statement, with signals still blocked. Returning the
    // expression instead would close it after unblocking them, as the temporaries of the tail
    // expression of a function outlive its locals.
    let exists: bool = crate::safe::FileSystem::open_regular_file(
        &path,
        &crate::safe::RegularFileOpenFlags::read_only()
            .set_close_on_fork(true)
            .set_close_on_exec(true),
        None,
    )
    .is_ok();
    exists
}

/// Populates `GLOBAL_SYMBOL_TABLE` from the executable's `.dynsym`/`.dynstr`
/// sections. The linker script emits `__dynsym_start/__dynsym_end` and
/// `__dynstr_start/__dynstr_end` boundary symbols around these sections when
/// the executable is linked with `--export-dynamic`.
///
/// If the executable was linked without `--export-dynamic` (boundaries are
/// equal), this function is a harmless no-op.
pub fn dlinit() {
    if DLINIT_ONCE.is_completed() {
        return;
    }
    // Signals stay blocked until the initialization completed: a signal handler that forks would
    // otherwise wait forever, in the `prepare` fork handler of the loader, for its own thread.
    let _signal_mask: Option<SignalMaskGuard> = SignalMaskGuard::block_all()
        .inspect_err(|_error| ::syslog::warn!("dlinit(): failed to block signals ({_error:?})"))
        .ok();
    DLINIT_ONCE.call_once(|| {
        // SAFETY: These symbols are defined by the linker script and point to
        // valid in-memory sections that are part of the loaded executable image.
        let (dynsym_start, dynsym_end, dynstr_start, dynstr_end) = unsafe {
            extern "C" {
                static __dynsym_start: u8;
                static __dynsym_end: u8;
                static __dynstr_start: u8;
                static __dynstr_end: u8;
            }
            (
                &__dynsym_start as *const u8 as usize,
                &__dynsym_end as *const u8 as usize,
                &__dynstr_start as *const u8 as usize,
                &__dynstr_end as *const u8 as usize,
            )
        };

        let dynsym_size: usize = dynsym_end.saturating_sub(dynsym_start);
        let dynstr_size: usize = dynstr_end.saturating_sub(dynstr_start);

        // Nothing to do if the executable has no dynamic symbol table.
        if dynsym_size == 0 || dynstr_size == 0 {
            ::syslog::trace!("dlinit(): no .dynsym/.dynstr sections found");
            return;
        }

        let sym_entry_size: usize = core::mem::size_of::<elf::Symbol>();
        let sym_count: usize = dynsym_size / sym_entry_size;

        // SAFETY: The linker-script boundaries guarantee that these pointers
        // span valid, correctly-aligned ELF symbol and string table data that
        // is part of the loaded executable image and will not be deallocated.
        let dynsym =
            unsafe { SymbolTable::from_raw_parts(dynsym_start as *mut elf::Symbol, sym_count) };
        let dynstr = unsafe { StringTable::from_raw_parts(dynstr_start as *const u8, dynstr_size) };

        let mut table: MaskedGuard<'_, BTreeMap<String, GlobalSymbol>> =
            lock_masked(&GLOBAL_SYMBOL_TABLE);
        let mut count: usize = 0;

        for sym in dynsym.iter() {
            // Skip undefined symbols; names are further validated below.
            if sym.is_undefined() {
                continue;
            }
            if let Ok(name) = dynstr.get_name(sym.name_offset()) {
                if !name.is_empty() {
                    use ::alloc::collections::btree_map::Entry;
                    if let Entry::Vacant(e) = table.entry(String::from(name)) {
                        e.insert(GlobalSymbol {
                            address: sym.value() as usize,
                            in_executable: true,
                        });
                        count += 1;
                    }
                }
            }
        }

        ::syslog::trace!("dlinit(): registered {} symbols from executable", count);
    });
}

/// Looks up a symbol in the global symbol table.
///
/// Searches symbols from the main executable and any libraries registered
/// with `RTLD_GLOBAL`. Ensures the table is populated before the first lookup.
pub(super) fn global_symbol_lookup(name: &str) -> Option<usize> {
    dlinit();
    lock_masked(&GLOBAL_SYMBOL_TABLE)
        .get(name)
        .map(|symbol| symbol.address)
}

/// Looks up a symbol that the main executable itself defines and exports.
///
/// Unlike [`global_symbol_lookup`], this ignores the definitions of libraries
/// registered with `RTLD_GLOBAL`. Ensures the table is populated before the
/// first lookup.
pub(super) fn executable_symbol_lookup(name: &str) -> Option<usize> {
    dlinit();
    lock_masked(&GLOBAL_SYMBOL_TABLE)
        .get(name)
        .filter(|symbol| symbol.in_executable)
        .map(|symbol| symbol.address)
}

/// Registers all defined (non-undefined) symbols from a loaded shared library
/// into the global symbol table. Called when a library is loaded with
/// `RTLD_GLOBAL` so its symbols are available for subsequently loaded libraries.
///
/// The library is also pinned via an extra `Arc` reference in
/// `GLOBAL_PINNED_LIBRARIES`, preventing `dlclose()` from unloading it and
/// leaving dangling addresses in the global symbol table.
///
/// Repeated calls for the same library are idempotent — duplicate pins are
/// not created and already-registered symbols are not overwritten.
///
/// NOTE: Symbols registered here are NOT removed when the library is closed
/// via `dlclose()`. The library is pinned (via `GLOBAL_PINNED_LIBRARIES`) to
/// prevent actual unloading, ensuring the recorded absolute addresses remain
/// valid for the lifetime of the process.
pub(super) fn register_library_in_global_scope(lib_arc: &Arc<Mutex<DynamicLibrary>>) {
    // Hold the pin lock across the entire check-and-insert to prevent
    // duplicate pins from concurrent calls (TOCTOU).
    let mut pinned: MaskedGuard<'_, Vec<Arc<Mutex<DynamicLibrary>>>> =
        lock_masked(&GLOBAL_PINNED_LIBRARIES);
    if pinned.iter().any(|p| Arc::ptr_eq(p, lib_arc)) {
        return;
    }

    let lib: spin::MutexGuard<'_, DynamicLibrary> = lib_arc.lock();
    let mut table: MaskedGuard<'_, BTreeMap<String, GlobalSymbol>> =
        lock_masked(&GLOBAL_SYMBOL_TABLE);
    let mut count: usize = 0;

    for (name, addr) in lib.exported_symbols() {
        use ::alloc::collections::btree_map::Entry;
        if let Entry::Vacant(e) = table.entry(String::from(name)) {
            e.insert(GlobalSymbol {
                address: addr,
                in_executable: false,
            });
            count += 1;
        }
    }

    ::syslog::trace!(
        "register_library_in_global_scope(): registered {} symbols from {:?}",
        count,
        lib.name()
    );

    drop(table);
    drop(lib);

    // Pin the library so dlclose() cannot unload it while its symbols
    // are recorded in the global table.
    pinned.push(lib_arc.clone());
}

///
/// # Description
///
/// Pins the loaded libraries that contain some addresses, so that `dlclose()` never unloads them.
/// `pthread_atfork()` pins the libraries that contain the fork handlers before it registers them,
/// because `fork()` calls them for the lifetime of the process. An address in the executable, or in
/// a library that is already pinned, needs no pin.
///
/// # Parameters
///
/// - `addresses`: Addresses to pin, such as those of fork handlers. Zero addresses are skipped.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::OutOfMemory`]: There is not enough memory to pin a library.
///
pub(crate) fn pin_libraries_containing(addresses: &[usize]) -> Result<(), Error> {
    let registry: MaskedGuard<'_, BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>> =
        lock_masked(&DYNAMIC_LIBRARY_REGISTRY);
    for address in addresses.iter().filter(|address| **address != 0) {
        let address: VirtualAddress = VirtualAddress::from_raw_value(*address);
        let Some(library) = registry
            .values()
            .find(|library| library.lock().contains(address))
        else {
            continue;
        };
        if lock_masked(&GLOBAL_PINNED_LIBRARIES)
            .iter()
            .any(|other| Arc::ptr_eq(other, library))
        {
            continue;
        }
        let mut pinned: MaskedGuard<'_, Vec<Arc<Mutex<DynamicLibrary>>>> =
            lock_masked(&ATFORK_PINNED_LIBRARIES);
        if !pinned.iter().any(|other| Arc::ptr_eq(other, library)) {
            if pinned.try_reserve(1).is_err() {
                let reason: &str = "not enough memory to pin a library";
                ::syslog::warn!("pin_libraries_containing(): {reason} (address={address:?})");
                return Err(Error::new(ErrorCode::OutOfMemory, reason));
            }
            pinned.push(library.clone());
        }
    }
    Ok(())
}

/// Runs the `.fini_array` destructors of every shared library that was loaded
/// into the global scope (`RTLD_GLOBAL`) in the reverse of their load order.
///
/// This is the process-exit counterpart of the `.init_array` constructors that
/// [`dlopen`] runs when a library is loaded. The startup `DT_NEEDED` loader
/// ([`dllink_executable`](exe_link::dllink_executable)) loads the executable's
/// dependencies with `RTLD_GLOBAL`, so each one is pinned in
/// [`GLOBAL_PINNED_LIBRARIES`] in load order and its constructors run before
/// `main`. Those pinned libraries are never unloaded by `dlclose` (the extra
/// pin reference keeps their reference count above the unload threshold), so
/// their destructors would otherwise never run. This routine closes that gap
/// by invoking them at process teardown, newest-loaded first — the reverse of
/// construction order, as required by the System V gABI.
///
/// Idempotent: a [`Once`] guard ensures the destructors run at most once even
/// if this is called more than once (e.g. from multiple exit paths).
///
/// # Locking
///
/// The pinned-library list is snapshotted under its lock and the lock is
/// released before any destructor runs, so a destructor may legally re-enter
/// the loader (`dlsym`/`dlopen`/`dlclose`) without self-deadlocking. The
/// snapshot's `Arc`s keep every library — and therefore its mapped segments —
/// alive for the duration of the walk.
pub(super) fn run_global_destructors() {
    GLOBAL_FINI_ONCE.call_once(|| {
        // Snapshot the pinned libraries in reverse load order, then release the
        // lock before invoking any destructor.
        let libraries: Vec<Arc<Mutex<DynamicLibrary>>> = {
            let pinned: MaskedGuard<'_, Vec<Arc<Mutex<DynamicLibrary>>>> =
                lock_masked(&GLOBAL_PINNED_LIBRARIES);
            pinned.iter().rev().cloned().collect()
        };

        for lib_arc in libraries.iter() {
            // Snapshot the destructor descriptor and library name under a short
            // per-library lock, then drop the lock before invoking destructors
            // so a destructor that re-enters the loader cannot deadlock.
            let (descriptor, name): (Option<(usize, usize)>, String) = {
                let lib: MaskedGuard<'_, DynamicLibrary> = lock_masked(&**lib_arc);
                (lib.fini_array_descriptor(), String::from(lib.name()))
            };
            // SAFETY: `descriptor` was produced under the per-library lock for a
            // library still held alive by `libraries`'s `Arc`; pinned libraries
            // are never unloaded, so its segments remain mapped; and no dlfcn
            // locks are held across this call.
            unsafe {
                DynamicLibrary::invoke_fini_array(descriptor, &name);
            }
        }
    });
}

///
/// # Description
///
/// Locks the registry of libraries for a thread that loads or unloads libraries, which holds the
/// registry across kernel calls. Like [`lock_masked()`], it blocks the signals that the calling
/// thread could catch until the registry is unlocked. The calling thread first waits at the fork
/// gate of the loader (see `crate::fork_gate`), so that a fork does not starve behind a thread that
/// loads and unloads libraries back to back. It must therefore hold none of the locks that
/// `fork()` takes.
///
/// # Returns
///
/// A guard of the registry.
///
fn lock_registry_for_update() -> MaskedGuard<'static, BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>>
{
    crate::fork_gate::wait_for_loader();
    lock_masked(&DYNAMIC_LIBRARY_REGISTRY)
}

///
/// # Description
///
/// Takes the locks of the loader before the calling process is duplicated, in their order: the
/// registry of libraries, the libraries pinned in the global scope, the libraries pinned for their
/// fork handlers, the global symbol table, the search paths, and the error that `dlerror()`
/// reports. This is the `prepare` fork handler of the loader. It first completes the initialization
/// of the global symbol table, so that no initialization is in progress when the process is
/// duplicated, records the identifier of the calling thread for [`unlock_in_child()`], and
/// announces itself at the fork gate of the loader, so that it takes the registry ahead of the
/// threads that load and unload libraries.
///
pub(crate) fn lock_for_fork() {
    dlinit();
    let tid: i32 = dlopen::current_tid().unwrap_or(-1);
    crate::fork_gate::announce_to_loader();
    fork_handlers::lock_for_fork(&DYNAMIC_LIBRARY_REGISTRY);
    FORKING_TID.store(tid, Ordering::Relaxed);
    fork_handlers::lock_for_fork(&GLOBAL_PINNED_LIBRARIES);
    fork_handlers::lock_for_fork(&ATFORK_PINNED_LIBRARIES);
    fork_handlers::lock_for_fork(&GLOBAL_SYMBOL_TABLE);
    fork_handlers::lock_for_fork(&LIBRARY_SEARCH_PATHS);
    fork_handlers::lock_for_fork(&dlerror::DL_LAST_ERROR);
}

///
/// # Description
///
/// Releases the locks of the loader that [`lock_for_fork()`] took, in the parent, and withdraws
/// its announcement at the fork gate of the loader. This is the `parent` fork handler of the
/// loader.
///
/// # Safety
///
/// [`lock_for_fork()`] must have taken the locks in the calling process.
///
pub(crate) unsafe fn unlock_in_parent() {
    // SAFETY: the caller guarantees that `lock_for_fork()` took the locks.
    unsafe {
        fork_handlers::unlock_after_fork(&dlerror::DL_LAST_ERROR);
        fork_handlers::unlock_after_fork(&LIBRARY_SEARCH_PATHS);
        fork_handlers::unlock_after_fork(&GLOBAL_SYMBOL_TABLE);
        fork_handlers::unlock_after_fork(&ATFORK_PINNED_LIBRARIES);
        fork_handlers::unlock_after_fork(&GLOBAL_PINNED_LIBRARIES);
        fork_handlers::unlock_after_fork(&DYNAMIC_LIBRARY_REGISTRY);
    }
    crate::fork_gate::withdraw_from_loader();
}

///
/// # Description
///
/// Releases, in the child, the locks of the loader that [`lock_for_fork()`] took in the parent,
/// and the lock of each library, and clears the announcements at the fork gate of the loader. This
/// is the `child` fork handler of the loader. While `fork()` holds the registry, the other threads
/// only read the libraries, so a library that one of them locked is consistent, and the threads do
/// not exist in the child. No thread finishes the constructors that they were running either, so
/// the child fails to open their libraries (see
/// [`InitState::forget_other_threads()`](dynlib::InitState::forget_other_threads)), nor the calls
/// to `dlclose()` that they were running, so the child restores the libraries of these calls as
/// they were before the calls (see [`dlclose::restore_in_child()`]).
///
/// # Safety
///
/// The calling process must be a child, which has a single thread, of a process whose thread that
/// called `fork()` took the locks with [`lock_for_fork()`].
///
pub(crate) unsafe fn unlock_in_child() {
    // SAFETY: the caller guarantees that `lock_for_fork()` took the locks in the parent.
    unsafe {
        fork_handlers::unlock_after_fork(&dlerror::DL_LAST_ERROR);
        fork_handlers::unlock_after_fork(&LIBRARY_SEARCH_PATHS);
        fork_handlers::unlock_after_fork(&GLOBAL_SYMBOL_TABLE);
        fork_handlers::unlock_after_fork(&ATFORK_PINNED_LIBRARIES);
        fork_handlers::unlock_after_fork(&GLOBAL_PINNED_LIBRARIES);
        fork_handlers::unlock_after_fork(&DYNAMIC_LIBRARY_REGISTRY);
    }
    crate::fork_gate::reset_loader();
    let forking_tid: Option<i32> =
        Some(FORKING_TID.load(Ordering::Relaxed)).filter(|tid| *tid >= 0);
    let child_tid: Option<i32> = dlopen::current_tid().ok();
    let registry: MutexGuard<'_, BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>> =
        DYNAMIC_LIBRARY_REGISTRY.lock();
    for library in registry.values() {
        // SAFETY: the threads that held the lock of the library, if any, do not exist in the child.
        unsafe { library.force_unlock() };
        library
            .lock()
            .init_state()
            .forget_other_threads(forking_tid, child_tid);
    }
    dlclose::restore_in_child(&registry, forking_tid, child_tid);
}

//==================================================================================================
// Exports
//==================================================================================================

pub use dladdr::dladdr;
pub use dlclose::dlclose;
pub use dlerror::{
    set_last_error,
    take_last_error,
};
pub use dlopen::dlopen;
pub use dlsym::dlsym;
pub use exe_link::{
    dlfini_executable,
    dllink_executable,
};
