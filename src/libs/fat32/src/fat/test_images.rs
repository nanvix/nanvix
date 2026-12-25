// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! FAT images that rust-fatfs, the test oracle of the native FAT implementation, formats and reads.

//==================================================================================================
// Imports
//==================================================================================================

use ::fatfs::{
    FileSystem,
    FormatVolumeOptions,
    FsOptions,
    StdIoWrapper,
};
use ::std::{
    io::Cursor,
    vec,
    vec::Vec,
};

//==================================================================================================
// Type Aliases
//==================================================================================================

/// A file system that rust-fatfs mounted from an image in memory.
pub(crate) type OracleFs<'a> = FileSystem<StdIoWrapper<Cursor<&'a mut [u8]>>>;

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Formats an image with rust-fatfs.
///
/// # Parameters
///
/// - `len`: Size of the image in bytes.
/// - `options`: Options of rust-fatfs's formatter.
///
/// # Returns
///
/// The image.
pub(crate) fn format(len: usize, options: FormatVolumeOptions) -> Vec<u8> {
    let mut image: Vec<u8> = vec![0; len];
    ::fatfs::format_volume(&mut StdIoWrapper::new(Cursor::new(&mut image[..])), options)
        .expect("rust-fatfs should format the image");
    image
}

/// Mounts an image with rust-fatfs.
///
/// rust-fatfs writes what it caches back to the image when the file system is dropped.
///
/// # Parameters
///
/// - `image`: The image.
///
/// # Returns
///
/// The file system.
pub(crate) fn mount(image: &mut [u8]) -> OracleFs<'_> {
    FileSystem::new(StdIoWrapper::new(Cursor::new(image)), FsOptions::new())
        .expect("rust-fatfs should mount the image")
}
