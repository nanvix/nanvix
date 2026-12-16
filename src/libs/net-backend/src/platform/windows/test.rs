// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

// ---- Boolean helpers ------------------------------------------------------------------------

/// Tests that `is_interrupted` returns true for `WSAEINTR`.
#[test]
fn is_interrupted_true_for_wsaeintr() {
    assert!(is_interrupted(winsock::WSAEINTR), "WSAEINTR should be detected as interrupted");
}

/// Tests that `is_interrupted` returns false for zero.
#[test]
fn is_interrupted_false_for_zero() {
    assert!(!is_interrupted(0), "zero should not be interrupted");
}

/// Tests that `socket_failed` returns true for `INVALID_SOCKET`.
#[test]
fn socket_failed_true_for_invalid() {
    assert!(socket_failed(INVALID_SOCKET), "INVALID_SOCKET should indicate failure");
}

/// Tests that `socket_failed` returns false for a valid handle.
#[test]
fn socket_failed_false_for_valid() {
    assert!(!socket_failed(3), "valid handle should not indicate failure");
}

// ---- Handle conversion ----------------------------------------------------------------------

/// Tests that `raw_to_i32` / `i32_to_raw` roundtrips on Windows.
#[test]
fn handle_conversion_roundtrip() {
    let original: i32 = 42;
    let raw: RawSocket = i32_to_raw(original);
    let back: i32 = raw_to_i32(raw);
    assert_eq!(back, original, "handle roundtrip should be identity");
}
