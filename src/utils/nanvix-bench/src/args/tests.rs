// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::Args;
use ::std::path::Path;

#[test]
fn parse_rejects_zero_payload_size() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-socket".to_string(),
        "-payload-size".to_string(),
        "0".to_string(),
    ];

    let error: anyhow::Error = match Args::parse(args) {
        Ok(_) => panic!("expected zero payload size to be rejected"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("positive integer"), "unexpected error: {error}");
}

#[test]
fn parse_accepts_warm_start_vmm_payload_size_override() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-vmm".to_string(),
        "-payload-size".to_string(),
        "4096".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected warm-start-vmm payload size to parse");

    assert_eq!(args.payload_size_override(), Some(4096));
}

#[test]
fn parse_accepts_cold_start_uvm() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "cold-start-uvm".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected cold-start-uvm to parse");

    assert!(matches!(args.benchmark(), super::BenchmarkFlavour::ColdStartUvm));
}

#[test]
fn parse_accepts_syscall_bench() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "syscall-bench".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected syscall-bench to parse");

    assert!(matches!(args.benchmark(), super::BenchmarkFlavour::SyscallBench));
}

#[test]
fn parse_accepts_warm_start_gateway_payload_size_override() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-gateway".to_string(),
        "-payload-size".to_string(),
        "4096".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected warm-start-gateway payload size to parse");

    assert_eq!(args.payload_size_override(), Some(4096));
}

#[test]
fn parse_accepts_warm_start_socket_payload_size_override() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-socket".to_string(),
        "-payload-size".to_string(),
        "4096".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected warm-start-socket payload size to parse");

    assert_eq!(args.payload_size_override(), Some(4096));
}

#[test]
fn parse_keeps_warm_start_socket_payload_size_override_empty_when_omitted() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-socket".to_string(),
    ];

    let args: Args = Args::parse(args).expect("expected warm-start-socket to parse");

    assert_eq!(args.payload_size_override(), None);
}

#[test]
fn parse_rejects_too_small_warm_start_vmm_payload_size() {
    let args: Vec<String> = vec![
        "nanvix-bench".to_string(),
        "-benchmark".to_string(),
        "warm-start-vmm".to_string(),
        "-payload-size".to_string(),
        "2".to_string(),
    ];

    let error: anyhow::Error = match Args::parse(args) {
        Ok(_) => panic!("expected too-small warm-start-vmm payload size to be rejected"),
        Err(error) => error,
    };

    assert!(error.to_string().contains(">= 4"), "unexpected error: {error}");
}

#[test]
fn parse_makes_environment_warnings_fatal_only_with_strict() {
    let args: Vec<String> = ["nanvix-bench", "-benchmark", "boot-time", "-strict"]
        .map(String::from)
        .to_vec();

    let strict: Args = Args::parse(args.clone()).expect("expected -strict to parse");
    let advisory: Args = Args::parse(args[..3].to_vec()).expect("expected boot-time to parse");

    assert!(strict.strict() && !advisory.strict());
}

#[test]
fn parse_accepts_counters_for_every_benchmark() {
    let benchmarks: [&str; 10] = [
        "boot-time",
        "cold-start",
        "cold-start-uvm",
        "density",
        "snapshot-restore",
        "syscall-bench",
        "vfs-bench",
        "warm-start-gateway",
        "warm-start-vmm",
        "warm-start-socket",
    ];

    for benchmark in benchmarks {
        let args: Vec<String> = ["nanvix-bench", "-benchmark", benchmark, "-counters"]
            .map(String::from)
            .to_vec();

        let given: Args = Args::parse(args.clone())
            .unwrap_or_else(|error| panic!("{benchmark} rejected -counters: {error}"));
        let omitted: Args = Args::parse(args[..3].to_vec())
            .unwrap_or_else(|error| panic!("{benchmark} failed to parse: {error}"));

        assert!(given.counters() && !omitted.counters(), "{benchmark} mistook -counters");
    }
}

#[test]
fn parse_accepts_bin_directory_only_when_given() {
    let args: Vec<String> = [
        "nanvix-bench",
        "-benchmark",
        "boot-time",
        "-bin-dir",
        "base/bin",
    ]
    .map(String::from)
    .to_vec();

    let given: Args = Args::parse(args.clone()).expect("expected -bin-dir to parse");
    let omitted: Args = Args::parse(args[..3].to_vec()).expect("expected boot-time to parse");

    assert_eq!(given.bin_directory(), Some(Path::new("base/bin")));
    assert_eq!(omitted.bin_directory(), None);
}

#[test]
fn parse_accepts_density_vm_count() {
    let args: Vec<String> = ["nanvix-bench", "-benchmark", "density", "-vms", "8"]
        .map(String::from)
        .to_vec();

    let args: Args = Args::parse(args).expect("expected density VM count to parse");

    assert!(matches!(args.benchmark(), super::BenchmarkFlavour::Density));
    assert_eq!(args.vm_count(), 8);
}

#[test]
fn parse_rejects_invalid_vm_counts() {
    let cases: [(&str, &str, &str); 2] = [
        ("density", "0", "positive integer"),
        ("cold-start", "8", "does not accept -vms"),
    ];

    for (benchmark, vm_count, reason) in cases {
        let args: Vec<String> = ["nanvix-bench", "-benchmark", benchmark, "-vms", vm_count]
            .map(String::from)
            .to_vec();

        let error: anyhow::Error = match Args::parse(args) {
            Ok(_) => panic!("expected -vms {vm_count} to be rejected for {benchmark}"),
            Err(error) => error,
        };

        assert!(error.to_string().contains(reason), "unexpected error: {error}");
    }
}
