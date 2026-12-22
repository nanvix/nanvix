// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    event::{
        Event,
        EventCtrlRequest,
        EventDescriptor,
    },
    kcall1,
    kcall2,
    number::KcallNumber,
};

//==================================================================================================
// Resume Event
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_resume(event: EventDescriptor) -> Result<(), Error> {
    // The kernel call carries the descriptor in a 32-bit register: reject one that does not fit,
    // rather than resuming another event.
    let event_raw: u32 = u32::try_from(usize::from(event)).map_err(|_| {
        Error::new(ErrorCode::InvalidArgument, "event descriptor exceeds the kernel-call ABI")
    })?;
    let result: i64 = kcall1!(KcallNumber::Resume.into(), event_raw);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to resume()"))
    }
}

//==================================================================================================
// Controls an Event
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_evctrl(ev: Event, req: EventCtrlRequest) -> Result<(), Error> {
    let result: i64 = kcall2!(KcallNumber::EventCtrl.into(), u32::from(ev), u32::from(req));

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to evctrl()"))
    }
}
