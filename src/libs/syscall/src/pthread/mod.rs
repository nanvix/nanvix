// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

cfg_if::cfg_if! {
    if #[cfg(feature = "syscall")] {
        mod syscall;
        pub use syscall::Pointer;
        pub use syscall::act_if_asynchronous;
        pub use syscall::pthread_attr_destroy;
        pub use syscall::pthread_attr_init;
        pub use syscall::pthread_cancel;
        pub use syscall::pthread_cleanup_pop;
        pub use syscall::pthread_cleanup_push;
        pub use syscall::pthread_create;
        pub use syscall::pthread_create_with_guard;
        pub use syscall::pthread_detach;
        pub use syscall::pthread_exit;
        pub use syscall::pthread_getattr_np;
        pub use syscall::pthread_getschedparam;
        pub use syscall::pthread_join;
        pub use syscall::pthread_self;
        pub use syscall::pthread_mutex_destroy;
        pub use syscall::pthread_mutex_init;
        pub use syscall::pthread_mutex_lock;
        pub use syscall::pthread_mutex_timedlock;
        pub use syscall::pthread_mutex_trylock;
        pub use syscall::pthread_mutex_unlock;
        pub use syscall::pthread_rwlock_init;
        pub use syscall::pthread_rwlock_destroy;
        pub use syscall::pthread_rwlock_rdlock;
        pub use syscall::pthread_rwlock_wrlock;
        pub use syscall::pthread_rwlock_unlock;
        pub use syscall::sem_init;
        pub use syscall::sem_destroy;
        pub use syscall::sem_getvalue;
        pub use syscall::sem_post;
        pub use syscall::sem_timedwait;
        pub use syscall::sem_trywait;
        pub use syscall::sem_wait;
        pub use syscall::pthread_cond_broadcast;
        pub use syscall::pthread_cond_destroy;
        pub use syscall::pthread_cond_init;
        pub use syscall::pthread_cond_signal;
        pub use syscall::pthread_cond_timedwait;
        pub use syscall::pthread_cond_wait;
        pub use syscall::pthread_key_create;
        pub use syscall::pthread_key_delete;
        pub use syscall::pthread_setspecific;
        pub use syscall::pthread_getspecific;
        pub use syscall::testcancel;
        pub use syscall::testcancel_after_cond_wait;
        pub use syscall::testcancel_if_interrupted;
        pub(crate) use syscall::cancellation_pending;
        pub(crate) use syscall::disable_cancellation;
        pub(crate) use syscall::reset_cancellation;
        pub(crate) use syscall::lock_threads_for_fork;
        pub(crate) use syscall::unlock_threads_after_fork;
        pub(crate) use syscall::join_detached;
        pub(crate) use syscall::reap_detached;
        pub(crate) use syscall::lock_registries_for_fork;
        pub(crate) use syscall::unlock_registries_in_parent;
        pub(crate) use syscall::unlock_registries_in_child;
        pub mod bindings;
    }
}
