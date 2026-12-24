// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    semaphore::bindings::{
        name_from,
        to_status,
    },
};
use ::core::ffi::VaList;
use ::sys::{
    error::ErrorCode,
    time::SystemTime,
};
use ::sysapi::{
    fcntl::file_creation_flags::O_CREAT,
    ffi::{
        c_char,
        c_int,
        c_long,
        c_uint,
    },
    mqueue::{
        mq_attr,
        mqd_t,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        mode_t,
    },
    time::timespec,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens the message queue `name`, creating it if `oflag` has `O_CREAT`. Names that differ only in
/// their leading slashes name the same queue.
///
/// # Parameters
///
/// - `name`: Name of the queue.
/// - `oflag`: Access mode (`O_RDONLY`, `O_WRONLY`, or `O_RDWR`), optionally with `O_NONBLOCK`,
///   `O_CREAT` to create the queue if it does not exist, and `O_EXCL` with `O_CREAT` to fail if it
///   exists. Other flags are ignored.
/// - `args`: If `oflag` has `O_CREAT`, the permissions (`mode_t`) and the attributes
///   (`struct mq_attr *`) of a queue that is created: its maximum number of messages and their
///   maximum size, or the defaults (10 messages of 8192 bytes) if the attributes are null. Nanvix
///   has a single user, so the permissions are ignored, and so are the attributes if the queue
///   exists.
///
/// # Returns
///
/// Upon successful completion, a descriptor of the queue is returned. Otherwise, `(mqd_t)-1` is
/// returned and `errno` is set to indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers and reads a variadic argument list.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string, and the
/// call passes the permissions and null attributes, or attributes whose `mq_maxmsg` and
/// `mq_msgsize` are initialized, if `oflag` has `O_CREAT`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_open(name: *const c_char, oflag: c_int, args: ...) -> mqd_t {
    let mut ap: VaList<'_> = args;
    let attributes: Option<(c_long, c_long)> = if (oflag & O_CREAT) != 0 {
        let _mode: mode_t = ap.next_arg::<mode_t>();
        let attributes: *const mq_attr = ap.next_arg::<*const mq_attr>();
        // The caller may initialize only the members that the call reads, so read them without
        // forming a reference to the structure.
        (!attributes.is_null()).then(|| ((*attributes).mq_maxmsg, (*attributes).mq_msgsize))
    } else {
        None
    };

    let result: Result<mqd_t, ErrorCode> = name_from(name).and_then(|name| {
        crate::mqueue::mq_open(name, oflag, attributes).map_err(|error| error.code)
    });
    result.unwrap_or_else(|code| {
        ::syslog::warn!("mq_open(): {code:?} (oflag={oflag:#x})");
        *__errno_location() = code.get();
        -1
    })
}

///
/// # Description
///
/// Closes the message queue descriptor `mqdes`.
///
/// # Parameters
///
/// - `mqdes`: Descriptor to close.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub extern "C" fn mq_close(mqdes: mqd_t) -> c_int {
    to_status("mq_close", crate::mqueue::mq_close(mqdes).map_err(|error| error.code))
}

///
/// # Description
///
/// Removes the name of the message queue `name`. The queue is destroyed once no process has it
/// open, and the processes that have it open keep using it until then.
///
/// # Parameters
///
/// - `name`: Name of the queue.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_unlink(name: *const c_char) -> c_int {
    let result: Result<(), ErrorCode> =
        name_from(name).and_then(|name| crate::mqueue::mq_unlink(name).map_err(|error| error.code));
    to_status("mq_unlink", result)
}

///
/// # Description
///
/// Sends the message of `msg_len` bytes at `msg_ptr` with priority `msg_prio` on the message queue
/// of `mqdes`, after the messages of the same or a higher priority. If the queue is full, the call
/// fails if the description of `mqdes` has `O_NONBLOCK`, and waits for room otherwise. This is a
/// cancellation point.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `msg_ptr`: Message to send.
/// - `msg_len`: Length of the message, in bytes.
/// - `msg_prio`: Priority of the message, below `MQ_PRIO_MAX`.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `msg_ptr` points to `msg_len` readable bytes, which may be
/// uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_send(
    mqdes: mqd_t,
    msg_ptr: *const c_char,
    msg_len: c_size_t,
    msg_prio: c_uint,
) -> c_int {
    crate::pthread::testcancel();
    to_status("mq_send", send(mqdes, msg_ptr, msg_len, msg_prio, None))
}

///
/// # Description
///
/// Sends a message like `mq_send()`, but fails if the queue has no room for it before the
/// real-time clock reaches `abstime`. This is a cancellation point.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `msg_ptr`: Message to send.
/// - `msg_len`: Length of the message, in bytes.
/// - `msg_prio`: Priority of the message, below `MQ_PRIO_MAX`.
/// - `abstime`: Absolute time at which the call times out.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error, which is `ETIMEDOUT` if the call timed out.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers.
///
/// It is safe to call this function if `msg_ptr` points to `msg_len` readable bytes, which may be
/// uninitialized, and `abstime` points to a valid `timespec` structure.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_timedsend(
    mqdes: mqd_t,
    msg_ptr: *const c_char,
    msg_len: c_size_t,
    msg_prio: c_uint,
    abstime: *const timespec,
) -> c_int {
    crate::pthread::testcancel();
    let result: Result<(), ErrorCode> = deadline_from(abstime)
        .and_then(|deadline| send(mqdes, msg_ptr, msg_len, msg_prio, Some(deadline)));
    to_status("mq_timedsend", result)
}

///
/// # Description
///
/// Receives the oldest message of the highest priority of the message queue of `mqdes` into the
/// buffer of `msg_len` bytes at `msg_ptr`, and stores its priority at `msg_prio`, if it is not
/// null. If the queue is empty, the call fails if the description of `mqdes` has `O_NONBLOCK`, and
/// waits for a message otherwise. This is a cancellation point.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `msg_ptr`: Buffer for the message, of at least the maximum message size of the queue.
/// - `msg_len`: Length of the buffer, in bytes.
/// - `msg_prio`: Storage for the priority of the message, or null.
///
/// # Returns
///
/// Upon successful completion, the length of the message is returned. Otherwise, `-1` is returned
/// and `errno` is set to indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers.
///
/// It is safe to call this function if `msg_ptr` points to `msg_len` writable bytes, and
/// `msg_prio` is null or points to a writable `unsigned int`, which may all be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_receive(
    mqdes: mqd_t,
    msg_ptr: *mut c_char,
    msg_len: c_size_t,
    msg_prio: *mut c_uint,
) -> c_ssize_t {
    crate::pthread::testcancel();
    to_length("mq_receive", receive(mqdes, msg_ptr, msg_len, msg_prio, None))
}

///
/// # Description
///
/// Receives a message like `mq_receive()`, but fails if the queue has no message before the
/// real-time clock reaches `abstime`. This is a cancellation point.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `msg_ptr`: Buffer for the message, of at least the maximum message size of the queue.
/// - `msg_len`: Length of the buffer, in bytes.
/// - `msg_prio`: Storage for the priority of the message, or null.
/// - `abstime`: Absolute time at which the call times out.
///
/// # Returns
///
/// Upon successful completion, the length of the message is returned. Otherwise, `-1` is returned
/// and `errno` is set to indicate the error, which is `ETIMEDOUT` if the call timed out.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers.
///
/// It is safe to call this function if `abstime` points to a valid `timespec` structure,
/// `msg_ptr` points to `msg_len` writable bytes, and `msg_prio` is null or points to a writable
/// `unsigned int`, which may all be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_timedreceive(
    mqdes: mqd_t,
    msg_ptr: *mut c_char,
    msg_len: c_size_t,
    msg_prio: *mut c_uint,
    abstime: *const timespec,
) -> c_ssize_t {
    crate::pthread::testcancel();
    let result: Result<c_ssize_t, ErrorCode> = deadline_from(abstime)
        .and_then(|deadline| receive(mqdes, msg_ptr, msg_len, msg_prio, Some(deadline)));
    to_length("mq_timedreceive", result)
}

///
/// # Description
///
/// Stores the attributes of the message queue of `mqdes` at `mqstat`: the flags of the description
/// of `mqdes` (`O_NONBLOCK` or zero), the maximum number of messages, the maximum message size, and
/// the number of messages in the queue.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `mqstat`: Storage for the attributes.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `mqstat` points to a writable `mq_attr` structure, which may
/// be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_getattr(mqdes: mqd_t, mqstat: *mut mq_attr) -> c_int {
    let result: Result<(), ErrorCode> = if mqstat.is_null() {
        Err(ErrorCode::InvalidArgument)
    } else {
        // The storage may be uninitialized, so it is written without forming a reference to it.
        crate::mqueue::mq_attributes(mqdes, None)
            .map(|attributes| mqstat.write(attributes))
            .map_err(|error| error.code)
    };
    to_status("mq_getattr", result)
}

///
/// # Description
///
/// Sets the `O_NONBLOCK` flag of the description of `mqdes` to the one in the flags of `mqstat`,
/// and stores the attributes before the call at `omqstat`, if it is not null. The other flags and
/// attributes are ignored.
///
/// # Parameters
///
/// - `mqdes`: Descriptor of the queue.
/// - `mqstat`: New attributes.
/// - `omqstat`: Storage for the attributes before the call, or null.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers.
///
/// It is safe to call this function if `mqstat` points to an `mq_attr` structure whose `mq_flags`
/// is initialized, and `omqstat` is null or points to a writable one, which may be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn mq_setattr(
    mqdes: mqd_t,
    mqstat: *const mq_attr,
    omqstat: *mut mq_attr,
) -> c_int {
    let result: Result<(), ErrorCode> = if mqstat.is_null() {
        Err(ErrorCode::InvalidArgument)
    } else {
        // The caller may initialize only the flags of `mqstat`, and the storage at `omqstat` may be
        // uninitialized, so neither is accessed through a reference.
        crate::mqueue::mq_attributes(mqdes, Some((*mqstat).mq_flags))
            .map(|attributes| {
                if !omqstat.is_null() {
                    omqstat.write(attributes);
                }
            })
            .map_err(|error| error.code)
    };
    to_status("mq_setattr", result)
}

/// Sends the message of `msg_len` bytes at `msg_ptr` on behalf of `mq_send()` and `mq_timedsend()`.
/// A cancellation request that ends the wait for room is acted upon.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` readable bytes, which may be uninitialized.
unsafe fn send(
    mqdes: mqd_t,
    msg_ptr: *const c_char,
    msg_len: c_size_t,
    msg_prio: c_uint,
    deadline: Option<SystemTime>,
) -> Result<(), ErrorCode> {
    if msg_len != 0 && msg_ptr.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // The message may hold uninitialized bytes, such as the padding of a structure, so it is passed
    // on as a raw pointer rather than as a slice.
    crate::pthread::testcancel_if_interrupted(crate::mqueue::mq_send_raw(
        mqdes,
        msg_ptr.cast::<u8>(),
        msg_len as usize,
        msg_prio,
        deadline,
    ))
    .map_err(|error| error.code)
}

/// Receives a message into the buffer of `msg_len` bytes at `msg_ptr` on behalf of `mq_receive()`
/// and `mq_timedreceive()`. A cancellation request that ends the wait for a message is acted upon.
///
/// # Safety
///
/// `msg_ptr` must point to `msg_len` writable bytes, and `msg_prio` must be null or point to a
/// writable `unsigned int`, which may all be uninitialized.
unsafe fn receive(
    mqdes: mqd_t,
    msg_ptr: *mut c_char,
    msg_len: c_size_t,
    msg_prio: *mut c_uint,
    deadline: Option<SystemTime>,
) -> Result<c_ssize_t, ErrorCode> {
    if msg_len != 0 && msg_ptr.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    // The buffer and the priority may be uninitialized, so the buffer is passed on as a raw pointer
    // rather than as a slice, and the priority is written without forming a reference to it.
    let (length, priority): (usize, c_uint) = crate::pthread::testcancel_if_interrupted(
        crate::mqueue::mq_receive_raw(mqdes, msg_ptr.cast::<u8>(), msg_len as usize, deadline),
    )
    .map_err(|error| error.code)?;
    if !msg_prio.is_null() {
        msg_prio.write(priority);
    }
    c_ssize_t::try_from(length).map_err(|_| ErrorCode::ValueOverflow)
}

/// Converts the absolute time `abstime` of the real-time clock into a deadline. A time before the
/// epoch has passed already, so it becomes the epoch once its nanoseconds are checked.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `abstime` is null, or its nanoseconds are out of range.
///
/// # Safety
///
/// `abstime` must be null or point to a valid `timespec` structure.
unsafe fn deadline_from(abstime: *const timespec) -> Result<SystemTime, ErrorCode> {
    if abstime.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    let nanoseconds: u32 = u32::try_from((*abstime).tv_nsec)
        .ok()
        .and_then(|nanoseconds| SystemTime::new(0, nanoseconds))
        .ok_or(ErrorCode::InvalidArgument)?
        .nanoseconds();
    Ok(u64::try_from((*abstime).tv_sec)
        .ok()
        .and_then(|seconds| SystemTime::new(seconds, nanoseconds))
        .unwrap_or(SystemTime::EPOCH))
}

/// Converts the result of `function`, a message length, into its C return value, and sets `errno`
/// on failure.
fn to_length(function: &str, result: Result<c_ssize_t, ErrorCode>) -> c_ssize_t {
    result.unwrap_or_else(|code| {
        ::syslog::warn!("{function}(): {code:?}");
        // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the caller.
        unsafe { *__errno_location() = code.get() };
        -1
    })
}
