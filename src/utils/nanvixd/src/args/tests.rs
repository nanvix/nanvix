// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::nanvix::sandbox_config::{
    HostAction,
    Transport,
};
use ::std::path::{
    Path,
    PathBuf,
};
use ::tempfile::TempDir;

fn argv(extras: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = vec!["nanvixd".to_string()];
    for s in extras {
        v.push((*s).to_string());
    }
    v
}

///
/// Writes a configuration file named `nanvixd.toml` to a directory and returns its path.
///
fn write_config_file(directory: &TempDir, contents: &str) -> String {
    let config_path: PathBuf = directory.path().join("nanvixd.toml");
    ::std::fs::write(&config_path, contents).expect("failed to write configuration file");
    config_path.to_string_lossy().into_owned()
}

#[test]
fn log_to_stdout_defaults_to_false() {
    let args = Args::parse(argv(&["--", "/bin/foo"])).expect("parse");
    assert!(!args.log_to_stdout());
}

#[test]
fn log_to_stdout_flag_sets_true() {
    let args = Args::parse(argv(&["-log-to-stdout", "--", "/bin/foo"])).expect("parse");
    assert!(args.log_to_stdout());
}

#[test]
fn log_to_stdout_composes_with_interactive_mode() {
    let args = Args::parse(argv(&["-log-to-stdout", "--", "/bin/foo", "arg1"])).expect("parse");
    assert!(args.log_to_stdout());
    assert!(args.interactive_mode());
    assert_eq!(args.program_name(), Some("/bin/foo"));
}

#[test]
fn log_to_stdout_and_log_dir_are_mutually_exclusive() {
    let err = Args::parse(argv(&[
        "-log-to-stdout",
        "-log-dir",
        "/tmp/somewhere",
        "--",
        "/bin/foo",
    ]))
    .expect_err("parse should fail when both -log-to-stdout and -log-dir are provided");
    let msg = format!("{err}");
    assert!(msg.contains(Args::OPT_LOG_TO_STDOUT), "unexpected error: {msg}");
    assert!(msg.contains(Args::OPT_LOG_DIRECTORY), "unexpected error: {msg}");
}

#[test]
fn log_dir_alone_is_accepted() {
    let args = Args::parse(argv(&["-log-dir", "/tmp/somewhere", "--", "/bin/foo"])).expect("parse");
    assert!(!args.log_to_stdout());
    assert_eq!(args.log_directory(), "/tmp/somewhere");
}

#[test]
fn parses_http_mode_with_sockaddr() {
    let args = Args::parse(argv(&["-http-addr", "127.0.0.1:9999"])).expect("parse");
    assert_eq!(args.http_sockaddr(), Some("127.0.0.1:9999"));
    assert!(!args.interactive_mode());
    assert_eq!(args.program_name(), None);
}

#[test]
fn parses_interactive_mode() {
    let args = Args::parse(argv(&["--", "/bin/foo", "arg1"])).expect("parse");
    assert_eq!(args.http_sockaddr(), None);
    assert!(args.interactive_mode());
    assert_eq!(args.program_name(), Some("/bin/foo"));
}

#[test]
fn rejects_both_http_and_interactive() {
    let res = Args::parse(argv(&["-http-addr", "127.0.0.1:9999", "--", "/bin/foo"]));
    assert!(res.is_err(), "expected error when both modes are set");
    let msg: String = format!("{:#}", res.err().unwrap());
    assert!(msg.contains("cannot use both HTTP mode"), "unexpected error: {msg}");
}

#[test]
fn rejects_neither_http_nor_interactive() {
    let res = Args::parse(argv(&[]));
    assert!(res.is_err(), "expected error when no mode is set");
    let msg: String = format!("{:#}", res.err().unwrap());
    assert!(msg.contains("must specify either HTTP mode"), "unexpected error: {msg}");
}

#[test]
fn parses_gateway_sockaddr_flag() {
    let args = Args::parse(argv(&[
        "-http-addr",
        "127.0.0.1:9999",
        "-gateway-sockaddr",
        "/tmp/test-gw.sock",
    ]))
    .expect("parse");
    assert_eq!(args.gateway_sockaddr(), Some("/tmp/test-gw.sock"));
}

#[test]
fn gateway_sockaddr_is_none_when_unset() {
    let args = Args::parse(argv(&["-http-addr", "127.0.0.1:9999"])).expect("parse");
    assert_eq!(args.gateway_sockaddr(), None);
}

#[test]
fn rejects_gateway_sockaddr_without_value() {
    let res = Args::parse(argv(&["-gateway-sockaddr"]));
    assert!(res.is_err(), "expected error when -gateway-sockaddr has no value");
    let msg: String = format!("{:#}", res.err().unwrap());
    assert!(msg.contains("missing value for: -gateway-sockaddr"), "unexpected error: {msg}");
}

#[test]
fn allow_host_builds_allowlist_filter() {
    let args = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "1.2.3.4",
        "-allow-host",
        "10.0.0.0/8",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let filter = args.host_filter();
    assert!(filter.permits([1, 2, 3, 4]));
    assert!(filter.permits([10, 9, 8, 7]));
    assert!(!filter.permits([8, 8, 8, 8]));
}

#[test]
fn block_host_builds_blocklist_filter() {
    let args = Args::parse(argv(&[
        "-allow-host-networking",
        "-block-host",
        "8.8.8.8",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let filter = args.host_filter();
    assert!(!filter.permits([8, 8, 8, 8]));
    assert!(filter.permits([1, 2, 3, 4]));
}

#[test]
fn allow_and_block_host_compose_with_deny_precedence() {
    let allow_first = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "10.0.0.0/8",
        "-block-host",
        "10.0.0.1",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let block_first = Args::parse(argv(&[
        "-allow-host-networking",
        "-block-host",
        "10.0.0.1",
        "-allow-host",
        "10.0.0.0/8",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    for args in [&allow_first, &block_first] {
        let filter = args.host_filter();
        assert_eq!(filter.default_action(), HostAction::Deny);
        assert!(!filter.permits([10, 0, 0, 1]));
        assert!(filter.permits([10, 0, 0, 2]));
        assert!(!filter.permits([8, 8, 8, 8]));
        // Without -allow-dns, the allowlist denies DNS like any other destination.
        assert!(!filter.permits_connection([8, 8, 8, 8], 53));
        assert!(!filter.permits_connection([10, 0, 0, 1], 53));
    }
    assert_eq!(allow_first.host_filter(), block_first.host_filter());
}

#[test]
fn rejects_invalid_block_host_entry_with_allow_host() {
    let res = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "1.2.3.4",
        "-block-host",
        "8.8.8.8/40",
        "--",
        "/bin/foo",
    ]));
    let msg: String = format!("{:#}", res.expect_err("expected invalid-entry error"));
    assert!(msg.contains(Args::OPT_BLOCK_HOST), "unexpected error: {msg}");
    assert!(msg.contains("8.8.8.8/40"), "unexpected error: {msg}");
}

#[test]
fn host_filter_requires_networking_enabled() {
    let res = Args::parse(argv(&["-allow-host", "1.2.3.4", "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains(Args::OPT_ALLOW_HOST_NETWORKING), "unexpected error: {msg}");
}

#[test]
fn rejects_invalid_host_entry() {
    let res = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "not-an-ip",
        "--",
        "/bin/foo",
    ]));
    let msg: String = format!("{:#}", res.expect_err("expected invalid-entry error"));
    assert!(msg.contains("invalid"), "unexpected error: {msg}");
}

#[test]
fn host_filter_defaults_to_allow_all() {
    let args = Args::parse(argv(&["-allow-host-networking", "--", "/bin/foo"])).expect("parse");
    assert_eq!(args.host_filter(), HostFilter::allow_all());
}

#[test]
fn host_rules_name_transports_and_ports() {
    let args = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "tcp:127.0.0.1:8080",
        "-block-host",
        "udp:10.0.0.0/8",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let filter = args.host_filter();
    assert!(filter.permits_endpoint(Some(Transport::Tcp), [127, 0, 0, 1], 8080));
    assert!(!filter.permits_endpoint(Some(Transport::Tcp), [127, 0, 0, 1], 8081));
    assert!(!filter.permits_endpoint(Some(Transport::Udp), [127, 0, 0, 1], 8080));
    assert_eq!(filter.deny_rules(), [HostRule::parse("udp:10.0.0.0/8").expect("valid rule")]);
}

#[test]
fn rejects_host_rule_with_port_zero() {
    for option in [Args::OPT_ALLOW_HOST, Args::OPT_BLOCK_HOST] {
        let res = Args::parse(argv(&[
            "-allow-host-networking",
            option,
            "tcp:127.0.0.1:0",
            "--",
            "/bin/foo",
        ]));
        let msg: String = format!("{:#}", res.expect_err("expected invalid-entry error"));
        assert!(msg.contains(option), "unexpected error: {msg}");
        assert!(msg.contains(HostRule::SYNTAX), "unexpected error: {msg}");
    }
}

#[test]
fn host_rules_name_ipv6_destinations_in_brackets() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String =
        write_config_file(&tmp_dir, "block_hosts = [\"[2001:db8:bad::/48]\"]\n");
    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        "-allow-host-networking",
        "-allow-host",
        "tcp:[::1]:8080",
        "-allow-host",
        "[2001:db8::/32]",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let filter = args.host_filter();
    let ipv6 = |addr: &str| -> ::std::net::Ipv6Addr { addr.parse().expect(addr) };
    assert!(filter.permits_endpoint(Some(Transport::Tcp), ipv6("::1"), 8080));
    assert!(!filter.permits_endpoint(Some(Transport::Tcp), ipv6("::1"), 8081));
    assert!(filter.permits(ipv6("2001:db8::1")));
    assert!(!filter.permits(ipv6("2001:db8:bad::1")));
    // An IPv6 address needs brackets, since its colons would end it otherwise.
    for option in [Args::OPT_ALLOW_HOST, Args::OPT_BLOCK_HOST] {
        let res = Args::parse(argv(&["-allow-host-networking", option, "::1", "--", "/bin/foo"]));
        let msg: String = format!("{:#}", res.expect_err("expected invalid-entry error"));
        assert!(msg.contains(HostRule::SYNTAX), "unexpected error: {msg}");
    }
}

#[test]
fn allow_dns_enables_dns_exception() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(
        &tmp_dir,
        "allow_host_networking = true\nallow_hosts = [\"tcp:1.1.1.1:443\"]\nallow_dns = true\n",
    );
    let from_command_line = Args::parse(argv(&[
        "-allow-host-networking",
        "-allow-host",
        "tcp:1.1.1.1:443",
        "-allow-dns",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let from_config_file =
        Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"])).expect("parse");
    for args in [&from_command_line, &from_config_file] {
        let filter = args.host_filter();
        assert!(filter.allows_dns());
        assert!(filter.permits_endpoint(Some(Transport::Tcp), [8, 8, 8, 8], 53));
        assert!(filter.permits_endpoint(Some(Transport::Udp), [8, 8, 8, 8], 53));
        assert!(!filter.permits_endpoint(None, [8, 8, 8, 8], 53));
        assert!(!filter.permits_connection([1, 1, 1, 1], 80));
    }
}

#[test]
fn allow_dns_requires_networking_enabled() {
    let res = Args::parse(argv(&["-allow-dns", "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains(Args::OPT_ALLOW_DNS), "unexpected error: {msg}");
    assert!(msg.contains(Args::OPT_ALLOW_HOST_NETWORKING), "unexpected error: {msg}");

    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(&tmp_dir, "allow_dns = true\n");
    let res = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains("allow_dns"), "unexpected error: {msg}");
}

#[test]
fn bin_dir_defaults_to_executable_directory() {
    let args = Args::parse(argv(&["--", "/bin/foo"])).expect("parse");
    let executable_path: PathBuf =
        ::std::env::current_exe().expect("failed to get current executable path");
    let expected: &Path = executable_path
        .parent()
        .expect("current executable has no parent directory");
    assert_eq!(Path::new(args.binary_directory()), expected);
}

#[test]
fn bin_dir_flag_overrides_default() {
    let args =
        Args::parse(argv(&["-bin-dir", "/opt/nanvix/bin", "--", "/bin/foo"])).expect("parse");
    assert_eq!(args.binary_directory(), "/opt/nanvix/bin");
}

#[test]
fn config_file_sets_options() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(
        &tmp_dir,
        "http_addr = \"127.0.0.1:9999\"\nbin_dir = \"bin\"\nconsole_file = \
         \"console.log\"\nkernel_args = \"snapshot\"\nallow_host_networking = true\nlog_to_stdout \
         = true\n",
    );

    let args = Args::parse(argv(&["-config", &config_path])).expect("parse");
    assert_eq!(args.config_path(), Some(config_path.as_str()));
    assert_eq!(args.http_sockaddr(), Some("127.0.0.1:9999"));
    assert!(!args.interactive_mode());
    assert_eq!(Path::new(args.binary_directory()), tmp_dir.path().join("bin"));
    assert_eq!(args.console_file().map(PathBuf::from), Some(tmp_dir.path().join("console.log")));
    assert_eq!(args.kernel_args(), Some("snapshot"));
    assert!(args.networking_mode().is_enabled());
    assert!(args.log_to_stdout());
}

#[test]
fn command_line_overrides_config_file() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(
        &tmp_dir,
        "http_addr = \"127.0.0.1:9999\"\nbin_dir = \"bin\"\nkernel_args = \"snapshot\"\n",
    );

    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        "-http-addr",
        "127.0.0.1:8888",
        "-bin-dir",
        "/opt/nanvix/bin",
        "-kernel-args",
        "debug",
    ]))
    .expect("parse");
    assert_eq!(args.http_sockaddr(), Some("127.0.0.1:8888"));
    assert_eq!(args.binary_directory(), "/opt/nanvix/bin");
    assert_eq!(args.kernel_args(), Some("debug"));
}

#[test]
fn interactive_mode_overrides_config_file_http_addr() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(&tmp_dir, "http_addr = \"127.0.0.1:9999\"\n");

    let args = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"])).expect("parse");
    assert!(args.interactive_mode());
    assert_eq!(args.http_sockaddr(), None);
}

#[test]
fn command_line_log_destination_overrides_config_file() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(&tmp_dir, "log_dir = \"logs\"\n");
    let args = Args::parse(argv(&["-config", &config_path, "-log-to-stdout", "--", "/bin/foo"]))
        .expect("parse");
    assert!(args.log_to_stdout());

    let config_path: String = write_config_file(&tmp_dir, "log_to_stdout = true\n");
    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        "-log-dir",
        "/tmp/somewhere",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    assert!(!args.log_to_stdout());
    assert_eq!(args.log_directory(), "/tmp/somewhere");
}

#[test]
fn config_file_and_command_line_host_rules_accumulate() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(
        &tmp_dir,
        "allow_hosts = [\"10.0.0.0/8\"]\nblock_hosts = [\"10.0.0.1\"]\n",
    );

    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        "-allow-host-networking",
        "-allow-host",
        "192.168.0.0/16",
        "-block-host",
        "10.0.0.2",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    let filter = args.host_filter();
    assert!(filter.permits([10, 0, 0, 3]));
    assert!(filter.permits([192, 168, 1, 1]));
    assert!(!filter.permits([10, 0, 0, 1]));
    assert!(!filter.permits([10, 0, 0, 2]));
    assert!(!filter.permits([8, 8, 8, 8]));
}

#[test]
fn config_file_host_rules_require_networking_enabled() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(&tmp_dir, "allow_hosts = [\"10.0.0.0/8\"]\n");

    let res = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains("allow_host_networking"), "unexpected error: {msg}");
}

#[test]
fn config_file_sets_cpu_mask() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    ::std::fs::write(tmp_dir.path().join("hwloc.json"), r#"{"nanvixd_core_str": "2-3"}"#)
        .expect("failed to write hwloc file");
    let config_path: String = write_config_file(&tmp_dir, "hwloc = \"hwloc.json\"\n");

    let args = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"])).expect("parse");
    assert_eq!(args.cpu_mask(), Some("2-3"));
}

#[test]
fn rejects_config_without_value() {
    let res = Args::parse(argv(&["-config"]));
    let msg: String = format!("{:#}", res.expect_err("expected missing-value error"));
    assert!(msg.contains("missing value for: -config"), "unexpected error: {msg}");
}

/// Returns the access, the host directory, and the guest directory of each host mount of `args`.
fn host_mounts(args: &Args) -> Vec<(MountAccess, PathBuf, String)> {
    args.host_mounts()
        .iter()
        .map(|mount| {
            let host_directory: PathBuf = mount.host_directory().to_path_buf();
            (mount.access(), host_directory, mount.guest_directory().to_string())
        })
        .collect()
}

/// Creates a directory named `name` in `tmp_dir` and returns its path.
fn create_directory(tmp_dir: &TempDir, name: &str) -> String {
    let path: PathBuf = tmp_dir.path().join(name);
    ::std::fs::create_dir(&path).expect("failed to create directory");
    path.to_string_lossy().into_owned()
}

#[test]
fn host_mounts_follow_mount_shorthand() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let root: String = create_directory(&tmp_dir, "root");
    let data: String = create_directory(&tmp_dir, "data");
    let nested: String = create_directory(&tmp_dir, "nested");

    let args = Args::parse(argv(&[
        "-host-mount",
        "ro",
        &data,
        "/mnt//data/",
        "-mount",
        &root,
        "-host-mount",
        "rw",
        &nested,
        "/mnt/data/nested",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    assert_eq!(
        host_mounts(&args),
        [
            (MountAccess::ReadWrite, PathBuf::from(root), "/mnt".to_string()),
            (MountAccess::ReadOnly, PathBuf::from(data), "/mnt/data".to_string()),
            (MountAccess::ReadWrite, PathBuf::from(nested), "/mnt/data/nested".to_string()),
        ]
    );
}

#[test]
fn rejects_invalid_host_mounts() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let host: String = create_directory(&tmp_dir, "host");
    let missing: String = tmp_dir
        .path()
        .join("missing")
        .to_string_lossy()
        .into_owned();
    let cases: [(Vec<&str>, &str); 8] = [
        (vec!["-host-mount", "ro", &host], "missing values for: -host-mount"),
        (vec!["-host-mount", "RO", &host, "/mnt", "--", "foo"], "invalid host mount access"),
        (vec!["-host-mount", "ro", &host, "/tmp", "--", "foo"], "invalid guest directory"),
        (vec!["-host-mount", "ro", &host, "/mnt/..", "--", "foo"], "invalid guest directory"),
        // Windows hosts would take a colon for a drive or a stream.
        (vec!["-host-mount", "ro", &host, "/mnt/C:share", "--", "foo"], "invalid guest directory"),
        (vec!["-host-mount", "ro", &host, "/mnt/a/b:c", "--", "foo"], "invalid guest directory"),
        (
            vec!["-host-mount", "ro", &missing, "/mnt", "--", "foo"],
            "mount directory does not exist",
        ),
        (
            vec![
                "-mount",
                &host,
                "-host-mount",
                "ro",
                &host,
                "/mnt/",
                "--",
                "foo",
            ],
            "host mounts share the guest directory /mnt",
        ),
    ];
    for (options, expected) in cases {
        let res = Args::parse(argv(&options));
        let msg: String = format!("{:#}", res.expect_err("expected invalid host mount"));
        assert!(msg.contains(expected), "unexpected error for {options:?}: {msg}");
    }
}

/// Guest directories compare as hostfsd compares names, so on Windows, which ignores case, two
/// that differ only in case are the same one.
#[test]
fn host_mounts_share_guest_directories_that_hostfsd_cannot_tell_apart() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let host: String = create_directory(&tmp_dir, "host");
    let res = Args::parse(argv(&[
        "-host-mount",
        "ro",
        &host,
        "/mnt/data",
        "-host-mount",
        "rw",
        &host,
        "/mnt/DATA",
        "--",
        "foo",
    ]));
    assert_eq!(res.is_err(), cfg!(windows));
}

#[test]
fn config_file_and_command_line_host_mounts_accumulate() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let share: String = create_directory(&tmp_dir, "share");
    let data: String = create_directory(&tmp_dir, "data");
    let out: String = create_directory(&tmp_dir, "out");
    let config_path: String = write_config_file(
        &tmp_dir,
        "mount = \"share\"\nhost_mounts = [{ access = \"ro\", host_dir = \"data\", guest_dir = \
         \"/mnt/data\" }]\n",
    );

    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        "-host-mount",
        "rw",
        &out,
        "/mnt/out",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    assert_eq!(
        host_mounts(&args),
        [
            (MountAccess::ReadWrite, PathBuf::from(&share), "/mnt".to_string()),
            (MountAccess::ReadOnly, PathBuf::from(&data), "/mnt/data".to_string()),
            (MountAccess::ReadWrite, PathBuf::from(&out), "/mnt/out".to_string()),
        ]
    );

    // `-mount` is a single option, which overrides the `mount` key.
    let args = Args::parse(argv(&["-config", &config_path, "-mount", &out, "--", "/bin/foo"]))
        .expect("parse");
    assert_eq!(
        host_mounts(&args),
        [
            (MountAccess::ReadWrite, PathBuf::from(&out), "/mnt".to_string()),
            (MountAccess::ReadOnly, PathBuf::from(&data), "/mnt/data".to_string()),
        ]
    );
}

#[test]
fn allow_ingress_selects_the_ingress_policy() {
    let args = Args::parse(argv(&["-allow-host-networking", "--", "/bin/foo"])).expect("parse");
    assert_eq!(args.host_ingress(), HostIngress::Deny, "the guest should expose no endpoint");
    for (mode, ingress) in [
        ("deny", HostIngress::Deny),
        ("loopback", HostIngress::Loopback),
        ("any", HostIngress::Any),
    ] {
        let args = Args::parse(argv(&[
            "-allow-host-networking",
            Args::OPT_ALLOW_INGRESS,
            mode,
            "--",
            "/bin/foo",
        ]))
        .expect("parse");
        assert_eq!(args.host_ingress(), ingress, "{mode}");
    }
}

#[test]
fn allow_ingress_rejects_unknown_modes() {
    let res = Args::parse(argv(&[
        "-allow-host-networking",
        Args::OPT_ALLOW_INGRESS,
        "all",
        "--",
        "/bin/foo",
    ]));
    let msg: String = format!("{:#}", res.expect_err("expected invalid-mode error"));
    assert!(msg.contains(Args::OPT_ALLOW_INGRESS), "unexpected error: {msg}");
    assert!(msg.contains(HostIngress::SYNTAX), "unexpected error: {msg}");

    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String =
        write_config_file(&tmp_dir, "allow_host_networking = true\nallow_ingress = \"all\"\n");
    let res = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected invalid-mode error"));
    assert!(msg.contains("allow_ingress"), "unexpected error: {msg}");
}

#[test]
fn allow_ingress_requires_networking_enabled() {
    let res = Args::parse(argv(&[Args::OPT_ALLOW_INGRESS, "loopback", "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains(Args::OPT_ALLOW_INGRESS), "unexpected error: {msg}");
    assert!(msg.contains(Args::OPT_ALLOW_HOST_NETWORKING), "unexpected error: {msg}");

    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String = write_config_file(&tmp_dir, "allow_ingress = \"loopback\"\n");
    let res = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"]));
    let msg: String = format!("{:#}", res.expect_err("expected requires-networking error"));
    assert!(msg.contains("allow_ingress"), "unexpected error: {msg}");
}

#[test]
fn command_line_ingress_policy_overrides_config_file() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let config_path: String =
        write_config_file(&tmp_dir, "allow_host_networking = true\nallow_ingress = \"loopback\"\n");
    let args = Args::parse(argv(&["-config", &config_path, "--", "/bin/foo"])).expect("parse");
    assert_eq!(args.host_ingress(), HostIngress::Loopback);

    let args = Args::parse(argv(&[
        "-config",
        &config_path,
        Args::OPT_ALLOW_INGRESS,
        "deny",
        "--",
        "/bin/foo",
    ]))
    .expect("parse");
    assert_eq!(args.host_ingress(), HostIngress::Deny);
}

/// Denied paths are normalized and accumulate, and each must lie in or above a host mount.
#[test]
fn denied_paths_lie_in_or_above_host_mounts() {
    let tmp_dir: TempDir = TempDir::new().expect("failed to create temp dir");
    let data: String = create_directory(&tmp_dir, "data");
    let mount: [&str; 4] = ["-host-mount", "ro", &data, "/mnt/data"];
    let denied: [&str; 4] = ["-host-deny", "/mnt/data/a", "-host-deny", "/mnt//"];
    let args = Args::parse(argv(&[&mount[..], &denied, &["--", "foo"]].concat())).expect("parse");
    let paths: Vec<&str> = args
        .denied_paths()
        .iter()
        .map(DeniedPath::guest_path)
        .collect();
    assert_eq!(paths, ["/mnt/data/a", "/mnt"]);

    let cases: [(Vec<&str>, &str); 4] = [
        (vec!["-host-deny"], "missing value for: -host-deny"),
        (vec!["-host-deny", "/srv", "--", "foo"], "invalid denied path"),
        (vec!["-host-deny", "/mnt/a:b", "--", "foo"], "invalid denied path"),
        (
            [&mount[..], &["-host-deny", "/mnt/dat", "--", "foo"]].concat(),
            "denied path neither in nor above a host mount: /mnt/dat",
        ),
    ];
    for (options, expected) in cases {
        let res = Args::parse(argv(&options));
        let msg: String = format!("{:#}", res.expect_err("expected invalid denied path"));
        assert!(msg.contains(expected), "unexpected error for {options:?}: {msg}");
    }
}
