// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use oci_spec::runtime::{
    Process,
    Spec,
};

fn make_labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn parse_full_annotations() {
    let labels = make_labels(&[
        (annotations::OS, "nanvix"),
        (annotations::ARCH, "x86"),
        (annotations::INITRD_PATH, "/initrd/app.elf"),
        (annotations::INITRD_ARGS, "--verbose /config.txt"),
        (annotations::RAMFS_ROOT, "/ramfs"),
        (annotations::VERSION, "0.12.166"),
    ]);

    let config = NanvixImageConfig::from_annotations(&labels).unwrap();
    assert_eq!(config.initrd_path, "/initrd/app.elf");
    assert_eq!(config.initrd_args, vec!["--verbose", "/config.txt"]);
    assert_eq!(config.ramfs_root, Some("/ramfs".to_string()));
    assert_eq!(config.arch, "x86");
    assert_eq!(config.version, Some("0.12.166".to_string()));
}

#[test]
fn parse_minimal_annotations() {
    let labels = make_labels(&[
        (annotations::OS, "nanvix"),
        (annotations::INITRD_PATH, "/initrd/hello.elf"),
    ]);

    let config = NanvixImageConfig::from_annotations(&labels).unwrap();
    assert_eq!(config.initrd_path, "/initrd/hello.elf");
    assert!(config.initrd_args.is_empty());
    assert!(config.ramfs_root.is_none());
    assert_eq!(config.arch, "x86");
    assert!(config.version.is_none());
}

#[test]
fn not_nanvix_image() {
    let labels = make_labels(&[("other.label", "value")]);
    assert!(NanvixImageConfig::from_annotations(&labels).is_none());
}

#[test]
fn wrong_os() {
    let labels = make_labels(&[
        (annotations::OS, "linux"),
        (annotations::INITRD_PATH, "/initrd/app.elf"),
    ]);
    assert!(NanvixImageConfig::from_annotations(&labels).is_none());
}

#[test]
fn missing_initrd_path() {
    let labels = make_labels(&[(annotations::OS, "nanvix")]);
    assert!(NanvixImageConfig::from_annotations(&labels).is_none());
}

#[test]
fn empty_ramfs_root_treated_as_none() {
    let labels = make_labels(&[
        (annotations::OS, "nanvix"),
        (annotations::INITRD_PATH, "/initrd/app.elf"),
        (annotations::RAMFS_ROOT, ""),
    ]);

    let config = NanvixImageConfig::from_annotations(&labels).unwrap();
    assert!(config.ramfs_root.is_none());
}

/// A spec without Nanvix annotations, as `ctr run` writes on Windows, gets its configuration from
/// the `com.nanvix.*` variables of its environment, over which Nanvix annotations take precedence.
#[test]
fn from_oci_spec_falls_back_on_environment() {
    let mut process: Process = Process::default();
    process.set_env(Some(vec![
        "PATH=/bin".to_string(),
        "com.nanvix.os=nanvix".to_string(),
        "com.nanvix.initrd.path=/initrd/env.elf".to_string(),
        "com.nanvix.ramfs.root=/ramfs".to_string(),
    ]));
    let mut spec: Spec = Spec::default();
    spec.set_process(Some(process));
    spec.set_annotations(Some(make_labels(&[("org.opencontainers.image.title", "app")])));
    let config = NanvixImageConfig::from_oci_spec(&spec).expect("no configuration from env");
    assert_eq!(config.initrd_path, "/initrd/env.elf");
    assert_eq!(config.ramfs_root, Some("/ramfs".to_string()));

    spec.set_annotations(Some(make_labels(&[
        (annotations::OS, "nanvix"),
        (annotations::INITRD_PATH, "/initrd/app.elf"),
    ])));
    let config = NanvixImageConfig::from_oci_spec(&spec).expect("no configuration");
    assert_eq!(config.initrd_path, "/initrd/app.elf");
    assert!(config.ramfs_root.is_none(), "annotations merged with the environment");
}
