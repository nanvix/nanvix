// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod add_children_cputime;
mod alarm;
mod capctl;
mod create_thread;
mod detach_thread;
mod duplicate;
mod execv;
mod get_thread_data_area;
mod getentropy;
mod gettime;
mod join_thread;
mod kill;
mod lock_mutex;
mod mcopy;
mod mctrl;
mod memory_object;
mod mmap;
mod munmap;
mod munmap_range;
mod set_thread_data_area;
mod sig_restorer;
mod sigaction;
mod signal_cond;
mod sigpending;
mod sigprocmask;
mod sigreturn;
mod sigsuspend;
mod sigtimedwait;
mod sleep;
mod terminate;
mod timer;
mod unlock_mutex;
mod wait_cond;

//==================================================================================================
// Exports
//==================================================================================================

pub use add_children_cputime::add_children_cputime;
pub use alarm::alarm;
pub use capctl::capctl;
pub use create_thread::create_thread;
pub use detach_thread::detach_thread;
pub use duplicate::duplicate;
pub use execv::execv;
pub use get_thread_data_area::get_thread_data_area;
pub use getentropy::getentropy;
pub use gettime::{
    gettime,
    ClockSource,
};
pub use join_thread::join_thread;
pub use kill::{
    kill,
    kill_thread,
    sigqueue,
};
pub use lock_mutex::lock_mutex;
pub use mcopy::mcopy;
pub use mctrl::mctrl;
pub use memory_object::{
    memory_object_create,
    memory_object_destroy,
    memory_object_grant,
    memory_object_map,
    memory_object_resize,
};
pub use mmap::mmap;
pub use munmap::munmap;
pub use munmap_range::munmap_range;
pub use set_thread_data_area::set_thread_data_area;
pub use sig_restorer::sig_restorer;
pub use sigaction::sigaction;
pub use signal_cond::signal_cond;
pub use sigpending::sigpending;
pub use sigprocmask::{
    sigcheckpoint,
    sigprocmask,
};
pub use sigreturn::sigreturn;
pub use sigsuspend::sigsuspend;
pub use sigtimedwait::sigtimedwait;
pub use sleep::sleep;
pub use terminate::terminate;
pub use timer::{
    timer_create,
    timer_delete,
    timer_getoverrun,
    timer_gettime,
    timer_settime,
    timer_wait,
};
pub use unlock_mutex::unlock_mutex;
pub use wait_cond::wait_cond;
