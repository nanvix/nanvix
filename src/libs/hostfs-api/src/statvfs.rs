// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! File-system statistics response wire format.
//!
//! A file-system statistics request names a remote descriptor, in the format of a
//! [`StatRequest`](crate::StatRequest), or a path, in the format of a long lstat request. The host
//! answers with a [`StatVfsResponse`] and, if it succeeded, a [`StatVfsFilesResponse`].

use crate::HOSTFS_DATA_START;
use ::sys::ipc::Message;

/// Flag of a read-only host file system in [`StatVfsFilesResponse::flags`].
pub const STATVFS_READ_ONLY: u32 = 1;

/// Size of the data of each response.
const DATA_SIZE: usize = 36;
const _: () = assert!(HOSTFS_DATA_START + DATA_SIZE <= Message::PAYLOAD_SIZE);

/// Status and block counts of a host file system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatVfsResponse {
    /// Status code: 0 on success, negative `HOSTFS_ERR_*` on failure.
    pub status: i32,
    /// Fragment size in bytes, the unit of the block counts.
    pub frsize: u64,
    /// Total number of blocks.
    pub blocks: u64,
    /// Number of free blocks.
    pub bfree: u64,
    /// Number of free blocks available to hostfsd.
    pub bavail: u64,
}

/// File-node counts and limits of a host file system, which follow a successful
/// [`StatVfsResponse`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatVfsFilesResponse {
    /// Total number of file nodes, or zero if the host file system does not count them.
    pub files: u64,
    /// Number of free file nodes.
    pub ffree: u64,
    /// Number of free file nodes available to hostfsd.
    pub favail: u64,
    /// Preferred block size in bytes.
    pub bsize: u32,
    /// Maximum filename length.
    pub namemax: u32,
    /// Flags, such as [`STATVFS_READ_ONLY`].
    pub flags: u32,
}

impl StatVfsResponse {
    /// Encodes this response into the message payload.
    pub fn encode(&self, payload: &mut [u8; Message::PAYLOAD_SIZE]) {
        let fields: [&[u8]; 5] = [
            &self.status.to_le_bytes(),
            &self.frsize.to_le_bytes(),
            &self.blocks.to_le_bytes(),
            &self.bfree.to_le_bytes(),
            &self.bavail.to_le_bytes(),
        ];
        encode(payload, &fields);
    }

    /// Decodes this response from the message payload.
    pub fn decode(payload: &[u8; Message::PAYLOAD_SIZE]) -> Self {
        Self {
            status: i32::from_le_bytes(field(payload, 0)),
            frsize: u64::from_le_bytes(field(payload, 4)),
            blocks: u64::from_le_bytes(field(payload, 12)),
            bfree: u64::from_le_bytes(field(payload, 20)),
            bavail: u64::from_le_bytes(field(payload, 28)),
        }
    }
}

impl StatVfsFilesResponse {
    /// Encodes this response into the message payload.
    pub fn encode(&self, payload: &mut [u8; Message::PAYLOAD_SIZE]) {
        let fields: [&[u8]; 6] = [
            &self.files.to_le_bytes(),
            &self.ffree.to_le_bytes(),
            &self.favail.to_le_bytes(),
            &self.bsize.to_le_bytes(),
            &self.namemax.to_le_bytes(),
            &self.flags.to_le_bytes(),
        ];
        encode(payload, &fields);
    }

    /// Decodes this response from the message payload.
    pub fn decode(payload: &[u8; Message::PAYLOAD_SIZE]) -> Self {
        Self {
            files: u64::from_le_bytes(field(payload, 0)),
            ffree: u64::from_le_bytes(field(payload, 8)),
            favail: u64::from_le_bytes(field(payload, 16)),
            bsize: u32::from_le_bytes(field(payload, 24)),
            namemax: u32::from_le_bytes(field(payload, 28)),
            flags: u32::from_le_bytes(field(payload, 32)),
        }
    }
}

/// Writes `fields` one after the other into the data of a payload.
fn encode(payload: &mut [u8; Message::PAYLOAD_SIZE], fields: &[&[u8]]) {
    let mut offset: usize = HOSTFS_DATA_START;
    for field in fields {
        payload[offset..offset + field.len()].copy_from_slice(field);
        offset += field.len();
    }
}

/// Reads the field of `N` bytes at `offset` of the data of a payload.
fn field<const N: usize>(payload: &[u8; Message::PAYLOAD_SIZE], offset: usize) -> [u8; N] {
    let start: usize = HOSTFS_DATA_START + offset;
    let mut bytes: [u8; N] = [0; N];
    bytes.copy_from_slice(&payload[start..start + N]);
    bytes
}

#[cfg(test)]
mod tests;
