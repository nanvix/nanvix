// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![deny(clippy::all)]

//==================================================================================================
// Imports
//==================================================================================================

use ::fat32::FatImage;
use ::std::{
    env,
    path::Path,
};

//==================================================================================================
// Main Function
//==================================================================================================

fn main() {
    //==============================================================================================
    // Link Archive
    //==============================================================================================

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86".to_string());
    println!("cargo::rustc-link-arg=-Tbuild/user/linker/{target_arch}/user.ld");

    //==============================================================================================
    // Generate FAT Image
    //==============================================================================================

    let out_dir: String = env::var("OUT_DIR").expect("OUT_DIR not set");
    let img_path = Path::new(&out_dir).join("test.img");

    generate_fat_image(&img_path);

    // Copy the image to the build-artifacts directory (bin/) so that
    // the test runner can reference it via a stable, well-known path.
    let manifest_dir: String = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let workspace_root = Path::new(&manifest_dir)
        .parent()
        .expect("no parent: integration/")
        .parent()
        .expect("no parent: tests/")
        .parent()
        .expect("no parent: src/")
        .parent()
        .expect("no parent: root");
    let bin_dir = workspace_root.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("failed to create bin directory");
    std::fs::copy(&img_path, bin_dir.join("test-rust-vfs-test.img"))
        .expect("failed to copy test.img to bin directory");

    println!("cargo:rustc-env=VFS_TEST_IMG={}", img_path.display());
    println!("cargo:rerun-if-changed=build.rs");
}

//==================================================================================================
// FAT Image Generation
//==================================================================================================

/// Generates a FAT filesystem image containing test files.
///
/// Creates a 128KB FAT image with:
/// - `hello.txt` containing "Hello from FAT32 on Nanvix!\n"
/// - `subdir/` directory with `nested.txt` inside
fn generate_fat_image(path: &Path) {
    let size: usize = 128 * 1024;

    let image: FatImage = FatImage::format(size).expect("failed to format FAT volume");

    // Create hello.txt in root.
    image
        .create_file("hello.txt", b"Hello from FAT32 on Nanvix!\n")
        .expect("failed to write hello.txt");

    // Create a subdirectory with a nested file.
    image.create_dir("subdir").expect("failed to create subdir");
    image
        .create_file("subdir/nested.txt", b"nested content\n")
        .expect("failed to write nested.txt");

    std::fs::write(path, image.into_bytes()).expect("failed to write FAT image file");
}
