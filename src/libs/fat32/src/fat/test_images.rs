// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! FAT images for the unit tests.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fat::{
    format::{
        format as format_native,
        FormatOptions,
    },
    image::Image,
};
use ::std::{
    vec,
    vec::Vec,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Formats an image with the native formatter, which lays volumes out as rust-fatfs did.
///
/// # Parameters
///
/// - `len`: Size of the image in bytes.
/// - `options`: Options of the formatter.
///
/// # Returns
///
/// The image.
pub(crate) fn formatted(len: usize, options: FormatOptions) -> Vec<u8> {
    let mut image: Vec<u8> = vec![0; len];
    // SAFETY: The image outlives the view of it.
    let view: Image = unsafe { Image::new(image.as_mut_ptr(), len, true) }.expect("image");
    format_native(&view, &options).expect("the image should be formatted");
    image
}
