// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

pub mod config;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    safe::sys::config::{
        SysConfigName,
        SysConfigValue,
    },
    sys::utsname,
};
use ::alloc::{
    string::String,
    vec::Vec,
};
use ::arch::mem::PAGE_SIZE;
use ::config::kernel::NUM_PROCESSORS;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    limits::{
        AIO_LISTIO_MAX,
        AIO_MAX,
        DELAYTIMER_MAX,
        MQ_OPEN_MAX,
        MQ_PRIO_MAX,
        RTSIG_MAX,
        SIGQUEUE_MAX,
        TIMER_MAX,
    },
    sys_resource::{
        rlimit,
        RLIMIT_NOFILE,
    },
    sys_times::CLK_TCK,
};

//===================================================================================================
// System
//===================================================================================================

pub struct System;

impl System {
    ///
    /// # Description
    ///
    /// Returns the system name.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the system name is returned. Otherwise, an error is returned
    /// instead.
    ///
    pub fn system_name() -> Result<String, Error> {
        let utsname: utsname::utsname = utsname::uname()?;

        let cstr_bytes: Vec<u8> = utsname
            .sysname
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();

        let system_name = match String::from_utf8(cstr_bytes) {
            Ok(name) => name,
            Err(_error) => {
                let reason: &str = "failed to convert system name";
                ::syslog::warn!("system_name(): {}", reason);
                return Err(Error::new(sys::error::ErrorCode::ValueOutOfRange, reason));
            },
        };

        Ok(system_name)
    }

    ///
    /// # Description
    ///
    /// Gets the value of a system configuration variable.
    ///
    /// # Parameters
    ///
    /// - `name` - Name of the system configuration variable to query.
    ///
    /// # Return Value
    ///
    /// On success, this function returns the value of the specified system configuration variable.
    /// Otherwise, it returns an error that indicates the reason of the failure.
    ///
    /// # Errors
    ///
    /// The following errors can be returned by this function:
    ///
    /// - [`ErrorCode::InvalidArgument`] if the specified system configuration name is invalid.
    /// - [`ErrorCode::OperationNotSupported`] if the specified system configuration name is not
    ///   supported.
    /// - [`ErrorCode::ValueOutOfRange`] if the value of the specified system configuration variable
    ///   cannot be represented by the return type.
    ///
    pub fn config(name: SysConfigName) -> Result<SysConfigValue, Error> {
        // Get system configuration variable.
        match name {
            SysConfigName::PageSize => Ok(PAGE_SIZE.try_into()?),
            SysConfigName::NumProcessorsAvailable => Ok(NUM_PROCESSORS.try_into()?),
            // Times that `times()` reports are measured in clock ticks.
            SysConfigName::ClkTck => Ok(SysConfigValue::from(CLK_TCK)),
            // Process CPU-time clocks are supported (POSIX.1-2008 option value).
            SysConfigName::CpuTime => Ok(SysConfigValue::from(200809_i32)),
            // Per-process timers are supported (POSIX.1-2008 option value).
            SysConfigName::Timers => Ok(SysConfigValue::from(200809_i32)),
            SysConfigName::TimerMax => Ok(TIMER_MAX.try_into()?),
            SysConfigName::DelayTimerMax => Ok(SysConfigValue::from(DELAYTIMER_MAX)),
            SysConfigName::MqOpenMax => Ok(MQ_OPEN_MAX.try_into()?),
            SysConfigName::MqPrioMax => Ok(MQ_PRIO_MAX.try_into()?),
            SysConfigName::AioMax => Ok(AIO_MAX.try_into()?),
            SysConfigName::AioListioMax => Ok(AIO_LISTIO_MAX.try_into()?),
            // Asynchronous I/O is supported (POSIX.1-2008 option value).
            SysConfigName::AsynchronousIo => Ok(SysConfigValue::from(200809_i32)),
            // Realtime signals, which queue each of their instances, are supported (POSIX.1-2008
            // option value).
            SysConfigName::RealtimeSignals => Ok(SysConfigValue::from(200809_i32)),
            SysConfigName::RtSigMax => Ok(RTSIG_MAX.try_into()?),
            // The limit holds per receiving process, rather than per sender as in POSIX.
            SysConfigName::SigqueueMax => Ok(SIGQUEUE_MAX.try_into()?),
            // The soft limit on open files bounds the descriptors that the process may allocate.
            SysConfigName::OpenMax => {
                let limits: rlimit = crate::sys::resource::getrlimit(RLIMIT_NOFILE)?;
                // `rlim_t` is as wide as `usize` on every target.
                Ok((limits.rlim_cur as usize).try_into()?)
            },
            _ => {
                let reason: &str = "unsupported system configuration name";
                ::syslog::trace!("config(): {reason}");
                Err(Error::new(ErrorCode::OperationNotSupported, reason))
            },
        }
    }
}
