// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn check_distinct_outputs_accepts_different_outputs() {
    let outputs: [Vec<u8>; 3] = [
        b"boot".to_vec(),
        b"restore".to_vec(),
        b"restore again".to_vec(),
    ];
    assert!(check_distinct_outputs(&outputs).is_ok());
}

#[test]
fn check_distinct_outputs_names_phases_with_same_output() {
    let outputs: [Vec<u8>; 3] = [b"boot".to_vec(), b"restore".to_vec(), b"restore".to_vec()];
    let error: ::anyhow::Error =
        check_distinct_outputs(&outputs).expect_err("repeated output must be rejected");
    assert!(error.to_string().contains("phases 1 and 2"), "unexpected error: {error}");
}
