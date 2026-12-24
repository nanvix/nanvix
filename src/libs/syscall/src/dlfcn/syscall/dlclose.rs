// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//===================================================================================================

use super::dynlib::DlHandle;
use crate::{
    dlfcn::syscall::dynlib::DynamicLibrary,
    fork_handlers::{
        lock_masked,
        MaskedGuard,
    },
    rpc::SignalMaskGuard,
};
use ::alloc::{
    collections::{
        btree_map::BTreeMap,
        btree_set::BTreeSet,
    },
    string::String,
    sync::Arc,
    vec::Vec,
};
use ::core::sync::atomic::{
    AtomicUsize,
    Ordering,
};
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sys::error::{
    Error,
    ErrorCode,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Unloading in progress: a call to `dlclose()` between its first phase, which decrements the open
/// count of the library that it closes and takes a reference to each library that it unloads, and
/// its third phase, which releases these references.
///
struct Unloading {
    /// Identifier of the call, unique among the unloadings in progress.
    id: usize,
    /// Identifier of the thread that runs the call.
    tid: i32,
    /// Library that the call closes.
    root: DlHandle,
    /// Libraries that the call unloads, to each of which it holds a reference.
    libraries: Vec<DlHandle>,
}

//==================================================================================================
// Global Variables
//==================================================================================================

/// Unloadings in progress. A thread changes them only while it holds the registry of libraries,
/// which `fork()` takes, so the child of `fork()` finds in them the unloadings that the threads of
/// the parent were running when the process was duplicated (see [`restore_in_child()`]).
static UNLOADINGS: Mutex<Vec<Unloading>> = Mutex::new(Vec::new());

/// Source of the identifiers of the unloadings.
static NEXT_UNLOADING: AtomicUsize = AtomicUsize::new(0);

//==================================================================================================
// dclose()
//==================================================================================================

/// Closes a dynamic library file.
///
/// The child of a `fork()` that another thread runs while this call unloads libraries gets them as
/// they were before the call, loaded and open (see [`restore_in_child()`]): a matching `dlclose()`
/// in the child unloads them, and runs their destructors, including those that this call already
/// ran in the parent.
pub fn dlclose(handle: &DlHandle) -> Result<(), Error> {
    ::syslog::trace!("dlclose(): handle={:?}", handle);

    let id: usize = NEXT_UNLOADING.fetch_add(1, Ordering::Relaxed);

    // Phase 1: determine, WITHOUT mutating the registry, the set of libraries
    // that become unreferenced when `handle` is closed, ordered dependents-
    // first (the reverse of constructor order). Entries are left in the
    // registry and their dependency edges left intact: while the `.fini_array`
    // destructors run below (phase 2), the libraries therefore stay
    // discoverable -- a re-entrant `dlopen` of one of them returns the existing
    // entry instead of mapping a second copy, and `dlsym(handle, ...)` keeps
    // resolving symbols across the still-connected dependency graph. The
    // registry removal is deferred to phase 3, after every destructor has run.
    let fini_order: Vec<Arc<Mutex<DynamicLibrary>>> = {
        let registry: MaskedGuard<'_, BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>> =
            super::lock_registry_for_update();

        // Identify the calling thread, which the child of a fork() needs to tell its unloadings
        // apart from those of the other threads (see `restore_in_child()`), before changing
        // anything. The registry blocks the signals that the thread could catch, so no handler
        // forks between this lookup and the record of the unloading below: the child would
        // otherwise record it under the identifier that the thread has in the parent.
        let tid: i32 = super::dlopen::current_tid().map_err(|error| {
            ::syslog::warn!("dlclose(): failed to identify the calling thread (error={error:?})");
            error
        })?;

        // Check if the dynamic library file is open.
        let root: &Arc<Mutex<DynamicLibrary>> = match registry.get(handle) {
            Some(root) => root,
            None => {
                let reason: &str = "dynamic library file not open";
                ::syslog::warn!("dlclose(): {}", reason);
                return Err(Error::new(ErrorCode::BadFile, reason));
            },
        };

        // Balance this handle's `dlopen()`. Per POSIX the library only becomes a
        // candidate for unloading once every direct `dlopen()` has been matched
        // by a `dlclose()`; while any handle is still live, keep it loaded. This
        // also covers cache-hit opens that share a handle, which do not each hold
        // their own `Arc`.
        if root.lock().decrement_open_count() > 0 {
            return Ok(());
        }

        // The closing library can only be unloaded if the registry holds the
        // last reference to it. A higher count means another loaded library
        // still depends on it, or it is pinned in the global scope
        // (`RTLD_GLOBAL`): there is nothing to unload yet.
        if Arc::strong_count(root) != 1 {
            return Ok(());
        }

        // Reference-count peel over the dependency graph. `remaining[h]` is the
        // number of references to `h` that will survive once every library
        // already placed in the unload set is torn down; a library joins the
        // set when that count falls to just the registry's own reference (`1`).
        // Neither the registry nor any dependency edge is mutated here, and the
        // owning `Arc`s are cloned only afterwards, below. A live
        // `Arc::strong_count` may still change concurrently (e.g. another
        // thread completing a dlopen/dlclose), so this peel only computes a
        // candidate unload set; phase 3 re-checks ownership before removing any
        // entry.
        let mut remaining: BTreeMap<DlHandle, usize> = BTreeMap::new();
        let mut visited: BTreeSet<DlHandle> = BTreeSet::new();
        let mut order: Vec<DlHandle> = Vec::new();
        let mut stack: Vec<DlHandle> = Vec::new();

        visited.insert(*handle);
        order.push(*handle);
        stack.push(*handle);

        while let Some(parent) = stack.pop() {
            // Snapshot the parent's bound dependency handles under a short lock.
            let dependencies: Vec<DlHandle> = match registry.get(&parent) {
                Some(dlfile) => dlfile.lock().dependency_handles(),
                None => continue,
            };

            for dependency in dependencies {
                // Seed `remaining` from the dependency's live reference count
                // the first time it is reached, then release the edge that
                // `parent` -- now in the unload set -- holds on it.
                let count: &mut usize = remaining.entry(dependency).or_insert_with(|| {
                    registry
                        .get(&dependency)
                        .map(Arc::strong_count)
                        .unwrap_or(1)
                });
                *count = count.saturating_sub(1);

                // Once only the registry still references the dependency, it too
                // becomes part of the unload set. A dependency shared with a
                // library outside the set (or pinned in the global scope) never
                // reaches `1` and is correctly left loaded. A dependency that is
                // ALSO held open by a direct `dlopen()` (its `open_count` is
                // non-zero) is likewise left loaded even once its edges are gone.
                if *count == 1
                    && registry
                        .get(&dependency)
                        .map(|dep| dep.lock().open_count())
                        .unwrap_or(0)
                        == 0
                    && visited.insert(dependency)
                {
                    order.push(dependency);
                    stack.push(dependency);
                }
            }
        }

        // Collect owning references in dependents-first order. Cloning here
        // (after the peel) keeps every library alive across the destructor
        // phase and, crucially, bumps each `strong_count` above `1`, so a
        // destructor that re-enters `dlclose` for one of these handles sees it
        // as still referenced and does not unload it a second time.
        let fini_order: Vec<Arc<Mutex<DynamicLibrary>>> = order
            .iter()
            .filter_map(|handle| registry.get(handle).cloned())
            .collect();

        // Record the unloading, so that the child of a fork() that duplicates the process before
        // phase 3, in which this thread does not run, restores these libraries as they were
        // before this call (see `restore_in_child()`).
        let libraries: Vec<DlHandle> = fini_order
            .iter()
            .map(|dlfile| dlfile.lock().handle())
            .collect();
        UNLOADINGS.lock().push(Unloading {
            id,
            tid,
            root: *handle,
            libraries,
        });

        fini_order
    };

    // Phase 2: the registry lock is released. Run `.fini_array` destructors in
    // dependents-first order with no dlfcn locks held, so a destructor may
    // legally call back into `dlsym`/`dlopen`/`dlclose`.
    for dlfile in fini_order.iter() {
        // Snapshot the destructor descriptor and name under a short per-library
        // lock, then drop the lock before invoking destructors. Holding the
        // per-library lock during destructor execution would deadlock any
        // destructor that re-enters the same library's libposix/alloc paths, or
        // that calls `dlsym(self_handle, ...)`.
        let (descriptor, name): (Option<(usize, usize)>, String) = {
            let lib: MaskedGuard<'_, DynamicLibrary> = lock_masked(&**dlfile);
            (lib.fini_array_descriptor(), String::from(lib.name()))
        };
        // SAFETY: `descriptor` was produced under the per-library lock for a
        // library still held alive by `fini_order`'s `Arc`; its segments stay
        // mapped until `fini_order` is dropped below; and no dlfcn locks are
        // held across this call, so a destructor may re-enter the loader
        // without deadlocking.
        unsafe {
            DynamicLibrary::invoke_fini_array(descriptor, &name);
        }
    }

    // Phase 3: every destructor has run. Re-acquire the registry lock and remove
    // the unloaded libraries that are still owned only by the registry and this
    // `fini_order` snapshot, detaching their dependency edges so the owning
    // `Arc`s are released. A destructor may have re-entered `dlopen` and added a
    // new real reference to one of these libraries (for example by loading a new
    // dependent or promoting it to `RTLD_GLOBAL`); such libraries must remain in
    // the registry with their dependency edges intact. Detaching a shared
    // dependency's edge that is kept alive by a library OUTSIDE the unload set
    // correctly decrements that dependency's reference count without unloading
    // it. The actual unmap happens when the removed libraries are dropped below,
    // with the registry lock NOT held (segment teardown issues kernel calls).
    //
    // The record of the unloading, and the references to the libraries that stay
    // loaded, are released with the registry lock held, so that the child of a
    // fork() finds either both or neither (see `restore_in_child()`).
    //
    // The range of each removed library is first recorded as in flight, with the
    // registry lock held, so that the child of a fork() that duplicates the process
    // before the range is released finds the library either loaded or in flight,
    // and unmaps and releases it. The signals that the thread could catch stay
    // blocked until the libraries are dropped, as in munmap(): a handler that forked
    // meanwhile would have the child both finish the unloading and resume it. This
    // also keeps the memory of the libraries from being freed with signals unblocked.
    let signal_mask: Option<SignalMaskGuard> = match SignalMaskGuard::block_all() {
        Ok(signal_mask) => Some(signal_mask),
        Err(_error) => {
            ::syslog::warn!("dlclose(): failed to block signals (error={_error:?})");
            None
        },
    };
    let unloaded: Vec<Arc<Mutex<DynamicLibrary>>> = {
        let mut registry: MaskedGuard<'_, BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>> =
            super::lock_registry_for_update();
        UNLOADINGS.lock().retain(|unloading| unloading.id != id);
        let mut unloaded: Vec<Arc<Mutex<DynamicLibrary>>> = Vec::new();
        for dlfile in fini_order {
            let handle: DlHandle = dlfile.lock().handle();
            if !registry.contains_key(&handle) {
                continue;
            }

            // A destructor (phase 2) may have re-opened this library through a
            // cache-hit `dlopen()`, which bumps its direct open count without
            // adding a lasting `Arc`. Honor that open like the entry guard does
            // and leave the library loaded.
            if dlfile.lock().open_count() > 0 {
                ::syslog::debug!(
                    "dlclose(): keeping re-opened library loaded (handle={:?})",
                    handle
                );
                continue;
            }

            let strong_count: usize = Arc::strong_count(&dlfile);
            if strong_count != 2 {
                ::syslog::debug!(
                    "dlclose(): keeping library loaded (handle={:?}, references={:?})",
                    handle,
                    strong_count
                );
                continue;
            }

            if registry.remove(&handle).is_some() {
                ::syslog::debug!(
                    "dlclose(): unloading library (handle={:?}, registry.len={:?})",
                    handle,
                    registry.len()
                );
                {
                    let mut library: MutexGuard<'_, DynamicLibrary> = dlfile.lock();
                    library.take_dependencies();
                    library.prepare_unload(signal_mask.is_some());
                }
                unloaded.push(dlfile);
            }
        }
        unloaded
    };

    // Drop the libraries now that all destructors have run and they have been
    // removed from the registry, unmapping their segments and releasing their
    // address ranges. The registry lock is not held here.
    drop(unloaded);
    drop(signal_mask);

    Ok(())
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Restores, in the child of `fork()`, the libraries that the other threads of the parent were
/// unloading to their state before their calls to `dlclose()`, as these threads do not exist in the
/// child to finish them: each library stays loaded, the open count of the library that a call
/// closes is incremented back, and the reference that the call holds to each library is released.
/// A matching `dlclose()` in the child thus unloads the libraries, and runs their destructors, even
/// those that already ran in the parent, as when a process forks while another thread runs any
/// other code. The unloadings of the thread that forked go on in the child, under the identifier
/// that the thread has there. If the thread that forked was not identified, the unloadings are left
/// as they are, and their libraries stay loaded in the child.
///
/// # Parameters
///
/// - `registry`: Registry of libraries of the child.
/// - `forking_tid`: Identifier of the thread that forked, in the parent.
/// - `child_tid`: Identifier of the same thread, in the child.
///
pub(super) fn restore_in_child(
    registry: &BTreeMap<DlHandle, Arc<Mutex<DynamicLibrary>>>,
    forking_tid: Option<i32>,
    child_tid: Option<i32>,
) {
    let (Some(forking_tid), Some(child_tid)) = (forking_tid, child_tid) else {
        return;
    };
    UNLOADINGS.lock().retain_mut(|unloading| {
        if unloading.tid == forking_tid {
            ::syslog::debug!(
                "restore_in_child(): keeping an unloading of the thread that forked (id={})",
                unloading.id
            );
            unloading.tid = child_tid;
            return true;
        }
        ::syslog::debug!(
            "restore_in_child(): restoring an unloading of another thread (id={}, tid={})",
            unloading.id,
            unloading.tid
        );
        // The libraries of an unloading in progress are loaded, as no other call unloads them
        // while it holds a reference to each of them.
        for handle in unloading.libraries.iter() {
            if let Some(library) = registry.get(handle) {
                let reference: *const Mutex<DynamicLibrary> = Arc::into_raw(Arc::clone(library));
                // SAFETY: `reference` comes from `Arc::into_raw()`, and the library has at least
                // three strong references: the registry's, the clone, and the one of the unloading,
                // which nothing in the child releases. Releasing the latter two keeps the
                // registry's, so the library stays alive.
                unsafe {
                    Arc::decrement_strong_count(reference);
                    Arc::decrement_strong_count(reference);
                }
            }
        }
        if let Some(root) = registry.get(&unloading.root) {
            root.lock().increment_open_count();
        }
        false
    });
}
