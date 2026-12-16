// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    PendingSgPull,
    SgBulkRegistry,
    SgPull,
    SgSegmentRange,
    forward_frame,
    get_stderr_writer,
    receive_frame,
};
use crate::vmm::{
    ShutdownRequest,
    ShutdownRequested,
};
use ::anyhow::{
    Result as AnyResult,
    anyhow,
};
use ::std::{
    env,
    fs,
    fs::Metadata,
    io::Write,
    path::PathBuf,
    sync::mpsc::RecvTimeoutError,
    thread,
    time::{
        Duration,
        SystemTime,
        UNIX_EPOCH,
    },
};
use ::sys::ipc::{
    IkcFrame,
    Message,
};
use ::tokio::{
    runtime::{
        Builder,
        EnterGuard,
        Handle,
        Runtime,
    },
    sync::mpsc::{
        self,
        Receiver,
        Sender,
    },
};

/// Maximum time to wait for a vCPU thread to stop waiting on a channel.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Time during which a vCPU thread is checked to keep waiting on a channel.
const WAIT_PERIOD: Duration = Duration::from_millis(100);

/// First transfer identifier of the registries of the tests, as for 256 MiB of guest memory.
const FIRST_TRANSFER_ID: u32 = 0x1000_0000;

fn unique_log_path(suffix: &str) -> AnyResult<(String, PathBuf)> {
    let mut path: PathBuf = env::temp_dir();
    let nanos: u128 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| anyhow!("failed to compute timestamp (error={:?})", error))?
        .as_nanos();
    let file_name: String = format!("nanvix-uservm-{suffix}-{nanos}.log");
    path.push(&file_name);
    Ok((path.to_string_lossy().into_owned(), path))
}

#[test]
fn get_stderr_writer_creates_target_file() -> AnyResult<()> {
    let (path_str, path_buf): (String, PathBuf) = unique_log_path("stderr")?;

    {
        let mut writer: Box<dyn Write + Send> = get_stderr_writer(Some(path_str.clone()))?;
        writer.write_all(b"hello stderr")?;
        writer.flush()?;
    }

    let metadata: Metadata = fs::metadata(&path_buf)?;
    assert!(metadata.is_file(), "expected log path to be a regular file");
    assert!(metadata.len() >= b"hello stderr".len() as u64, "log file is unexpectedly empty");

    fs::remove_file(path_buf).ok();
    Ok(())
}

#[test]
fn get_stderr_writer_errors_when_directory_missing() {
    let nanos: u128 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("timestamp")
        .as_nanos();
    let mut file_path: PathBuf = env::temp_dir();
    file_path.push(format!("nanvix-uservm-missing-{nanos}"));
    file_path.push("stderr.log");

    let result: AnyResult<Box<dyn Write + Send>> =
        get_stderr_writer(Some(file_path.to_string_lossy().into_owned()));
    assert!(result.is_err(), "expected failure when parent directory does not exist");
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_recognises_canonical_prefix() {
    use super::is_windows_named_pipe;
    assert!(is_windows_named_pipe(r"\\.\pipe\foo"));
    assert!(is_windows_named_pipe(r"\\.\pipe\containerd-shim-abc"));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_recognises_long_path_prefix() {
    use super::is_windows_named_pipe;
    assert!(is_windows_named_pipe(r"\\?\pipe\foo"));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_rejects_regular_paths() {
    use super::is_windows_named_pipe;
    assert!(!is_windows_named_pipe(r"C:\temp\foo.log"));
    assert!(!is_windows_named_pipe(r"foo.log"));
    assert!(!is_windows_named_pipe(r"\\server\share\foo"));
    assert!(!is_windows_named_pipe(""));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_requires_trailing_separator() {
    use super::is_windows_named_pipe;
    // The prefix must include the trailing backslash; "\\.\pipefoo" is not a pipe path.
    assert!(!is_windows_named_pipe(r"\\.\pipefoo"));
    assert!(!is_windows_named_pipe(r"\\?\pipefoo"));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_recognises_case_variants() {
    use super::is_windows_named_pipe;
    // Windows treats pipe paths as case-insensitive: callers may legitimately
    // pass mixed-case prefixes.
    assert!(is_windows_named_pipe(r"\\.\PIPE\foo"));
    assert!(is_windows_named_pipe(r"\\.\Pipe\containerd-shim"));
    assert!(is_windows_named_pipe(r"\\?\PIPE\foo"));
    assert!(is_windows_named_pipe(r"\\?\PiPe\foo"));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_handles_short_inputs() {
    use super::is_windows_named_pipe;
    // Inputs shorter than the prefix must not panic.
    assert!(!is_windows_named_pipe(r"\\.\pipe"));
    assert!(!is_windows_named_pipe(r"\\.\"));
    assert!(!is_windows_named_pipe(r"\"));
}

#[cfg(windows)]
#[test]
fn is_windows_named_pipe_rejects_out_of_scope_variants() {
    use super::is_windows_named_pipe;
    // Remote UNC pipe paths (\\<server>\pipe\<name>) and forward-slash
    // variants are intentionally out of scope: in-tree callers always
    // supply local-machine, backslash-canonical paths. These tests pin
    // the current behavior so a future contributor extending the helper
    // to cover them also updates this test.
    assert!(!is_windows_named_pipe(r"\\myserver\pipe\foo"));
    assert!(!is_windows_named_pipe("//./pipe/foo"));
    assert!(!is_windows_named_pipe("//?/pipe/foo"));
}

/// Builds the runtime that the vCPU threads of the tests enter.
fn test_runtime() -> Runtime {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the runtime")
}

/// Runs `wait` on a thread that entered `runtime`, like the vCPU thread, and returns a channel that
/// receives its result.
fn spawn_vcpu<T: Send + 'static>(
    runtime: &Runtime,
    wait: impl FnOnce() -> T + Send + 'static,
) -> ::std::sync::mpsc::Receiver<T> {
    let runtime: Handle = runtime.handle().clone();
    let (result_tx, result_rx): (::std::sync::mpsc::Sender<T>, ::std::sync::mpsc::Receiver<T>) =
        ::std::sync::mpsc::channel();
    thread::spawn(move || {
        let _runtime: EnterGuard<'_> = runtime.enter();
        // The test may have stopped waiting for the result.
        let _ = result_tx.send(wait());
    });
    result_rx
}

/// Builds a frame that carries `tag`, so that the tests can tell frames apart.
fn tagged_frame(tag: i32) -> IkcFrame {
    IkcFrame::Message(Message {
        status: tag,
        ..Message::default()
    })
}

/// Returns the tag of a frame built by [`tagged_frame()`].
fn frame_tag(frame: &IkcFrame) -> Option<i32> {
    match frame {
        IkcFrame::Message(message) => Some(message.status),
        IkcFrame::Bulk(_) => None,
    }
}

#[test]
fn shutdown_request_stops_forwarding_to_a_full_channel() {
    let runtime: Runtime = test_runtime();
    // Like a caller that keeps the receiver of the guest output, but does not drain it.
    let (queue, _receiver): (Sender<IkcFrame>, Receiver<IkcFrame>) = mpsc::channel(1);
    queue
        .try_send(tagged_frame(1))
        .expect("failed to fill the channel");
    let shutdown: ShutdownRequest = ShutdownRequest::default();
    let vcpu_shutdown: ShutdownRequest = shutdown.clone();
    let forwarded: ::std::sync::mpsc::Receiver<AnyResult<()>> = spawn_vcpu(&runtime, move || {
        forward_frame(&queue, &vcpu_shutdown, tagged_frame(2), "message")
    });
    assert!(
        matches!(forwarded.recv_timeout(WAIT_PERIOD), Err(RecvTimeoutError::Timeout)),
        "the vCPU did not wait for room in the channel"
    );

    shutdown.request();

    let error: ::anyhow::Error = forwarded
        .recv_timeout(TIMEOUT)
        .expect("the vCPU kept waiting for room in the channel")
        .expect_err("the frame was forwarded to a full channel");
    assert!(error.is::<ShutdownRequested>(), "unexpected error: {error:?}");
}

#[test]
fn frame_is_forwarded_once_the_full_channel_has_room() {
    let runtime: Runtime = test_runtime();
    let (queue, mut receiver): (Sender<IkcFrame>, Receiver<IkcFrame>) = mpsc::channel(1);
    queue
        .try_send(tagged_frame(1))
        .expect("failed to fill the channel");
    let forwarded: ::std::sync::mpsc::Receiver<AnyResult<()>> = spawn_vcpu(&runtime, move || {
        forward_frame(&queue, &ShutdownRequest::default(), tagged_frame(2), "message")
    });
    assert!(
        matches!(forwarded.recv_timeout(WAIT_PERIOD), Err(RecvTimeoutError::Timeout)),
        "the vCPU did not wait for room in the channel"
    );

    let first: IkcFrame = receiver.try_recv().expect("the channel was not full");
    assert_eq!(frame_tag(&first), Some(1), "unexpected first frame");

    forwarded
        .recv_timeout(TIMEOUT)
        .expect("the vCPU kept waiting although the channel had room")
        .expect("failed to forward the frame");
    let second: IkcFrame = receiver.try_recv().expect("the frame was not forwarded");
    assert_eq!(frame_tag(&second), Some(2), "unexpected forwarded frame");
}

#[test]
fn shutdown_request_stops_waiting_for_a_frame() {
    let runtime: Runtime = test_runtime();
    // Like the memory thread of an aborted virtual machine, keep the sender, but send nothing.
    let (_sender, mut queue): (Sender<IkcFrame>, Receiver<IkcFrame>) = mpsc::channel(1);
    let shutdown: ShutdownRequest = ShutdownRequest::default();
    let vcpu_shutdown: ShutdownRequest = shutdown.clone();
    let received: ::std::sync::mpsc::Receiver<Result<Option<IkcFrame>, ShutdownRequested>> =
        spawn_vcpu(&runtime, move || receive_frame(&mut queue, &vcpu_shutdown));
    assert!(
        matches!(received.recv_timeout(WAIT_PERIOD), Err(RecvTimeoutError::Timeout)),
        "the vCPU did not wait for a frame"
    );

    shutdown.request();

    let outcome: Result<Option<IkcFrame>, ShutdownRequested> = received
        .recv_timeout(TIMEOUT)
        .expect("the vCPU kept waiting for a frame");
    assert!(outcome.is_err(), "unexpected outcome: {outcome:?}");
}

/// Builds a scatter/gather pull of one segment.
fn sg_pull() -> PendingSgPull {
    PendingSgPull {
        total_len: 8,
        segments: vec![SgSegmentRange {
            data_gpa: 0x1000,
            data_len: 8,
        }],
    }
}

#[test]
fn reply_to_cancelled_pull_is_discarded() {
    let mut registry: SgBulkRegistry = SgBulkRegistry::default();
    let transfer_id: u32 = registry
        .insert(sg_pull(), FIRST_TRANSFER_ID)
        .expect("failed to register the pull");

    assert!(registry.cancel(transfer_id), "the pending pull was not cancelled");
    assert!(!registry.cancel(transfer_id), "the pull was cancelled twice");
    assert!(
        matches!(registry.remove(transfer_id), Some(SgPull::Cancelled)),
        "the reply to the cancelled pull would reach its segments"
    );
    assert!(registry.remove(transfer_id).is_none(), "the reply did not release the identifier");
}

#[test]
fn cancelled_pull_keeps_its_identifier_until_its_reply_arrives() {
    let mut registry: SgBulkRegistry = SgBulkRegistry::default();
    let cancelled: u32 = registry
        .insert(sg_pull(), FIRST_TRANSFER_ID)
        .expect("failed to register the pull");
    assert!(registry.cancel(cancelled), "the pending pull was not cancelled");

    // Wrap the identifiers around, so that the identifier of the cancelled pull comes next.
    registry.next_transfer_id = u32::MAX;
    let next: u32 = registry
        .insert(sg_pull(), FIRST_TRANSFER_ID)
        .expect("failed to register the next pull");
    assert_ne!(next, cancelled, "the reply to the cancelled pull would reach the next pull");
    assert!(
        matches!(registry.remove(next), Some(SgPull::Pending(_))),
        "the next pull is not pending"
    );
}
