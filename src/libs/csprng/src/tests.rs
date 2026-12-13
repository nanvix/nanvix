// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Number of bytes drawn by each request in these tests.
const SAMPLE_SIZE: usize = 64;

/// Returns a generator that absorbed `seed` as its first generation.
fn seeded(seed: &Seed) -> Csprng {
    let mut csprng: Csprng = Csprng::new();
    assert!(csprng.reseed(1, seed), "the first seed must be absorbed");
    csprng
}

/// Draws one sample from a generator.
fn sample(csprng: &mut Csprng) -> [u8; SAMPLE_SIZE] {
    let mut bytes: [u8; SAMPLE_SIZE] = [0; SAMPLE_SIZE];
    csprng
        .fill(&mut bytes)
        .expect("a seeded generator must produce output");
    bytes
}

#[test]
fn fill_fails_until_a_seed_is_absorbed() {
    let mut csprng: Csprng = Csprng::new();
    let mut bytes: [u8; SAMPLE_SIZE] = [0xaa; SAMPLE_SIZE];
    assert!(!csprng.reseed(NO_GENERATION, &[1; SEED_SIZE]), "generation zero is not a seed");
    assert_eq!(csprng.fill(&mut bytes), Err(Unseeded));
    assert_eq!(bytes, [0xaa; SAMPLE_SIZE], "an unseeded generator must not touch the buffer");
    assert_eq!(csprng.generation(), NO_GENERATION);
}

#[test]
fn different_seeds_give_different_streams() {
    assert_ne!(sample(&mut seeded(&[1; SEED_SIZE])), sample(&mut seeded(&[2; SEED_SIZE])));
}

#[test]
fn output_never_reveals_the_next_key() {
    let seed: Seed = [7; SEED_SIZE];
    let mut csprng: Csprng = seeded(&seed);
    let mut first: [u8; SEED_SIZE] = [0; SEED_SIZE];
    csprng.fill(&mut first).expect("seeded generator");
    let mut second: [u8; SEED_SIZE] = [0; SEED_SIZE];
    csprng.fill(&mut second).expect("seeded generator");

    // A plain ChaCha20 stream under the same seed returns, right after the first output, the key
    // that the generator switched to. Fast key erasure must keep it out of the second output.
    let mut stream: ChaCha20Rng = ChaCha20Rng::from_seed(seed);
    let mut expected_first: [u8; SEED_SIZE] = [0; SEED_SIZE];
    stream.fill_bytes(&mut expected_first);
    let mut next_key: [u8; SEED_SIZE] = [0; SEED_SIZE];
    stream.fill_bytes(&mut next_key);
    assert_eq!(first, expected_first, "the generator must run ChaCha20 under the seed");
    assert_ne!(second, next_key, "the generator must not return its next key");
}

#[test]
fn restored_copies_diverge_after_reseeding() {
    // Two generators in the same state, as in virtual machines restored from the same snapshot.
    let mut original: Csprng = seeded(&[1; SEED_SIZE]);
    let mut copy: Csprng = seeded(&[1; SEED_SIZE]);
    assert_eq!(sample(&mut original), sample(&mut copy), "copies must share a stream");

    assert!(original.reseed(2, &[3; SEED_SIZE]));
    assert!(copy.reseed(2, &[4; SEED_SIZE]));
    assert_eq!(original.generation(), 2);
    assert_ne!(sample(&mut original), sample(&mut copy), "fresh seeds must split the stream");
}

#[test]
fn reseeding_mixes_the_seed_into_the_state() {
    // The same new seed must not erase the difference between two states.
    let mut first: Csprng = seeded(&[1; SEED_SIZE]);
    let mut second: Csprng = seeded(&[2; SEED_SIZE]);
    assert!(first.reseed(2, &[3; SEED_SIZE]));
    assert!(second.reseed(2, &[3; SEED_SIZE]));
    assert_ne!(sample(&mut first), sample(&mut second));
}

#[test]
fn seeds_of_absorbed_generations_are_ignored() {
    let mut original: Csprng = seeded(&[1; SEED_SIZE]);
    let mut copy: Csprng = seeded(&[1; SEED_SIZE]);
    assert!(!copy.reseed(1, &[5; SEED_SIZE]), "an absorbed generation must be ignored");
    assert!(!copy.reseed(NO_GENERATION, &[5; SEED_SIZE]), "generation zero must be ignored");
    assert_eq!(sample(&mut original), sample(&mut copy));
}
