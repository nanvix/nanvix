// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn generations_advance_and_skip_zero() {
    assert_eq!(next_generation(0), 1, "a cold boot must publish the first generation");
    assert_eq!(next_generation(1), 2, "a restore must publish a new generation");
    assert_eq!(next_generation(u32::MAX), 1, "wrapping must skip zero, which means no entropy");
}

#[test]
fn each_seed_is_fresh() {
    let first: Seed = host_seed().expect("failed to read host entropy");
    let second: Seed = host_seed().expect("failed to read host entropy");
    assert_ne!(first, second, "restores of the same snapshot must get different seeds");
}
