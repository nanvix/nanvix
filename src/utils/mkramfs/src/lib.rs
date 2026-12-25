// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![deny(clippy::all)]

//==================================================================================================
// Imports
//==================================================================================================

use ::fat32::{
    Fat,
    Fat32Error,
    FatImage,
    FatResolvedPath,
};
use ::std::{
    fs,
    io,
    path::{
        Path,
        PathBuf,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Minimum image size in bytes (1 MiB).
pub const MIN_IMAGE_SIZE: u64 = 1024 * 1024;

/// Default headroom factor applied to content size when computing the image size.
pub const HEADROOM_FACTOR: f64 = 1.5;

/// Page size used for alignment (must match the target architecture page size).
const PAGE_SIZE: u64 = ::arch::mem::PAGE_SIZE as u64;

//==================================================================================================
// Public API
//==================================================================================================

/// Computes a page-aligned image size from the given content size.
///
/// Applies [`HEADROOM_FACTOR`] to the content size, clamps to [`MIN_IMAGE_SIZE`], and rounds
/// up to the next page boundary so that the resulting file is suitable for zero-copy
/// file-backed mappings.
pub fn compute_image_size(content_size: u64) -> u64 {
    compute_image_size_with_factor(content_size, HEADROOM_FACTOR)
}

/// Like [`compute_image_size`] but with a caller-specified headroom factor.
pub fn compute_image_size_with_factor(content_size: u64, factor: f64) -> u64 {
    let raw: u64 = if content_size == 0 {
        MIN_IMAGE_SIZE
    } else {
        let computed: u64 = (content_size as f64 * factor) as u64;
        computed.max(MIN_IMAGE_SIZE)
    };
    page_align(raw)
}

/// Rounds `value` up to the next page boundary.
fn page_align(value: u64) -> u64 {
    let mask: u64 = PAGE_SIZE - 1;
    (value + mask) & !mask
}

/// Formats an image of `size` bytes as a FAT filesystem, and writes it to `path`.
///
/// # Errors
///
/// Returns an error if the image cannot be formatted or written.
pub fn mkfatfs(path: &Path, size: usize) -> io::Result<()> {
    let image: FatImage = FatImage::format(size)
        .map_err(|e| io::Error::other(format!("failed to format the image: {e}")))?;
    fs::write(path, image.into_bytes())
}

/// Creates a FAT32 image at `output` populated with the contents of `source_dir`.
///
/// # Errors
///
/// Returns an error if the image cannot be created, formatted, or populated.
pub fn generate_image(output: &Path, source_dir: &Path, size: u64) -> io::Result<()> {
    let image: FatImage = FatImage::format(size as usize)
        .map_err(|e| io::Error::other(format!("failed to format the image: {e}")))?;
    copy_dir_recursive(&image, "", source_dir, source_dir)?;
    fs::write(output, image.into_bytes())
}

/// Computes the total size of all files under `dir` (recursive).
pub fn dir_size(dir: &Path) -> u64 {
    let mut total: u64 = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path: PathBuf = entry.path();
            if path.is_dir() {
                total += dir_size(&path);
            } else if path.is_file() {
                total += fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// Returns the path of the entry `name` of the directory at `dir` of a FAT image, both relative to
/// the root of the image, which `dir` names if it is empty.
pub fn fat_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        String::from(name)
    } else {
        format!("{dir}/{name}")
    }
}

/// Recursively copies the contents of `current` into the directory at `fat_dir` of `image`, which
/// is relative to the root of the image, and empty for the root.
///
/// `base` is the original source root, used to compute relative paths for error messages.
///
/// # Errors
///
/// Returns an error if any directory or file operation fails.
pub fn copy_dir_recursive(
    image: &FatImage,
    fat_dir: &str,
    current: &Path,
    base: &Path,
) -> io::Result<()> {
    let entries = fs::read_dir(current)?;

    for entry in entries {
        let entry = entry?;
        let path: PathBuf = entry.path();
        let name: String = entry.file_name().to_string_lossy().into_owned();
        let rel: PathBuf = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
        let target: String = fat_path(fat_dir, &name);

        if path.is_dir() {
            image.create_dir(&target).map_err(|e| {
                io::Error::other(format!("failed to create directory {}: {e}", rel.display()))
            })?;
            copy_dir_recursive(image, &target, &path, base)?;
        } else if path.is_file() {
            let data: Vec<u8> = fs::read(&path)?;
            image
                .create_file(&target, &data)
                .map_err(|e| io::Error::other(format!("failed to write {}: {e}", rel.display())))?;
            check_one_extent(image.fat(), &target, &rel)?;
        }
    }
    Ok(())
}

/// Checks that the data of the file at `path` of `fat`, which `rel` names, is one extent: that its
/// clusters follow each other in the image. The VFS reads a file in place, straight from the image,
/// only if it is (see `Fat::file_raw_region()` in the `fat32` library), so every non-empty file of
/// an image must be.
///
/// # Errors
///
/// Returns an error if the data of the file is split into several extents, or if the file cannot
/// be found.
pub fn check_one_extent(fat: &Fat, path: &str, rel: &Path) -> io::Result<()> {
    let checked: Result<bool, Fat32Error> = FatResolvedPath::new(String::from(path))
        .and_then(|path| Ok(fat.stat(&path)?.size == 0 || fat.file_raw_region(&path).is_some()));
    match checked {
        Ok(true) => Ok(()),
        Ok(false) => Err(io::Error::other(format!(
            "{} is split into several extents, but the VFS reads a file in place only if it is \
             one extent",
            rel.display()
        ))),
        Err(e) => Err(io::Error::other(format!("failed to look up {}: {e}", rel.display()))),
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
