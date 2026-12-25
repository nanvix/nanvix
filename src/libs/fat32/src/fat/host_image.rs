// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! FAT images that the tools of the host build in memory.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        file::FatFile,
        filesystem::Fat,
        format::format_volume,
    },
    path::FatResolvedPath,
};
use ::std::{
    string::String,
    vec,
    vec::Vec,
};

//==================================================================================================
// Structures
//==================================================================================================

/// A FAT filesystem in an image that it owns.
///
/// The tools of the host build their images in memory through it, without `unsafe` code, and write
/// them to files once they are done, see [`FatImage::into_bytes()`].
pub struct FatImage {
    /// The filesystem, which reads and writes `image` through a pointer, so it is declared, and
    /// dropped, first.
    fat: Fat,
    /// The image, whose buffer never moves, nor changes size, while the filesystem exists.
    image: Vec<u8>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl FatImage {
    /// Formats an image, as [`format_volume()`] does, and opens its filesystem.
    ///
    /// # Parameters
    ///
    /// - `size`: Size of the image, in bytes.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if the image is too small to hold a FAT volume.
    pub fn format(size: usize) -> Result<Self, Fat32Error> {
        let mut image: Vec<u8> = vec![0; size];
        format_volume(&mut image)?;
        Self::open(image)
    }

    /// Opens the filesystem of an image.
    ///
    /// # Parameters
    ///
    /// - `image`: The image.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if the image is empty.
    /// - [`Fat32Error::IoError`] if the image holds no valid FAT volume.
    pub fn open(mut image: Vec<u8>) -> Result<Self, Fat32Error> {
        // SAFETY: The buffer of the image is valid for its size for as long as the filesystem
        // exists, as the filesystem is dropped first, and nothing else accesses it meanwhile, as
        // the image is private and never resized.
        let fat: Fat = unsafe { Fat::from_memory(image.as_mut_ptr(), image.len())? };
        Ok(Self { fat, image })
    }

    /// Returns the filesystem of the image.
    #[must_use]
    pub fn fat(&self) -> &Fat {
        &self.fat
    }

    /// Creates a directory.
    ///
    /// # Parameters
    ///
    /// - `path`: Path of the directory, relative to the root of the filesystem.
    ///
    /// # Errors
    ///
    /// Any error of [`FatResolvedPath::new()`] or [`Fat::mkdir()`].
    pub fn create_dir(&self, path: &str) -> Result<(), Fat32Error> {
        self.fat.mkdir(&FatResolvedPath::new(String::from(path))?)
    }

    /// Creates a file that holds some data.
    ///
    /// # Parameters
    ///
    /// - `path`: Path of the file, relative to the root of the filesystem.
    /// - `data`: Data of the file.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NoSpace`] if the filesystem cannot hold the data.
    /// - Any other error of [`FatResolvedPath::new()`], [`Fat::create_new()`] or
    ///   [`FatFile::write()`].
    pub fn create_file(&self, path: &str, data: &[u8]) -> Result<(), Fat32Error> {
        let path: FatResolvedPath = FatResolvedPath::new(String::from(path))?;
        let mut file: FatFile<'_> = self.fat.create_new(&path, false, true)?;
        let mut rest: &[u8] = data;
        while !rest.is_empty() {
            match file.write(rest)? {
                0 => return Err(Fat32Error::NoSpace),
                written => rest = &rest[written..],
            }
        }
        Ok(())
    }

    /// Closes the filesystem of the image.
    ///
    /// # Returns
    ///
    /// The image.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        let Self { fat, image } = self;
        drop(fat);
        image
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
