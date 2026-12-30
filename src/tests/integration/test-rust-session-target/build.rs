// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![deny(clippy::all)]

use std::env;

fn main() {
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86".to_string());
    let linker_script: String = format!("build/user/linker/{target_arch}/user.ld");
    // By default, Cargo reruns this script, and relinks the program, only once a file of the package
    // changes, and the linker script lies outside it.
    println!("cargo::rerun-if-changed=../../../../{linker_script}");
    println!("cargo::rustc-link-arg=-T{linker_script}");
}
