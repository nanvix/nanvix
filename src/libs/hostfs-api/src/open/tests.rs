// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Encodes `response` and decodes it back.
fn roundtrip(response: OpenResponse) -> OpenResponse {
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    response.encode(&mut payload);
    OpenResponse::decode(&payload)
}

/// Tests that a response carries the identifier of its file, whatever its kind, or none.
#[test]
fn responses_roundtrip_with_identifiers() {
    let ids: [Option<HostFileId>; 4] = [
        Some(HostFileId::File {
            volume: u64::MAX,
            file: u128::MAX - 1,
        }),
        Some(HostFileId::File { volume: 0, file: 0 }),
        Some(HostFileId::Synthetic(3)),
        None,
    ];
    for id in ids {
        let response: OpenResponse = OpenResponse {
            fd: 42,
            is_dir: 1,
            id,
        };
        assert_eq!(roundtrip(response), response, "the response should roundtrip");
    }
}

/// Tests that a response with an unknown tag identifies no file.
#[test]
fn unknown_tags_identify_no_file() {
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
    let response: OpenResponse = OpenResponse {
        fd: 7,
        is_dir: 0,
        id: Some(HostFileId::Synthetic(1)),
    };
    response.encode(&mut payload);
    payload[HOSTFS_DATA_START + OpenResponse::ID_OFFSET] = u8::MAX;
    assert_eq!(OpenResponse::decode(&payload).id, None, "an unknown tag should identify nothing");
}
