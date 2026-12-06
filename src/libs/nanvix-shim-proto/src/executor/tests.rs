// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::start_response;

/// The reply to `start` announces the version of the task API that the shim serves, without which
/// containerd calls `containerd.task.v2.Task`. Windows named pipe addresses hold backslashes,
/// which must be escaped.
#[test]
fn start_response_announces_task_api_version() {
    for address in [
        "unix:///run/containerd/s/0123",
        r"\\.\pipe\containerd-shim-0123-pipe",
    ] {
        let response: serde_json::Value = serde_json::from_str(&start_response(address)).unwrap();
        assert_eq!(response["version"], containerd_shim_protos::TASK_API_VERSION);
        assert_eq!(response["address"], address);
        assert_eq!(response["protocol"], "ttrpc");
    }
}
