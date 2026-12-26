// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    io,
    pin::Pin,
    task::{
        Context,
        Poll,
    },
};
use ::tokio::runtime::{
    Builder,
    Runtime,
};

/// Standard input endpoint whose writes fail with an error of a given kind.
struct FailingInput(ErrorKind);

impl AsyncWrite for FailingInput {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(self.0.into()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn feed_input_tolerates_workload_that_closes_stdin_early() {
    let runtime: Runtime = Builder::new_current_thread()
        .build()
        .expect("failed to build tokio runtime");
    let mut written: Vec<u8> = Vec::new();
    runtime
        .block_on(feed_input(&mut written, b"input"))
        .expect("failed to feed input");
    assert_eq!(written, b"input");
    // A workload that exits before it reads all of its input closes the other end.
    for kind in [ErrorKind::BrokenPipe, ErrorKind::ConnectionReset] {
        assert!(
            runtime
                .block_on(feed_input(FailingInput(kind), b"input"))
                .is_ok(),
            "{kind:?}"
        );
    }
    let failing: FailingInput = FailingInput(ErrorKind::PermissionDenied);
    assert!(runtime.block_on(feed_input(failing, b"input")).is_err(), "other errors should fail");
}
