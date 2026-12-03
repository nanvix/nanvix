// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! In-memory POSIX unnamed pipes.

//==================================================================================================
// Modules
//==================================================================================================

mod pipe_end;
mod pipe_end_error;
mod pipe_read_outcome;
mod pipe_write_outcome;

//==================================================================================================
// Re-Exports
//==================================================================================================

pub use self::{
    pipe_end::{
        PIPE_BUF,
        PIPE_CAPACITY,
        PipeEnd,
    },
    pipe_end_error::PipeEndError,
    pipe_read_outcome::PipeReadOutcome,
    pipe_write_outcome::PipeWriteOutcome,
};
