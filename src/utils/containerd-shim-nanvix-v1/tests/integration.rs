// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration tests for the Nanvix containerd shim.
//!
//! These tests exercise the full `StandaloneRuntime` lifecycle using real Nanvix binaries, also
//! through the shim executable, as containerd runs it. They look for the binaries in the `bin/`
//! directory of the Nanvix source tree that `NANVIX_DIR` names, by default the one that holds this
//! test.
//!
//! Run with `./z build -- test-integration-nanvix-shim` (`.\z.ps1` on Windows), or:
//!   NANVIX_DIR=/path/to/nanvix cargo test -p containerd-shim-nanvix-v1 --test integration -- --nocapture
//!
//! Tests are skipped if the Nanvix binaries are not found. On Unix, the tests that run the shim
//! executable are also skipped unless they run as root, as the shim creates its socket in
//! `/run/containerd`. The test that runs a task through the shim is skipped where a shim
//! configuration is installed (`/etc/nanvix/shim-config.toml`), which the shim would use instead of
//! the one of the test.

mod common;

use std::{
    collections::HashMap,
    path::{
        Path,
        PathBuf,
    },
    time::Duration,
};

use containerd_shim_protos::{
    api,
    shim_async::TaskClient,
};
use nanvix_oci::NanvixImageConfig;
use nanvix_shim_core::{
    config::NanvixRuntimeConfig,
    runtime::{
        CancellationToken,
        SandboxConfig,
        WorkloadRuntime,
    },
    state::WorkloadState,
};
use nanvix_shim_standalone::StandaloneRuntime;

/// Suffix of the host executables of a Nanvix build (`.elf` on Linux, as for guest programs).
const HOST_EXE_SUFFIX: &str = if cfg!(windows) { ".exe" } else { ".elf" };

/// Device that discards what is written to it.
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Time within which nanvixd and the shim must exit once asked to.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time within which a guest whose stdin FIFO no writer opens exits at the end of its input, which
/// nanvixd gives it once the endpoints of its NEW request had 10 seconds to open.
#[cfg(unix)]
const CLOSED_STDIN_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Signal with which containerd kills a task (`SIGTERM`, the default of `ctr task kill`).
const SIGTERM: u32 = 15;

/// Exit status of a task that the shim killed with [`SIGTERM`]: nanvixd stops its VM at once.
const KILLED_EXIT_STATUS: u32 = 128 + SIGTERM;

/// Input that the lifecycle tests give the guest, which echoes it to its standard output.
const INPUT: &str = "Hello from the standard input of the task!\n";

/// Greeting that the guest of the image of the Docker smoke test writes to its standard output.
const GREETING: &str = "Hello, world from Rust!";

/// Configuration of the shim that `scripts/install-shim.sh` installs, which the shim prefers over
/// the one in its working directory (see `NanvixRuntimeConfig::load_or_default()`).
const INSTALLED_SHIM_CONFIG: &str = "/etc/nanvix/shim-config.toml";

/// Resolve paths to the Nanvix binaries, or return None if not found.
struct NanvixPaths {
    nanvixd: PathBuf,
    mkramfs: PathBuf,
    /// Guest program that echoes its standard input to its standard output, until its end: it runs
    /// until it is killed if its input never ends.
    echo_elf: PathBuf,
    /// Guest program of the image of the Docker smoke test (`docker/nanvix-hello`), which writes
    /// [`GREETING`] to its standard output, and exits.
    hello_elf: PathBuf,
}

impl NanvixPaths {
    fn discover() -> Option<Self> {
        // The shim runs in the bundle of its task, so it needs absolute paths: a relative one (for
        // example `NANVIX_DIR=.`) would name another directory there.
        let root: PathBuf = match std::env::var_os("NANVIX_DIR") {
            Some(dir) => std::path::absolute(dir).ok()?,
            None => Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)?
                .to_path_buf(),
        };
        let base: PathBuf = root.join("bin");

        let paths = Self {
            nanvixd: base.join(format!("nanvixd{HOST_EXE_SUFFIX}")),
            mkramfs: base.join(format!("mkramfs{HOST_EXE_SUFFIX}")),
            echo_elf: base.join("echo-rust-nostd.elf"),
            hello_elf: base.join("hello-rust-nostd.elf"),
        };

        if paths.nanvixd.exists()
            && paths.mkramfs.exists()
            && paths.echo_elf.exists()
            && paths.hello_elf.exists()
        {
            Some(paths)
        } else {
            None
        }
    }

    fn runtime_config(&self, temp_dir: &std::path::Path) -> NanvixRuntimeConfig {
        NanvixRuntimeConfig {
            kernel_path: self.nanvixd.clone(),
            mkramfs_path: self.mkramfs.clone(),
            temp_dir: temp_dir.to_path_buf(),
            extra_args: vec!["-console-file".to_string(), NULL_DEVICE.to_string()],
        }
    }
}

/// Build a fake OCI rootfs with an initrd binary and optional ramfs directory.
fn build_rootfs(rootfs: &std::path::Path, initrd_src: &std::path::Path, with_ramfs: bool) {
    let initrd_dir = rootfs.join("initrd");
    std::fs::create_dir_all(&initrd_dir).unwrap();
    std::fs::copy(initrd_src, initrd_dir.join("app.elf")).unwrap();

    if with_ramfs {
        let ramfs_dir = rootfs.join("ramfs");
        std::fs::create_dir_all(&ramfs_dir).unwrap();
        std::fs::write(ramfs_dir.join("hello.txt"), "Hello from ramfs!").unwrap();
    }
}

fn make_sandbox_config(
    id: &str,
    rootfs: &std::path::Path,
    runtime_config: &NanvixRuntimeConfig,
    with_ramfs: bool,
) -> SandboxConfig {
    SandboxConfig {
        id: id.to_string(),
        bundle_path: rootfs.parent().unwrap().to_path_buf(),
        rootfs_path: rootfs.to_path_buf(),
        image_config: NanvixImageConfig {
            initrd_path: "/initrd/app.elf".to_string(),
            initrd_args: vec![],
            initrd_env: vec![],
            ramfs_root: if with_ramfs {
                Some("/ramfs".to_string())
            } else {
                None
            },
            arch: "x86".to_string(),
            version: None,
        },
        runtime_config: runtime_config.clone(),
        stdin: PathBuf::new(),
        stdout: PathBuf::new(),
        stderr: PathBuf::new(),
        terminal: false,
        rootfs_mounts: vec![],
    }
}

/// Standard input of a task that the test holds open without writing to it, so that a guest that
/// reads it runs until it is killed: a FIFO that the test holds open on Unix, or a named pipe that it
/// serves on Windows.
struct HeldStdin {
    /// Path of the endpoint, as containerd names it.
    path: String,
    /// Read and write end of the FIFO, which never lets it reach its end.
    #[cfg(unix)]
    _fifo: std::fs::File,
    /// Server of the named pipe, which never lets it reach its end.
    #[cfg(windows)]
    _server: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl HeldStdin {
    #[cfg(unix)]
    fn open(directory: &Path, id: &str) -> Self {
        let path: PathBuf = directory.join(format!("{id}-stdin"));
        let c_path: std::ffi::CString = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .expect("path should have no NUL");
        // SAFETY: `c_path` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo failed");
        // Opening a FIFO for reading and writing does not wait for its other end.
        let fifo: std::fs::File = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("failed to open the stdin FIFO");
        Self {
            path: path.display().to_string(),
            _fifo: fifo,
        }
    }

    #[cfg(windows)]
    fn open(_directory: &Path, id: &str) -> Self {
        let path: String = format!(r"\\.\pipe\nanvix-shim-test-{}-{id}-stdin", std::process::id());
        let server: tokio::net::windows::named_pipe::NamedPipeServer =
            tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&path)
                .expect("failed to create the stdin named pipe");
        Self {
            path,
            _server: server,
        }
    }
}

/// Creates the stdin FIFO of a task, whose client opened and closed its write end before the task
/// starts, never to open it again: `ctr run` does so with an empty standard input, as
/// containerd/fifo releases the open of its write end, which waits for a reader, by opening the
/// read end itself.
#[cfg(unix)]
fn closed_stdin(directory: &Path, id: &str) -> PathBuf {
    use std::os::unix::fs::OpenOptionsExt;
    let path: PathBuf = directory.join(format!("{id}-stdin"));
    mkfifo(&path);
    let writer: std::thread::JoinHandle<std::io::Result<std::fs::File>> = {
        let path: PathBuf = path.clone();
        std::thread::spawn(move || std::fs::OpenOptions::new().write(true).open(path))
    };
    while !writer.is_finished() {
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path);
        drop(reader.expect("failed to open the stdin FIFO for reading"));
        std::thread::sleep(Duration::from_millis(10));
    }
    let writer: std::io::Result<std::fs::File> = writer.join().expect("writer thread panicked");
    drop(writer.expect("failed to open the stdin FIFO for writing"));
    path
}

/// Creates a FIFO at `path`.
#[cfg(unix)]
fn mkfifo(path: &Path) {
    let c_path: std::ffi::CString = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .expect("path should have no NUL");
    // SAFETY: `c_path` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo failed");
}

/// Standard streams of a task as `ctr run` gives them with an empty standard input, as in CI: `ctr`
/// creates them before it creates the task, reads stdout and stderr to their end, and gives the
/// task no input.
struct CtrStdio {
    /// Paths of stdin, stdout, and stderr, as containerd names them.
    paths: [String; 3],
    /// Reads of stdout and stderr to their end.
    outputs: [tokio::task::JoinHandle<std::io::Result<Vec<u8>>>; 2],
    /// Server of stdin on Windows, which closes the input once the task connects to it.
    #[cfg(windows)]
    _input: tokio::task::JoinHandle<()>,
}

impl CtrStdio {
    /// Creates FIFOs, as containerd does on Unix: `ctr` opens the read ends of stdout and stderr
    /// without waiting, and opens and closes the write end of stdin (see [`closed_stdin()`]).
    #[cfg(unix)]
    fn open(directory: &Path, id: &str) -> Self {
        let stdin: PathBuf = closed_stdin(directory, id);
        let [stdout, stderr]: [PathBuf; 2] =
            ["stdout", "stderr"].map(|stream| directory.join(format!("{id}-{stream}")));
        let read = |path: &PathBuf| {
            mkfifo(path);
            let mut fifo: tokio::net::unix::pipe::Receiver =
                tokio::net::unix::pipe::OpenOptions::new()
                    .open_receiver(path)
                    .expect("failed to open an output FIFO for reading");
            tokio::spawn(async move {
                let mut output: Vec<u8> = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut fifo, &mut output).await?;
                std::io::Result::Ok(output)
            })
        };
        Self {
            outputs: [read(&stdout), read(&stderr)],
            paths: [stdin, stdout, stderr].map(|path: PathBuf| path.display().to_string()),
        }
    }

    /// Creates named pipes that `ctr` serves, as containerd does on Windows: each accepts one
    /// connection, and the one of stdin closes at once, as `ctr` has no input to copy to it.
    #[cfg(windows)]
    fn open(_directory: &Path, id: &str) -> Self {
        use tokio::net::windows::named_pipe::{
            NamedPipeServer,
            ServerOptions,
        };
        let paths: [String; 3] = ["stdin", "stdout", "stderr"].map(|stream| {
            format!(r"\\.\pipe\nanvix-shim-test-{}-{id}-{stream}", std::process::id())
        });
        let server = |path: &String, input: bool| -> NamedPipeServer {
            ServerOptions::new()
                .first_pipe_instance(true)
                .access_inbound(!input)
                .access_outbound(input)
                .create(path)
                .expect("failed to create a named pipe")
        };
        let input: NamedPipeServer = server(&paths[0], true);
        let read = |mut pipe: NamedPipeServer| {
            tokio::spawn(async move {
                pipe.connect().await?;
                let mut output: Vec<u8> = Vec::new();
                tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut output).await?;
                std::io::Result::Ok(output)
            })
        };
        Self {
            outputs: [
                read(server(&paths[1], false)),
                read(server(&paths[2], false)),
            ],
            _input: tokio::spawn(async move {
                let _ = input.connect().await;
            }),
            paths,
        }
    }

    /// Reads stdout and stderr to their end, as `ctr` does until the task exits.
    async fn read_outputs(self) -> [Vec<u8>; 2] {
        let [stdout, stderr] = self.outputs;
        let (stdout, stderr) = tokio::join!(stdout, stderr);
        [stdout, stderr].map(|output| {
            output
                .expect("the read of an output stream panicked")
                .expect("failed to read an output stream")
        })
    }
}

// ─── Full lifecycle: no ramfs ────────────────────────────────────────────────

#[tokio::test]
async fn test_standalone_lifecycle_no_ramfs() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!(
                "SKIP: Nanvix binaries not found. Set NANVIX_DIR to your Nanvix source tree."
            );
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    build_rootfs(&rootfs, &paths.echo_elf, false);

    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-no-ramfs".to_string(), runtime_config.clone());
    let mut sandbox_config = make_sandbox_config("test-no-ramfs", &rootfs, &runtime_config, false);

    // The guest reads its input from a file, and writes it to another one, which the test checks.
    let stdin_file: PathBuf = tmp.path().join("stdin.txt");
    std::fs::write(&stdin_file, INPUT).expect("failed to write the input of the task");
    sandbox_config.stdin = stdin_file;
    let stdout_file = tmp.path().join("stdout.log");
    sandbox_config.stdout = stdout_file.clone();

    // Initial state
    assert!(matches!(runtime.state().await.unwrap(), WorkloadState::Stopped { .. }));

    // Prepare
    runtime
        .prepare(&sandbox_config, &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(runtime.state().await.unwrap(), WorkloadState::Created));

    // Start — spawns the application inside nanvixd via the HTTP API.
    let pid = runtime.start().await.unwrap();
    assert!(pid > 0, "Expected a valid PID, got {}", pid);
    assert!(matches!(runtime.state().await.unwrap(), WorkloadState::Running { .. }));

    // Give the application a moment to execute: it exits once it echoed its input.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    // Kill — terminates the application via the HTTP API and retrieves its exit code.
    runtime.kill(9).await.unwrap();

    // Wait — returns the exit code set by kill().
    let (exit_code, _) = runtime.wait().await;
    eprintln!("  nanvixd exited with code {}", exit_code);

    // Verify stdout — the guest application echoed its input to the file.
    let stdout_output = std::fs::read_to_string(&stdout_file)
        .unwrap_or_else(|e| panic!("failed to read stdout file {:?}: {}", stdout_file, e));
    assert_eq!(stdout_output, INPUT, "the guest application did not echo its input to stdout");
    eprintln!("  stdout ({} bytes): {}", stdout_output.len(), stdout_output.trim());

    // Cleanup — stops the daemon and removes temp files.
    runtime.cleanup().await.unwrap();
    assert!(matches!(runtime.state().await.unwrap(), WorkloadState::Stopped { .. }));
}

// ─── Full lifecycle: with ramfs ──────────────────────────────────────────────

#[tokio::test]
async fn test_standalone_lifecycle_with_ramfs() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!(
                "SKIP: Nanvix binaries not found. Set NANVIX_DIR to your Nanvix source tree."
            );
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    build_rootfs(&rootfs, &paths.echo_elf, true);

    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-with-ramfs".to_string(), runtime_config.clone());
    let mut sandbox_config = make_sandbox_config("test-with-ramfs", &rootfs, &runtime_config, true);

    // The guest reads its input from a file, and writes it to another one, which the test checks.
    let stdin_file: PathBuf = tmp.path().join("stdin.txt");
    std::fs::write(&stdin_file, INPUT).expect("failed to write the input of the task");
    sandbox_config.stdin = stdin_file;
    let stdout_file = tmp.path().join("stdout.log");
    sandbox_config.stdout = stdout_file.clone();

    // Prepare — should invoke mkramfs
    runtime
        .prepare(&sandbox_config, &CancellationToken::new())
        .await
        .unwrap();

    // Verify ramfs image was created
    let img_path = tmp.path().join("test-with-ramfs.img");
    assert!(img_path.exists(), "ramfs image not created at {:?}", img_path);
    assert!(std::fs::metadata(&img_path).unwrap().len() > 0, "ramfs image is empty");

    // Start
    let pid = runtime.start().await.unwrap();
    assert!(pid > 0);

    // Give the application a moment to execute.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    // Kill + Wait
    runtime.kill(9).await.unwrap();
    let (exit_code, _) = runtime.wait().await;
    eprintln!("  nanvixd (with ramfs) exited with code {}", exit_code);

    // Verify stdout — the guest application echoed its input to the file.
    let stdout_output = std::fs::read_to_string(&stdout_file)
        .unwrap_or_else(|e| panic!("failed to read stdout file {:?}: {}", stdout_file, e));
    assert_eq!(stdout_output, INPUT, "the guest application did not echo its input to stdout");
    eprintln!("  stdout ({} bytes): {}", stdout_output.len(), stdout_output.trim());

    // Cleanup — should remove the ramfs image
    runtime.cleanup().await.unwrap();
    assert!(!img_path.exists(), "ramfs image should have been cleaned up");
}

// ─── Null IO: no standard streams ───────────────────────────────────────────

/// A task whose standard streams containerd does not name (null IO, as `ctr run --null-io` asks
/// for) gets the null device for all three: its guest reads the end of its input at once, and
/// exits.
#[tokio::test]
async fn test_standalone_null_io() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    build_rootfs(&rootfs, &paths.echo_elf, false);

    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-null-io".to_string(), runtime_config.clone());
    let sandbox_config = make_sandbox_config("test-null-io", &rootfs, &runtime_config, false);

    runtime
        .prepare(&sandbox_config, &CancellationToken::new())
        .await
        .unwrap();
    runtime.start().await.unwrap();
    let (exit_code, _) = tokio::time::timeout(EXIT_TIMEOUT, runtime.wait())
        .await
        .expect("the guest did not exit at the end of its input");
    assert_eq!(exit_code, 0, "the guest did not exit normally");

    runtime.cleanup().await.unwrap();
}

// ─── Standard input closed before the task starts ───────────────────────────

/// A client may close its write end of the stdin FIFO of a task before the task starts, as `ctr
/// run` does with an empty standard input. The task still starts, and its guest, which echoes its
/// input, exits once it reads the end of its input, which nanvixd gives it once no writer opened the
/// FIFO in time.
#[cfg(unix)]
#[tokio::test]
async fn test_standalone_stdin_closed_before_start() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    build_rootfs(&rootfs, &paths.echo_elf, false);

    let id: &str = "test-closed-stdin";
    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new(id.to_string(), runtime_config.clone());
    let mut sandbox_config = make_sandbox_config(id, &rootfs, &runtime_config, false);
    sandbox_config.stdin = closed_stdin(tmp.path(), id);
    let stdout_file: PathBuf = tmp.path().join("stdout.log");
    sandbox_config.stdout = stdout_file.clone();

    runtime
        .prepare(&sandbox_config, &CancellationToken::new())
        .await
        .unwrap();
    runtime
        .start()
        .await
        .expect("the task should start without a writer of its stdin FIFO");
    let (exit_code, _) = tokio::time::timeout(CLOSED_STDIN_EXIT_TIMEOUT, runtime.wait())
        .await
        .expect("the guest did not get the end of its input");
    assert_eq!(exit_code, 0, "the guest did not exit normally");
    let stdout_output: String = std::fs::read_to_string(&stdout_file).unwrap_or_default();
    assert_eq!(stdout_output, "", "the guest should have no input to echo");

    runtime.cleanup().await.unwrap();
}

// ─── Terminal: as `ctr run -t` asks for ─────────────────────────────────────

/// A task with a terminal (`ctr run -t`) gets one for the console of its guest, which echoes the
/// input, and its standard error goes to its standard output, whatever containerd names for it.
#[tokio::test]
async fn test_standalone_terminal() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };
    // The guest echoes its input to its standard output, and then reports on its standard error how
    // many bytes it echoed.
    let stdio_initrd: PathBuf = paths.nanvixd.with_file_name("test-rust-stdio.initrd");
    if !stdio_initrd.exists() {
        eprintln!("SKIP: {} not found.", stdio_initrd.display());
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    build_rootfs(&rootfs, &stdio_initrd, false);

    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-terminal".to_string(), runtime_config.clone());
    let mut sandbox_config = make_sandbox_config("test-terminal", &rootfs, &runtime_config, false);
    let stdin_file: PathBuf = tmp.path().join("stdin.txt");
    std::fs::write(&stdin_file, "hello world!\n").expect("failed to write the input of the task");
    sandbox_config.stdin = stdin_file;
    let stdout_file: PathBuf = tmp.path().join("stdout.log");
    sandbox_config.stdout = stdout_file.clone();
    sandbox_config.terminal = true;
    // Nothing opens the stderr FIFO that the CRI names for a terminal task: Start needs no reader.
    #[cfg(unix)]
    {
        sandbox_config.stderr = tmp.path().join("stderr");
        mkfifo(&sandbox_config.stderr);
    }

    // The runtime is cleaned up before any check, so that a failed one leaves no nanvixd behind.
    let run = async {
        runtime
            .prepare(&sandbox_config, &CancellationToken::new())
            .await?;
        runtime.start().await?;
        tokio::time::timeout(EXIT_TIMEOUT, runtime.wait())
            .await
            .map_err(|_| anyhow::anyhow!("the guest did not exit at the end of its input"))
    };
    let exited: anyhow::Result<(u32, _)> = run.await;
    runtime.cleanup().await.unwrap();
    let (exit_code, _) = exited.expect("the task failed");
    assert_eq!(exit_code, 0, "the guest did not exit normally");

    let stdout: String = std::fs::read_to_string(&stdout_file).expect("failed to read stdout");
    // The terminal echoes the line as it comes, before the guest reads it, echoes it to its stdout,
    // and reports on its stderr how many bytes it echoed.
    assert_eq!(stdout, "hello world!\r\nhello world!\nechoed 13 bytes\n");
}

// ─── Full lifecycle: through the shim, as containerd runs it ────────────────

/// containerd runs a task through the shim: it starts the shim, creates and starts the task, which
/// runs in a User VM, kills and waits for it, deletes it, which stops nanvixd, and asks the shim to
/// shut down.
#[tokio::test]
async fn test_shim_task_lifecycle() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };
    if !common::can_listen() {
        eprintln!("SKIP: the shim needs root to create its socket in /run/containerd.");
        return;
    }

    let tmp: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let bundle: PathBuf = tmp.path().join("bundle");
    // On Windows, the shim looks for the installed configuration on the drive of the bundle.
    let installed_config: PathBuf = bundle.join(INSTALLED_SHIM_CONFIG);
    if installed_config.exists() {
        eprintln!(
            "SKIP: the shim would use the configuration installed at {}, not the one of the test.",
            installed_config.display()
        );
        return;
    }
    build_rootfs(&bundle.join("rootfs"), &paths.echo_elf, false);
    std::fs::write(
        bundle.join("config.json"),
        r#"{"root":{"path":"rootfs"},"annotations":{"com.nanvix.os":"nanvix",
            "com.nanvix.arch":"x86","com.nanvix.initrd.path":"/initrd/app.elf"}}"#,
    )
    .expect("failed to write the OCI spec");
    // The shim reads its configuration in its working directory, which is the bundle.
    let mut config: toml::Table = toml::Table::new();
    for (key, path) in [
        ("kernel_path", paths.nanvixd.as_path()),
        ("mkramfs_path", paths.mkramfs.as_path()),
        ("temp_dir", tmp.path()),
    ] {
        config.insert(key.to_string(), toml::Value::String(path.display().to_string()));
    }
    std::fs::write(bundle.join("shim-config.toml"), config.to_string())
        .expect("failed to write the configuration of the shim");

    let id: &str = "lifecycle";
    let mut shim: common::Shim = common::start(&bundle, id);
    let client: TaskClient = common::connect(&shim).await;

    let mut create: api::CreateTaskRequest = api::CreateTaskRequest::new();
    create.id = id.to_string();
    create.bundle = bundle.display().to_string();
    // The task runs until it is killed: its guest reads a stdin that the test holds open.
    let stdin: HeldStdin = HeldStdin::open(tmp.path(), id);
    create.stdin = stdin.path.clone();
    create.stdout = tmp.path().join("stdout.log").display().to_string();
    client
        .create(common::context(), &create)
        .await
        .expect("Create failed");

    let mut start: api::StartRequest = api::StartRequest::new();
    start.id = id.to_string();
    let nanvixd: u32 = client
        .start(common::context(), &start)
        .await
        .expect("Start failed")
        .pid;
    shim.daemon = Some(nanvixd);
    assert!(common::process_runs(nanvixd), "nanvixd is not running");
    let mut state: api::StateRequest = api::StateRequest::new();
    state.id = id.to_string();
    let status: api::Status = client
        .state(common::context(), &state)
        .await
        .expect("State failed")
        .status
        .enum_value_or_default();
    assert_eq!(status, api::Status::RUNNING);

    let mut kill: api::KillRequest = api::KillRequest::new();
    kill.id = id.to_string();
    kill.signal = SIGTERM;
    client
        .kill(common::context(), &kill)
        .await
        .expect("Kill failed");
    let mut wait: api::WaitRequest = api::WaitRequest::new();
    wait.id = id.to_string();
    let waited: api::WaitResponse = client
        .wait(common::context(), &wait)
        .await
        .expect("Wait failed");
    assert_eq!(waited.exit_status, KILLED_EXIT_STATUS);

    let mut delete: api::DeleteRequest = api::DeleteRequest::new();
    delete.id = id.to_string();
    let deleted: api::DeleteResponse = client
        .delete(common::context(), &delete)
        .await
        .expect("Delete failed");
    assert_eq!(deleted.exit_status, KILLED_EXIT_STATUS);
    assert!(common::wait_for_exit(nanvixd, EXIT_TIMEOUT).await, "nanvixd outlived its task");

    client
        .shutdown(common::context(), &api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    drop(client);
    assert!(common::wait_for_exit(shim.pid, EXIT_TIMEOUT).await, "the shim did not exit");
}

// ─── The image of the Docker smoke test, as `ctr run` runs it ───────────────

/// `ctr run` of the image of the Docker smoke test (`docker/nanvix-hello`) through the shim, with
/// an empty standard input, as in CI: `ctr` creates the standard streams of the task, waits for the
/// task before it starts it, and shows what it writes to its stdout. The guest writes its greeting
/// there, while its console goes where `extra_args` send it, as `scripts/install-shim.sh`
/// configures the shim (the null device), and the task exits 0.
#[tokio::test]
async fn test_shim_ctr_run_hello() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };
    if !common::can_listen() {
        eprintln!("SKIP: the shim needs root to create its socket in /run/containerd.");
        return;
    }

    let tmp: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    let bundle: PathBuf = tmp.path().join("bundle");
    // On Windows, the shim looks for the installed configuration on the drive of the bundle.
    let installed_config: PathBuf = bundle.join(INSTALLED_SHIM_CONFIG);
    if installed_config.exists() {
        eprintln!(
            "SKIP: the shim would use the configuration installed at {}, not the one of the test.",
            installed_config.display()
        );
        return;
    }
    build_rootfs(&bundle.join("rootfs"), &paths.hello_elf, false);
    std::fs::write(
        bundle.join("config.json"),
        r#"{"root":{"path":"rootfs"},"annotations":{"com.nanvix.os":"nanvix",
            "com.nanvix.arch":"x86","com.nanvix.initrd.path":"/initrd/app.elf"}}"#,
    )
    .expect("failed to write the OCI spec");
    // The shim reads its configuration in its working directory, which is the bundle.
    let mut config: toml::Table = toml::Table::new();
    for (key, path) in [
        ("kernel_path", paths.nanvixd.as_path()),
        ("mkramfs_path", paths.mkramfs.as_path()),
        ("temp_dir", tmp.path()),
    ] {
        config.insert(key.to_string(), toml::Value::String(path.display().to_string()));
    }
    let extra_args: Vec<toml::Value> = ["-console-file", NULL_DEVICE]
        .map(|arg: &str| toml::Value::String(arg.to_string()))
        .to_vec();
    config.insert("extra_args".to_string(), toml::Value::Array(extra_args));
    std::fs::write(bundle.join("shim-config.toml"), config.to_string())
        .expect("failed to write the configuration of the shim");

    let id: &str = "ctr-run-hello";
    let mut shim: common::Shim = common::start(&bundle, id);
    let client: TaskClient = common::connect(&shim).await;

    let stdio: CtrStdio = CtrStdio::open(tmp.path(), id);
    let mut create: api::CreateTaskRequest = api::CreateTaskRequest::new();
    create.id = id.to_string();
    create.bundle = bundle.display().to_string();
    [create.stdin, create.stdout, create.stderr] = stdio.paths.clone();
    client
        .create(common::context(), &create)
        .await
        .expect("Create failed");

    // `ctr run` waits for the task before it starts it.
    let waiting = {
        let client: TaskClient = client.clone();
        let mut wait: api::WaitRequest = api::WaitRequest::new();
        wait.id = id.to_string();
        tokio::spawn(async move { client.wait(common::context(), &wait).await })
    };
    let mut start: api::StartRequest = api::StartRequest::new();
    start.id = id.to_string();
    let nanvixd: u32 = client
        .start(common::context(), &start)
        .await
        .expect("Start failed")
        .pid;
    shim.daemon = Some(nanvixd);

    let [stdout, stderr]: [Vec<u8>; 2] = tokio::time::timeout(EXIT_TIMEOUT, stdio.read_outputs())
        .await
        .expect("the standard streams of the task did not reach their end");
    let (stdout, stderr): (String, String) = (
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    );
    assert!(
        stdout.contains(GREETING),
        "the greeting did not reach the stdout of the task (stdout={stdout:?}, stderr={stderr:?})"
    );
    let waited: api::WaitResponse = tokio::time::timeout(EXIT_TIMEOUT, waiting)
        .await
        .expect("the task did not exit")
        .expect("the wait for the task panicked")
        .expect("Wait failed");
    assert_eq!(waited.exit_status, 0, "the task did not exit normally");

    let mut delete: api::DeleteRequest = api::DeleteRequest::new();
    delete.id = id.to_string();
    let deleted: api::DeleteResponse = client
        .delete(common::context(), &delete)
        .await
        .expect("Delete failed");
    assert_eq!(deleted.exit_status, 0);
    assert!(common::wait_for_exit(nanvixd, EXIT_TIMEOUT).await, "nanvixd outlived its task");

    client
        .shutdown(common::context(), &api::ShutdownRequest::new())
        .await
        .expect("Shutdown failed");
    drop(client);
    assert!(common::wait_for_exit(shim.pid, EXIT_TIMEOUT).await, "the shim did not exit");
}

// ─── Error: missing initrd ──────────────────────────────────────────────────

#[tokio::test]
async fn test_standalone_prepare_missing_initrd() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let rootfs = tmp.path().join("rootfs");
    std::fs::create_dir_all(&rootfs).unwrap();

    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-missing".to_string(), runtime_config.clone());
    let sandbox_config = make_sandbox_config("test-missing", &rootfs, &runtime_config, false);

    let result = runtime
        .prepare(&sandbox_config, &CancellationToken::new())
        .await;
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("initrd binary not found"),
        "Expected 'initrd binary not found' error"
    );
}

// ─── Error: start without prepare ───────────────────────────────────────────

#[tokio::test]
async fn test_standalone_start_without_prepare() {
    let paths = match NanvixPaths::discover() {
        Some(p) => p,
        None => {
            eprintln!("SKIP: Nanvix binaries not found. Set NANVIX_DIR.");
            return;
        },
    };

    let tmp = tempfile::tempdir().unwrap();
    let runtime_config = paths.runtime_config(tmp.path());
    let runtime = StandaloneRuntime::new("test-no-prepare".to_string(), runtime_config);

    let result = runtime.start().await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not prepared"));
}

// ─── OCI annotation parsing roundtrip ───────────────────────────────────────

#[tokio::test]
async fn test_oci_annotation_parsing_roundtrip() {
    let mut labels = HashMap::new();
    labels.insert("com.nanvix.os".to_string(), "nanvix".to_string());
    labels.insert("com.nanvix.arch".to_string(), "x86".to_string());
    labels.insert("com.nanvix.initrd.path".to_string(), "/initrd/app.elf".to_string());
    labels.insert("com.nanvix.ramfs.root".to_string(), "/ramfs".to_string());
    labels.insert("com.nanvix.initrd.args".to_string(), "arg1 arg2".to_string());

    let config = NanvixImageConfig::from_annotations(&labels).unwrap();
    assert_eq!(config.initrd_path, "/initrd/app.elf");
    assert_eq!(config.initrd_args, vec!["arg1", "arg2"]);
    assert_eq!(config.ramfs_root, Some("/ramfs".to_string()));
    assert_eq!(config.arch, "x86");
}
