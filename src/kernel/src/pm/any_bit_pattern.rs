// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::{
    ipc::{
        PullArgs,
        PushArgs,
        RecvArgs,
    },
    mm::MemoryObjectMapArgs,
    pm::{
        ExecvArgs,
        RawThreadCreateArgs,
        RawTimerSpec,
        SigAction,
        SigQueueRequest,
        SigSet,
        TimerEvent,
    },
};

//==================================================================================================
// Traits
//==================================================================================================

///
/// # Description
///
/// Marker trait for types for which every bit pattern is a valid value.
///
/// [`copy_from_user()`](super::copy_from_user) overwrites a value with bytes that a user process
/// chooses freely, so it only accepts such types. A type that has invalid bit patterns, such as
/// `bool`, an enum, a reference, or an [`Option`], must cross the kernel-call boundary in an
/// encoding that has none, which the kernel then validates, as [`RawThreadCreateArgs`] does.
///
/// # Safety
///
/// Every bit pattern of `size_of::<Self>()` bytes must be a valid value of `Self`, whatever the
/// values of its padding bytes.
///
pub unsafe trait AnyBitPattern: Copy + 'static {}

//==================================================================================================
// Macros
//==================================================================================================

///
/// # Description
///
/// Implements [`AnyBitPattern`] for types made only of integers and of structures of integers.
///
/// These types are defined by the `sys` crate. As a guard against a change of their definition, the
/// implementation fails to compile if the compiler can store the discriminant of an [`Option`] of
/// the type in a bit pattern that is invalid for the type (a niche), which is the case if the type
/// contains, for example, a `bool`, an enum, a reference, or an [`Option`]. Not having a niche does
/// not make every bit pattern valid, so a type must still be reviewed before it is listed.
///
macro_rules! impl_any_bit_pattern {
    ($($ty:ty),+ $(,)?) => {
        $(
            // SAFETY: the type is made only of integers and of structures of integers (see the
            // invocation below), for which every bit pattern is valid.
            unsafe impl AnyBitPattern for $ty {}

            // An `Option` of a type without a niche needs room for its discriminant.
            ::static_assert::assert_eq!(
                ::core::mem::size_of::<Option<$ty>>() > ::core::mem::size_of::<$ty>()
            );
        )+
    };
}

//==================================================================================================
// Implementations
//==================================================================================================

// SAFETY: every value of a byte is valid, and an array of bytes has no padding.
unsafe impl<const N: usize> AnyBitPattern for [u8; N] {}

impl_any_bit_pattern!(
    // A `u32`.
    u32,
    // A `u64`.
    SigSet,
    // Identifiers (`i32`s), `u32`s, and structures of `u32`s.
    PushArgs,
    PullArgs,
    // `u32`s and a structure of `u32`s.
    RecvArgs,
    // Addresses (`usize`s) and `usize`s.
    ExecvArgs,
    // `usize`s, a `SigSet`, and an `i32`.
    SigAction,
    // Identifiers (`i32`s), a `u32`, an `i32`, and a `u64`.
    SigQueueRequest,
    // `i32`s and a `usize`.
    TimerEvent,
    // `u64`s and `u32`s.
    RawTimerSpec,
    // `usize`s and a `u32`.
    RawThreadCreateArgs,
    // `u32`s.
    MemoryObjectMapArgs,
);
