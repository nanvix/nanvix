// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(clippy::expect_used)]

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    RawThreadCreateArgs,
    ThreadCreateArgs,
};
use crate::{
    error::ErrorCode,
    mm::VirtualAddress,
};

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Builds arguments whose fields all differ, with the thread data area `user_tda`.
fn args_with(user_tda: Option<VirtualAddress>) -> ThreadCreateArgs {
    ThreadCreateArgs {
        user_fn: VirtualAddress::from_raw_value(0x1000),
        user_fn_arg0: 1,
        user_fn_arg1: usize::MAX,
        user_stack_base: VirtualAddress::from_raw_value(0x2000),
        user_stack_size: 0x3000,
        user_tda,
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// The raw form of the arguments keeps all of their fields, with or without a thread data area.
#[test]
fn test_raw_thread_create_args_round_trip() {
    for user_tda in [
        None,
        Some(VirtualAddress::from_raw_value(0)),
        Some(VirtualAddress::from_raw_value(0x4000)),
    ] {
        let args: ThreadCreateArgs = args_with(user_tda);
        let decoded: ThreadCreateArgs =
            ThreadCreateArgs::try_from(RawThreadCreateArgs::from(&args))
                .expect("valid raw arguments were rejected");
        assert!(
            decoded.user_fn == args.user_fn
                && decoded.user_fn_arg0 == args.user_fn_arg0
                && decoded.user_fn_arg1 == args.user_fn_arg1
                && decoded.user_stack_base == args.user_stack_base
                && decoded.user_stack_size == args.user_stack_size
                && decoded.user_tda == args.user_tda,
            "the round trip changed the arguments: expected {args:?}, got {decoded:?}"
        );
    }
}

/// Raw arguments whose flag of the thread data area is neither absent nor present are rejected.
#[test]
fn test_raw_thread_create_args_rejects_invalid_flag() {
    for has_user_tda in [2, u32::MAX] {
        let raw: RawThreadCreateArgs = RawThreadCreateArgs {
            has_user_tda,
            ..RawThreadCreateArgs::from(&args_with(None))
        };
        assert!(
            matches!(
                ThreadCreateArgs::try_from(raw),
                Err(error) if error.code == ErrorCode::InvalidArgument
            ),
            "raw arguments with an invalid flag were accepted: {raw:?}"
        );
    }
}
