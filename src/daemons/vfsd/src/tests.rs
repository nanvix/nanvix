// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Test Doubles
//==================================================================================================

/// Serializes the tests that drive the VFS library, which share the process that it serves and the
/// tables of the daemon.
pub(crate) static VFS_SERIAL: ::spin::Mutex<()> = ::spin::Mutex::new(());

/// Stands in for the kernel calls with which vfsd moves the data of pipes and answers requests,
/// which fault on the host. The state belongs to the test that holds [`VFS_SERIAL`].
pub(crate) mod kcall {
    use ::alloc::{
        collections::BTreeMap,
        vec::Vec,
    };
    use ::spin::Mutex;
    use ::sys::{
        ipc::Message,
        pm::ThreadIdentifier,
    };

    /// Messages that vfsd sent, each with the data that it pushed to the same thread before.
    pub(crate) static SENT: Mutex<Vec<(Message, Option<Vec<u8>>)>> = Mutex::new(Vec::new());

    /// Data that vfsd pushed to the threads to which it sent no message since.
    pub(crate) static PUSHED: Mutex<BTreeMap<ThreadIdentifier, Vec<u8>>> =
        Mutex::new(BTreeMap::new());

    /// Data that vfsd pulls from the thread that it serves.
    pub(crate) static PAYLOAD: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    /// Thread that is not in its pull, as while it runs a signal handler.
    pub(crate) static UNREADY: Mutex<Option<ThreadIdentifier>> = Mutex::new(None);

    pub(crate) mod ipc {
        use super::*;
        use ::core::time::Duration;
        use ::sys::{
            error::Error,
            ipc::RequestIdentifier,
            pm::ProcessIdentifier,
        };

        pub(crate) fn __kcall_send(message: &Message) -> Result<(), Error> {
            let data: Option<Vec<u8>> = PUSHED.lock().remove(&{ message.destination }.tid);
            SENT.lock().push((message.clone(), data));
            Ok(())
        }

        pub(crate) fn __kcall_push_tagged_timed(
            _pid: ProcessIdentifier,
            tid: ThreadIdentifier,
            buffer: &[u8],
            _tag: RequestIdentifier,
            _timeout: Option<Duration>,
        ) -> Result<(), Error> {
            assert_ne!(*UNREADY.lock(), Some(tid), "only a deferred push may wait for the thread");
            assert_eq!(PUSHED.lock().insert(tid, buffer.to_vec()), None, "a request takes a push");
            Ok(())
        }

        pub(crate) fn __kcall_push_tagged_deferred(
            _pid: ProcessIdentifier,
            tid: ThreadIdentifier,
            _tag: RequestIdentifier,
        ) -> Result<(), Error> {
            assert_eq!(PUSHED.lock().insert(tid, Vec::new()), None, "a request takes a push");
            Ok(())
        }

        pub(crate) fn __kcall_pull_tagged_timed(
            _pid: ProcessIdentifier,
            _tid: ThreadIdentifier,
            buffer: &mut [u8],
            _tag: RequestIdentifier,
            _timeout: Option<Duration>,
        ) -> Result<usize, Error> {
            let payload: Vec<u8> = PAYLOAD.lock().clone();
            buffer[..payload.len()].copy_from_slice(&payload);
            Ok(payload.len())
        }
    }
}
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
