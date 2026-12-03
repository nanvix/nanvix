// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use vstd::prelude::*;
#[cfg(verus_keep_ghost)]
include!("number.spec.rs");

#[cfg(verus_keep_ghost)]
include!("number.proof.rs");

use crate::mem;
use ::sys::{
    error::Error,
    mm::{
        Address,
        PhysicalAddress,
        VirtualAddress,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// A type that represents a frame number.
/// A frame number is in the range from `0` to [`Self::MAX`] (inclusive).
///
#[verus_verify]
#[derive(Debug, Clone, Copy)]
pub struct FrameNumber(usize);

//==================================================================================================
// Implementations
//==================================================================================================

#[verus_verify]
impl FrameNumber {
    /// The maximum frame number.
    ///
    /// This is the number of the highest frame whose entire extent fits within the addressable
    /// space `[0, MAX_ADDRESS]`. A frame `f` spans the byte range
    /// `[f * FRAME_SIZE, (f + 1) * FRAME_SIZE - 1]`, so the last fully-addressable frame is
    /// `(MAX_ADDRESS + 1) / FRAME_SIZE - 1`. That expression is rewritten below to avoid
    /// overflowing `usize` when `MAX_ADDRESS == usize::MAX`:
    ///
    /// - If `MAX_ADDRESS` is the last byte of its frame (`MAX_ADDRESS % FRAME_SIZE ==
    ///   FRAME_SIZE - 1`), that top frame is wholly addressable and is therefore the maximum.
    /// - Otherwise the top frame is only partially addressable, so the preceding frame is the
    ///   maximum.
    pub const MAX: usize = if mem::MAX_ADDRESS % mem::FRAME_SIZE == mem::FRAME_SIZE - 1 {
        mem::MAX_ADDRESS / mem::FRAME_SIZE
    } else {
        mem::MAX_ADDRESS / mem::FRAME_SIZE - 1
    };

    #[verus_spec(ensures Self::NULL@ == 0)]
    pub const NULL: Self = Self(0);

    ///
    /// # Description
    ///
    /// Constructs a [`FrameNumber`].
    ///
    /// # Parameters
    ///
    /// - `value`: The value of the frame number.
    ///
    /// # Returns
    ///
    /// - `Some(`[`FrameNumber`]`)`: Upon success.
    /// - `None`: If the value is greater than [`Self::MAX`].
    ///
    #[verus_spec(result =>
        ensures
            value as int <= Self::spec_max() ==> (result matches Some(v)
                && v@ == value as int),
            value as int > Self::spec_max() ==> result is None,
    )]
    pub fn from_raw_value(value: usize) -> Option<Self> {
        if value > Self::MAX {
            return None;
        }

        Some(Self(value))
    }

    ///
    /// # Description
    ///
    /// Converts a [`FrameNumber`] into a raw value.
    ///
    /// # Returns
    ///
    /// The raw value of the target [`FrameNumber`].
    ///
    #[verus_spec(result =>
        ensures
            result as int == self@,
            0 <= self@ <= Self::spec_max(),
    )]
    pub fn into_raw_value(self) -> usize {
        proof! { use_type_invariant(self); }
        self.0
    }

    ///
    /// # Description
    ///
    /// Converts a [`FrameNumber`] into the base [`PhysicalAddress`] of the target frame, without
    /// checking whether the frame lies within physical memory.
    ///
    /// # Returns
    ///
    /// The base physical address of the target frame.
    ///
    /// # Safety
    ///
    /// It is unsafe to call this function because, unlike the [`TryFrom`] conversion, the resulting
    /// address is not validated against the size of physical memory.
    ///
    /// It is safe to call this function if the frame is backed either by physical memory or by a
    /// memory-mapped I/O device. This holds for frame numbers decoded from page-table entries,
    /// which may refer to memory-mapped I/O frames that lie above physical memory, such as the
    /// local APIC page near the top of the 32-bit address space.
    ///
    #[verus_verify(external_body)]
    #[verus_spec(result =>
        ensures
            result@ == self@ * (mem::FRAME_SIZE as int),
    )]
    pub unsafe fn into_physical_address_unchecked(self) -> PhysicalAddress {
        let raw_addr: usize = self.into_raw_value() * mem::FRAME_SIZE;
        // SAFETY: the caller guarantees that the frame is backed by physical memory or by a
        // memory-mapped I/O device.
        unsafe { PhysicalAddress::from_mmio_address(VirtualAddress::from_raw_value(raw_addr)) }
    }
}

///
/// # Description
///
/// Converts a [`FrameNumber`] into the base [`PhysicalAddress`] of the target frame.
///
/// # Errors
///
/// The conversion fails with [`sys::error::ErrorCode::BadAddress`] if the frame lies outside
/// physical memory. Frames that may legitimately lie there, such as memory-mapped I/O frames
/// referenced by page-table entries, must be converted with
/// [`FrameNumber::into_physical_address_unchecked()`] instead.
///
impl TryFrom<FrameNumber> for PhysicalAddress {
    type Error = Error;

    fn try_from(frame_number: FrameNumber) -> Result<Self, Self::Error> {
        PhysicalAddress::from_raw_value(frame_number.into_raw_value() * mem::FRAME_SIZE)
    }
}

#[verus_verify]
impl From<PhysicalAddress> for FrameNumber {
    #[verus_spec(result =>
        ensures
            result@ == phys_addr@ / (mem::FRAME_SIZE as int),
    )]
    fn from(phys_addr: PhysicalAddress) -> Self {
        let raw_addr: usize = phys_addr.into_raw_value();
        let frame_number: usize = raw_addr >> mem::FRAME_SHIFT;
        proof! {
            FrameNumber::lemma_raw_shr_frame_shift(raw_addr);
        }
        // The unwrap below never panics: `FrameNumber::MAX` is the number of the frame that
        // contains `MAX_ADDRESS`, so `raw_addr >> FRAME_SHIFT <= FrameNumber::MAX` holds for
        // every address in the space.
        FrameNumber::from_raw_value(frame_number).unwrap()
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
