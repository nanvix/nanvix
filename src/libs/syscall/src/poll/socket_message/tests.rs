// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Tests request field preservation through serialization.
#[test]
fn request_round_trip() {
    let left: Option<Duration> = Some(Duration::from_micros(1_234_567));
    for budget in [
        WaitBudget::Initial,
        WaitBudget::Left(left),
        WaitBudget::Left(None),
    ] {
        let request: PollSocketRequest = PollSocketRequest::waiting(7, 0x123, budget);
        let decoded: PollSocketRequest = PollSocketRequest::from_bytes(request.into_bytes());
        assert_eq!(decoded.sockfd(), 7);
        assert_eq!(decoded.events(), 0x123);
        assert!(decoded.waits());
        assert_eq!(decoded.budget(), budget);
    }
}

/// Tests response field preservation through serialization.
#[test]
fn response_round_trip() {
    for left in [Some(Duration::from_micros(7_654_321)), None] {
        let response: PollSocketResponse = PollSocketResponse::new(0x45, left);
        let decoded: PollSocketResponse = PollSocketResponse::from_bytes(response.into_bytes());
        assert_eq!(decoded.revents(), 0x45);
        assert_eq!(decoded.left(), left);
    }
}
