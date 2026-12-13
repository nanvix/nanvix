// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Description
//!
//! A cryptographically secure pseudo-random number generator (CSPRNG) seeded with host entropy.
//!
//! The generator runs ChaCha20 ([`ChaCha20Rng`]) with fast key erasure: after each request, it
//! replaces its key with fresh output, so that its state does not reveal what it returned before.
//! Like any erasure in Rust, it is best effort: moves, and the block function of ChaCha20, may
//! leave transient copies of key material on the stack.
//! Seeds come with a generation number, and absorbing the seed of a new generation mixes it into
//! the key. Copies of a generator that absorb different seeds, as virtual machines restored from
//! the same snapshot do, therefore produce different streams.
//!

//==================================================================================================
// Configuration
//==================================================================================================

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    ptr,
    sync::atomic::{
        self,
        Ordering,
    },
};
use ::rand_chacha::{
    rand_core::{
        RngCore,
        SeedableRng,
    },
    ChaCha20Rng,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of a seed (in bytes).
pub const SEED_SIZE: usize = 32;

/// Generation that denotes the absence of a seed.
pub const NO_GENERATION: u32 = 0;

//==================================================================================================
// Types
//==================================================================================================

/// Secret key material drawn from an external entropy source.
pub type Seed = [u8; SEED_SIZE];

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Error returned when a generator is asked for output before it absorbed any seed.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unseeded;

///
/// # Description
///
/// A ChaCha20 CSPRNG that tracks the generation of the last seed that it absorbed.
///
pub struct Csprng {
    /// Underlying generator, absent until the first seed is absorbed.
    rng: Option<ChaCha20Rng>,
    /// Generation of the last absorbed seed.
    generation: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Csprng {
    ///
    /// # Description
    ///
    /// Creates a generator that has not absorbed any seed.
    ///
    /// # Returns
    ///
    /// The new generator.
    ///
    pub const fn new() -> Self {
        Self {
            rng: None,
            generation: NO_GENERATION,
        }
    }

    ///
    /// # Description
    ///
    /// Returns the generation of the last seed that the generator absorbed.
    ///
    /// # Returns
    ///
    /// The generation of the last absorbed seed, or [`NO_GENERATION`] if there is none.
    ///
    pub fn generation(&self) -> u32 {
        self.generation
    }

    ///
    /// # Description
    ///
    /// Absorbs a seed of a new generation. The seed is mixed into the current key, so the
    /// generator remains unpredictable as long as either its state or the seed is.
    ///
    /// # Parameters
    ///
    /// - `generation`: Generation of the seed.
    /// - `seed`: Seed to absorb.
    ///
    /// # Returns
    ///
    /// `true` if the seed was absorbed, or `false` if it was ignored because its generation is
    /// [`NO_GENERATION`] or the generation of the last absorbed seed.
    ///
    pub fn reseed(&mut self, generation: u32, seed: &Seed) -> bool {
        if generation == NO_GENERATION || generation == self.generation {
            return false;
        }

        let mut key: Seed = *seed;
        if let Some(rng) = self.rng.as_mut() {
            let mut current: Seed = [0; SEED_SIZE];
            rng.fill_bytes(&mut current);
            for (key_byte, current_byte) in key.iter_mut().zip(current.iter()) {
                *key_byte ^= *current_byte;
            }
            wipe(&mut current);
        }

        self.rng = Some(ChaCha20Rng::from_seed(key));
        wipe(&mut key);
        self.generation = generation;
        true
    }

    ///
    /// # Description
    ///
    /// Fills a buffer with random bytes.
    ///
    /// # Parameters
    ///
    /// - `buffer`: Buffer to fill.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`Unseeded`] if the generator has not absorbed any seed. The buffer is left untouched.
    ///
    pub fn fill(&mut self, buffer: &mut [u8]) -> Result<(), Unseeded> {
        let rng: &mut ChaCha20Rng = self.rng.as_mut().ok_or(Unseeded)?;
        rng.fill_bytes(buffer);

        // Erase the key that produced this output, along with the keystream buffered after it.
        let mut key: Seed = [0; SEED_SIZE];
        rng.fill_bytes(&mut key);
        *rng = ChaCha20Rng::from_seed(key);
        wipe(&mut key);
        Ok(())
    }
}

impl Default for Csprng {
    fn default() -> Self {
        Self::new()
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Overwrites secret bytes with zeros in a way that the compiler does not optimize out.
///
/// # Parameters
///
/// - `bytes`: Bytes to overwrite.
///
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid and exclusive reference to an initialized byte.
        unsafe { ptr::write_volatile(byte, 0) };
    }
    atomic::compiler_fence(Ordering::SeqCst);
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
