// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    parse_args,
    Action,
};

/// Builds the command line of the shim from its arguments.
fn command_line(args: &[&str]) -> Vec<String> {
    std::iter::once("containerd-shim-nanvix-v1")
        .chain(args.iter().copied())
        .map(String::from)
        .collect()
}

/// The flags and actions with which containerd starts and deletes a shim are accepted.
#[test]
fn parse_args_accepts_containerd_invocations() {
    let common: [&str; 8] = [
        "-namespace",
        "default",
        "-address",
        "/run/containerd/containerd.sock",
        "-publish-binary",
        "/usr/bin/containerd",
        "-id",
        "c1",
    ];

    let start: Vec<String> = command_line(&[&common[..], &["-debug", "start"]].concat());
    match parse_args(&start).expect("start invocation rejected") {
        Action::Start(args) => {
            assert_eq!(args.namespace, "default");
            assert_eq!(args.address, "/run/containerd/containerd.sock");
            assert_eq!(args.publish_binary, "/usr/bin/containerd");
            assert_eq!(args.id, "c1");
            assert!(args.debug);
        },
        action => panic!("unexpected action: {action:?}"),
    }

    let delete: Vec<String> = command_line(&[&common[..], &["-bundle", "/b", "delete"]].concat());
    match parse_args(&delete).expect("delete invocation rejected") {
        Action::Delete(args) => assert_eq!(args.bundle, "/b"),
        action => panic!("unexpected action: {action:?}"),
    }

    let run: Vec<String> = command_line(&[&common[..], &["-socket", "unix:///s"]].concat());
    match parse_args(&run).expect("run invocation rejected") {
        Action::Run(args) => assert_eq!(args.socket, "unix:///s"),
        action => panic!("unexpected action: {action:?}"),
    }
}

/// `-info`, with which containerd queries the runtime information, is a command-like flag.
#[test]
fn parse_args_recognizes_info() {
    let action: Action = parse_args(&command_line(&["-info"])).expect("-info rejected");
    assert!(matches!(action, Action::Info), "unexpected action: {action:?}");
}

/// Malformed command lines are rejected instead of starting the ttrpc server.
#[test]
fn parse_args_rejects_malformed_command_lines() {
    for args in [
        &["-unknown"][..],
        &["-id"][..],
        &["-socket", "unix:///s", "serve"][..],
        &["start", "delete"][..],
    ] {
        assert!(parse_args(&command_line(args)).is_err(), "{args:?} accepted");
    }
}
