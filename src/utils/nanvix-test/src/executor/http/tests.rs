// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::collections::VecDeque;

/// Gateway that sends its chunks one after the other, as separate writes, and then closes.
struct FakeGateway {
    chunks: VecDeque<VecDeque<u8>>,
}

impl FakeGateway {
    /// Creates a gateway that sends `chunks`, and then closes.
    fn new(chunks: &[&[u8]]) -> Self {
        Self {
            chunks: chunks
                .iter()
                .map(|chunk| chunk.iter().copied().collect())
                .collect(),
        }
    }
}

impl GatewaySource for FakeGateway {
    async fn read_byte(&mut self) -> ::std::io::Result<u8> {
        while let Some(chunk) = self.chunks.front_mut() {
            if let Some(byte) = chunk.pop_front() {
                return Ok(byte);
            }
            // The next chunk comes later.
            self.chunks.pop_front();
            ::tokio::task::yield_now().await;
        }
        Err(ErrorKind::UnexpectedEof.into())
    }
}

/// Collects the output that a gateway sends in `chunks`, which must hold `expected`, or, for an
/// exact output, be exactly it.
async fn collect(chunks: &[&[u8]], expected: &[u8], exact_output: bool) -> Result<Vec<u8>> {
    collect_payload(&mut FakeGateway::new(chunks), Some(expected), exact_output, false).await
}

/// By default, the output is read up to the first copy of the expected output, and what follows is
/// left unread. An exact output is read until the gateway closes, so that it fails.
#[tokio::test]
async fn exact_output_rejects_trailing_output() -> Result<()> {
    let expected: &[u8] = b"hello world!\n";
    let output: [&[u8]; 2] = [expected, b"hello world!\n"];
    assert_eq!(collect(&output, expected, false).await?, expected, "the default ignores the rest");
    assert!(collect(&output, expected, true).await.is_err(), "trailing output must fail");
    Ok(())
}

/// An exact output passes when the gateway closes right after it, whatever its chunks.
#[tokio::test]
async fn exact_output_accepts_whole_output() -> Result<()> {
    let expected: &[u8] = b"hello world!\n";
    let output: [&[u8]; 2] = [b"hello ", b"world!\n"];
    assert_eq!(collect(&output, expected, true).await?, expected);
    Ok(())
}

/// An output that ends before the expected output fails, exact or not.
#[tokio::test]
async fn exact_output_rejects_early_close() {
    let expected: &[u8] = b"hello world!\n";
    let output: [&[u8]; 1] = [b"hello "];
    assert!(collect(&output, expected, false).await.is_err(), "a partial output must fail");
    assert!(collect(&output, expected, true).await.is_err(), "a partial output must fail");
}
