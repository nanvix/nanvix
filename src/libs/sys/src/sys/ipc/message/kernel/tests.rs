// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    PushArgs,
    RecvArgs,
};
use ::core::mem;

/// Tests that a guarded receive reports restarts only with its flag, and that the flags follow the
/// signal mask, so that the kernel reads them at the same offset on every target.
#[test]
fn recv_args_decode_report_restart_flag() {
    let mut args: RecvArgs = RecvArgs::zeroed();
    assert!(!args.reports_restart().expect("zero flags should be valid"));
    args.flags = RecvArgs::FLAG_REPORT_RESTART;
    assert!(args
        .reports_restart()
        .expect("the report flag should be valid"));
    args.flags = RecvArgs::FLAG_REPORT_RESTART << 1;
    assert!(args.reports_restart().is_err(), "unknown flags should be rejected");
    assert_eq!(mem::offset_of!(RecvArgs, flags), 5 * mem::size_of::<u32>());
}

#[test]
fn push_args_decode_deferred_flag() {
    let mut args: PushArgs = PushArgs::zeroed();
    assert!(!args.is_deferred().expect("zero flags should be valid"));

    args.flags = PushArgs::FLAG_DEFERRED;
    assert!(args.is_deferred().expect("deferred flag should be valid"));
    assert!(!args
        .cancels_deferred()
        .expect("deferred flag should be valid"));

    args.flags = PushArgs::FLAG_CANCEL_DEFERRED;
    assert!(!args.is_deferred().expect("cancel flag should be valid"));
    assert!(args
        .cancels_deferred()
        .expect("cancel flag should be valid"));
}

#[test]
fn push_args_reject_unknown_flags() {
    let mut args: PushArgs = PushArgs::zeroed();
    args.flags = PushArgs::FLAG_CANCEL_DEFERRED << 1;
    assert!(args.is_deferred().is_err());
}
