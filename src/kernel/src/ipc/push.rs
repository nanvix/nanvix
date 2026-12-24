// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(feature = "stdio")]
use crate::hal::mem::VirtualAddress;
use crate::pm::{
    ProcessManager,
    SleepError,
};
#[cfg(feature = "stdio")]
use ::sys::ipc::{
    GuestSgBulkKind,
    GuestSgSegment,
    SG_BULK_MAX_BYTES,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::PushArgs,
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
    time::SystemTime,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Pushes data to a destination process using rendezvous synchronization.
///
/// When the destination is the host I/O backend, data is transferred via the vmbus scatter/gather
/// data chunk transfer path.
///
/// # Parameters
///
/// - `caller_pid`: Identifier of the calling process.
/// - `caller_tid`: Identifier of the calling thread.
/// - `args_ptr`: User-space pointer to the [`PushArgs`] descriptor.
/// - `deadline`: On entry, the deadline of the interrupted push that this call restarts, if any,
///   which a finite timeout keeps instead of resolving again. On return, the deadline that bounds
///   the push, if any, which a restart of the push keeps.
///
/// # Returns
///
/// On successful completion, this function returns `()` after delivering the payload to the
/// destination.  On failure, an error code is returned instead.
///
pub fn push(
    caller_pid: ProcessIdentifier,
    caller_tid: ThreadIdentifier,
    args_ptr: u32,
    deadline: &mut Option<SystemTime>,
) -> Result<(), SleepError> {
    // Copy the argument descriptor from user space into kernel space.
    let mut args: PushArgs = PushArgs::zeroed();
    {
        // SAFETY: the process manager is initialized and access is synchronized.
        let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
        crate::pm::copy_from_user(pm, caller_pid, &mut args, args_ptr as *const PushArgs)
            .map_err(SleepError::Generic)?;
    }

    let destination_pid: ProcessIdentifier = args.dst_pid;
    let destination_tid: ThreadIdentifier = args.dst_tid;
    let buffer_raw: usize = args.buffer as usize;
    let transfer_len: usize = args.len as usize;
    let tag: u32 = args.tag;
    let deferred: bool = args.is_deferred().map_err(SleepError::Generic)?;
    let cancel_deferred: bool = args.cancels_deferred().map_err(SleepError::Generic)?;
    let signal_mask_restore: Option<::sys::pm::SigSet> = args
        .signal_mask_restore
        .mask()
        .map_err(SleepError::Generic)?;

    // Validate the destination identifiers copied from user space. The by-pointer ABI lets a caller
    // place an arbitrary raw value in the descriptor, so reject the negative/sentinel identifiers
    // that the previous register-based ABI rejected while converting an unsigned register value into
    // an identifier. Converting the identifier back to a `u32` fails for exactly those negative
    // values, so invalid identifiers keep failing early and predictably with `InvalidArgument`.
    u32::try_from(destination_pid).map_err(|error| {
        let reason: &str = "invalid destination process identifier";
        error!(
            "{reason} (caller_pid={caller_pid:?}, caller_tid={caller_tid:?}, \
             destination_pid={destination_pid:?}, error={error:?})"
        );
        SleepError::Generic(error)
    })?;
    u32::try_from(destination_tid).map_err(|error| {
        let reason: &str = "invalid destination thread identifier";
        error!(
            "{reason} (caller_pid={caller_pid:?}, caller_tid={caller_tid:?}, \
             destination_tid={destination_tid:?}, error={error:?})"
        );
        SleepError::Generic(error)
    })?;

    let timeout: super::rendezvous::RendezvousTimeout =
        super::rendezvous::RendezvousTimeout::resolve(args.timeout, *deadline)
            .map_err(SleepError::Generic)?;
    *deadline = timeout.restart_deadline();
    if (deferred || cancel_deferred)
        && (transfer_len != 0
            || signal_mask_restore.is_some()
            || !matches!(timeout, super::rendezvous::RendezvousTimeout::Infinite))
    {
        let reason: &str = "deferred pushes must be zero-length and unbounded";
        return Err(SleepError::Generic(Error::new(ErrorCode::InvalidArgument, reason)));
    }
    if (deferred || cancel_deferred) && caller_pid != ProcessIdentifier::VFSD {
        let reason: &str = "deferred push actions are reserved for vfsd";
        return Err(SleepError::Generic(Error::new(ErrorCode::PermissionDenied, reason)));
    }
    if cancel_deferred {
        return super::rendezvous::cancel_deferred_push(
            caller_pid,
            caller_tid,
            destination_tid,
            tag,
        )
        .map_err(SleepError::Generic);
    }
    if deferred {
        // SAFETY: IPC runs after the process manager is initialized. Kernel calls execute with
        // interrupts disabled on one core, so the destination cannot exit between this check and
        // registration in the rendezvous list.
        unsafe { ProcessManager::get_mut() }
            .ensure_live_thread(destination_tid)
            .map_err(SleepError::Generic)?;
    }

    trace!(
        "tid={:?}, pid={:?}, dst_tid={:?}, dst_pid={:?}, buffer={:#x}, len={}",
        caller_tid,
        caller_pid,
        destination_tid,
        destination_pid,
        buffer_raw,
        transfer_len
    );

    // When the destination is the host I/O backend, use the vmbus for data chunk transfer instead
    // of the rendezvous cross-process copy. The user buffer virtual address is translated to a
    // guest physical address so the VMM can directly read the data without an intermediate kernel
    // buffer copy.
    #[cfg(feature = "stdio")]
    if destination_pid == ProcessIdentifier::KERNEL {
        if transfer_len == 0 || transfer_len > SG_BULK_MAX_BYTES {
            let reason: &str = "invalid scatter/gather bulk push length";
            error!(
                "{reason} (caller_pid={caller_pid:?}, caller_tid={caller_tid:?}, \
                 buffer={buffer_raw:#x}, len={transfer_len})"
            );
            return Err(SleepError::Generic(Error::new(ErrorCode::InvalidArgument, reason)));
        }

        trace!(
            "push(): data chunk transfer via vmbus (caller_pid={caller_pid:?}, \
             caller_tid={caller_tid:?}, len={transfer_len})"
        );

        // SAFETY: IPC runs after the process manager is initialized, and kernel calls run with
        // interrupts disabled on a single core, so access to the process manager is exclusive.
        let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };

        // The VMM reads the buffer through its guest physical frames, so the pages of the buffer
        // that lie on a stack, and that its thread never touched, must be mapped first.
        pm.prepare_user_region_for_read(
            caller_pid,
            VirtualAddress::from_raw_value(buffer_raw),
            transfer_len,
        )
        .map_err(SleepError::Generic)?;

        let segments: ::alloc::vec::Vec<GuestSgSegment> = super::sg::build_user_segments(
            pm,
            caller_pid,
            VirtualAddress::from_raw_value(buffer_raw),
            transfer_len,
        )
        .map_err(SleepError::Generic)?;

        return crate::stdio::write_bulk(
            (caller_pid, caller_tid),
            (destination_pid, destination_tid),
            GuestSgBulkKind::Push,
            &segments,
            args.len,
            tag,
        )
        .map(|_| ())
        .map_err(SleepError::Generic);
    }

    super::rendezvous::do_push(
        caller_pid,
        caller_tid,
        destination_pid,
        destination_tid,
        buffer_raw,
        transfer_len,
        super::rendezvous::RendezvousOptions::new(tag, timeout, signal_mask_restore, deferred),
    )
}
