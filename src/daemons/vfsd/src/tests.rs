// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Test Doubles
//==================================================================================================

/// Serializes the tests that drive the VFS library, which share the process that it serves and the
/// tables of the daemon.
pub(crate) static VFS_SERIAL: ::spin::Mutex<()> = ::spin::Mutex::new(());

/// Stands in for the POSIX threads of the guest, which the host that runs the unit tests lacks.
/// Only the HostFS read-retry scheduler uses them, and the unit tests never reach it.
pub(crate) mod pthread {
    use ::sys::{
        error::Error,
        time::SystemTime,
    };
    use ::sysapi::sys_types::{
        pthread_cond_t,
        pthread_mutex_t,
        pthread_t,
    };

    const NO_GUEST_THREADS: &str = "unit tests run on the host, which lacks guest threads";

    pub(crate) fn pthread_create(
        _func: extern "C" fn(usize) -> usize,
        _arg: usize,
        _stack_size: usize,
    ) -> Result<pthread_t, Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }

    pub(crate) fn pthread_join(_thread: pthread_t) -> Result<usize, Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }

    pub(crate) fn pthread_mutex_lock(_mutex: &mut pthread_mutex_t) -> Result<(), Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }

    pub(crate) fn pthread_mutex_unlock(_mutex: &mut pthread_mutex_t) -> Result<(), Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }

    pub(crate) fn pthread_cond_signal(_cond: &pthread_cond_t) -> Result<(), Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }

    pub(crate) fn pthread_cond_timedwait(
        _cond: &pthread_cond_t,
        _mutex: &pthread_mutex_t,
        _timeout: Option<SystemTime>,
    ) -> Result<(), Error> {
        unimplemented!("{NO_GUEST_THREADS}")
    }
}
