// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use ::sys::error::Error;

//==================================================================================================
// Modules
//==================================================================================================

mod kill;
mod sigsuspend;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Runs every signal-delivery and `kill()` test.
pub fn run_all() -> Result<(), Error> {
    sigsuspend::run()?;
    kill::run()?;
    Ok(())
}
