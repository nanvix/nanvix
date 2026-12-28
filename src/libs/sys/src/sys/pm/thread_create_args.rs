// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(test)]
mod tests;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Argument structure used with the `create_thread()` and `duplicate()` kernel calls, which take it
/// in the form of a [`RawThreadCreateArgs`].
#[derive(Debug, Copy, Clone)]
pub struct ThreadCreateArgs {
    /// User wrapper function to be executed by the thread.
    pub user_fn: VirtualAddress,

    /// First argument to be passed to the user function.
    pub user_fn_arg0: usize,

    /// Second argument to be passed to the user function.
    pub user_fn_arg1: usize,

    /// Base address of the user stack. Until the thread exits, the kernel maps the pages of the stack
    /// that are not mapped yet on demand, as it does those of the stack region of the main thread.
    pub user_stack_base: VirtualAddress,

    /// Size of the user stack.
    pub user_stack_size: usize,

    /// Optional base address for the user-space thread data area.
    pub user_tda: Option<VirtualAddress>,
}

///
/// # Description
///
/// Arguments of the `create_thread()` and `duplicate()` kernel calls in the form that the kernel
/// copies from user space.
///
/// The kernel requires every bit pattern of what it copies from user space to be a valid value. A
/// [`ThreadCreateArgs`] does not satisfy this, because its optional thread data area is an
/// [`Option`], so this structure encodes the thread data area as a flag and an address instead, and
/// [`ThreadCreateArgs::try_from()`] validates the flag. It is `#[repr(C)]`, so that user space and
/// the kernel agree on its layout.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct RawThreadCreateArgs {
    /// User wrapper function to be executed by the thread.
    pub user_fn: usize,

    /// First argument to be passed to the user function.
    pub user_fn_arg0: usize,

    /// Second argument to be passed to the user function.
    pub user_fn_arg1: usize,

    /// Base address of the user stack.
    pub user_stack_base: usize,

    /// Size of the user stack.
    pub user_stack_size: usize,

    /// Base address of the user-space thread data area if [`Self::has_user_tda`] is
    /// [`Self::USER_TDA_PRESENT`], and ignored otherwise.
    pub user_tda: usize,

    /// Whether the thread has a user-space thread data area: [`Self::USER_TDA_ABSENT`] or
    /// [`Self::USER_TDA_PRESENT`]. Any other value is invalid.
    pub has_user_tda: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl ThreadCreateArgs {
    /// Null user function.
    pub const NULL_USER_FN: VirtualAddress = VirtualAddress::new(0);
}

impl Default for ThreadCreateArgs {
    fn default() -> Self {
        Self {
            user_fn: VirtualAddress::from_raw_value(0),
            user_fn_arg0: 0,
            user_fn_arg1: 0,
            user_stack_base: VirtualAddress::from_raw_value(0),
            user_stack_size: 0,
            user_tda: None,
        }
    }
}

impl TryFrom<RawThreadCreateArgs> for ThreadCreateArgs {
    type Error = Error;

    /// Converts raw arguments, failing with [`ErrorCode::InvalidArgument`] if their flag of the
    /// thread data area is neither [`RawThreadCreateArgs::USER_TDA_ABSENT`] nor
    /// [`RawThreadCreateArgs::USER_TDA_PRESENT`].
    fn try_from(args: RawThreadCreateArgs) -> Result<Self, Self::Error> {
        let user_tda: Option<VirtualAddress> = match args.has_user_tda {
            RawThreadCreateArgs::USER_TDA_ABSENT => None,
            RawThreadCreateArgs::USER_TDA_PRESENT => {
                Some(VirtualAddress::from_raw_value(args.user_tda))
            },
            _ => {
                return Err(Error::new(
                    ErrorCode::InvalidArgument,
                    "invalid flag of the thread data area",
                ))
            },
        };
        Ok(Self {
            user_fn: VirtualAddress::from_raw_value(args.user_fn),
            user_fn_arg0: args.user_fn_arg0,
            user_fn_arg1: args.user_fn_arg1,
            user_stack_base: VirtualAddress::from_raw_value(args.user_stack_base),
            user_stack_size: args.user_stack_size,
            user_tda,
        })
    }
}

impl RawThreadCreateArgs {
    /// Value of [`Self::has_user_tda`] for a thread without a user-space thread data area.
    pub const USER_TDA_ABSENT: u32 = 0;

    /// Value of [`Self::has_user_tda`] for a thread with a user-space thread data area.
    pub const USER_TDA_PRESENT: u32 = 1;
}

impl From<&ThreadCreateArgs> for RawThreadCreateArgs {
    fn from(args: &ThreadCreateArgs) -> Self {
        let (has_user_tda, user_tda): (u32, usize) = match args.user_tda {
            None => (Self::USER_TDA_ABSENT, 0),
            Some(user_tda) => (Self::USER_TDA_PRESENT, usize::from(user_tda)),
        };
        Self {
            user_fn: usize::from(args.user_fn),
            user_fn_arg0: args.user_fn_arg0,
            user_fn_arg1: args.user_fn_arg1,
            user_stack_base: usize::from(args.user_stack_base),
            user_stack_size: args.user_stack_size,
            user_tda,
            has_user_tda,
        }
    }
}
