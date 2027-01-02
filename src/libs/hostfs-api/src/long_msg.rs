// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Multi-part (long) message wire format for hostfs operations that carry file paths.
//!
//! Operations that carry file paths (open, rename, unlink, mkdir, rmdir) may exceed the
//! 36-byte inline limit of single-message encoding. This module defines the wire format
//! for these requests that is split into [`SystemCallMessagePart`] chunks on the sending
//! side (vfsd) and reassembled on the receiving side (hostfsd).
//!
//! # Path Length Limit
//!
//! Path lengths are encoded as 16-bit unsigned integers, so each full path string
//! carried by these messages is limited to [`MAX_PATH_LEN`] (65 535) bytes. For
//! [`rename`-style operations](LongRenameRequest), this limit applies independently
//! to each of the old and new paths.
//!
//! # Wire Format (little-endian)
//!
//! - **Open**: `[op_id:4][base:4][flags:4][mode:4][path_len:2][path:N]`
//! - **Unlink**: `[op_id:4][base:4][path_len:2][path:N]`
//! - **Rmdir**: `[op_id:4][base:4][path_len:2][path:N]`
//! - **Mkdir**: `[op_id:4][base:4][mode:4][path_len:2][path:N]`
//! - **Rename**: `[op_id:4][old_base:4][new_base:4][old_path_len:2][new_path_len:2][old_path:N]
//!   [new_path:M]`
//! - **Link**: `[op_id:4][old_base:4][new_base:4][flags:4][old_path_len:2][new_path_len:2]
//!   [old_path:N][new_path:M]`
//! - **Symlink**: `[op_id:4][base:4][target_len:2][linkpath_len:2][target:N][linkpath:M]`
//! - **Readlink**: `[op_id:4][base:4][path_len:2][path:N]`
//! - **Lstat**: `[op_id:4][base:4][path_len:2][path:N]`
//! - **ChownAt**: `[op_id:4][base:4][owner:4][group:4][flags:4][path_len:2][path:N]`
//! - **Update times**: `[op_id:4][base:4][flags:4][times:32][path_len:2][path:N]`
//! - **Mode/path**: `[op_id:4][base:4][mode:4][flags:4][path_len:2][path:N]`
//!
//! # Base Descriptors
//!
//! Each path of a request follows its base: the remote descriptor of the directory that the path
//! is relative to, as for the directory descriptor of an `*at()` call, or [`HOSTFS_NO_BASE`] for a
//! path relative to the hostfs mount point. The target of a symbolic link is stored as it is, so
//! the base of a symlink request is that of its `linkpath`. The inline single-message requests
//! carry no base: their paths are relative to the hostfs mount point, and a request with a base
//! uses this multi-part form.
//!
//! # Long Response Format
//!
//! - **Readlink response**: `[op_id:4][status:4][target_len:2][target:N]`. Used by
//!   `HostFsReadlinkResponsePart` messages when the target string exceeds the inline
//!   response capacity. Errors are always reported via the single-message
//!   `HostFsReadlinkResponse` form; the multi-part response is only emitted for a
//!   successful `readlink` whose target does not fit inline.
//! - **ReadDir response**: `[op_id:4][is_dir:1][size:8][name_len:2][name:N]`. Used by
//!   `HostFsReadDirResponsePart` messages when a directory entry name exceeds the
//!   inline `ReadDirEntry` name capacity. The single-message `HostFsReadDirResponse`
//!   form (one inline entry, `name_len == 0` signalling end-of-directory) continues to
//!   carry short names and the end marker; the multi-part response is only emitted for
//!   a single entry whose name does not fit inline.

extern crate alloc;

use alloc::vec::Vec;
use core::mem;

use ::sys::ipc::Message;

use crate::{
    OperationId,
    HOSTFS_NO_BASE,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum length of a single path in the long-message wire format (u16::MAX).
pub const MAX_PATH_LEN: usize = u16::MAX as usize;

/// Maximum size of an assembled multi-part hostfs message.
///
/// This one-page limit accommodates two [`sysapi::limits::PATH_MAX`]-byte paths plus request
/// metadata while bounding the memory reserved for malformed requests.
pub const MAX_LONG_MESSAGE_SIZE: usize = 4 * 1024;

/// Checks whether an assembled multi-part hostfs message has a valid size.
pub const fn is_valid_long_message_size(size: usize) -> bool {
    size > 0 && size <= MAX_LONG_MESSAGE_SIZE
}

/// Header size for long open: op_id(4) + base(4) + flags(4) + mode(4) + path_len(2) = 18.
pub const OPEN_HEADER_SIZE: usize = 18;

/// Header size for long unlink: op_id(4) + base(4) + path_len(2) = 10
pub const UNLINK_HEADER_SIZE: usize = 10;

/// Header size for long rmdir: op_id(4) + base(4) + path_len(2) = 10
pub const RMDIR_HEADER_SIZE: usize = 10;

/// Header size for long mkdir: op_id(4) + base(4) + mode(4) + path_len(2) = 14
pub const MKDIR_HEADER_SIZE: usize = 14;

/// Header size for long rename: op_id(4) + old_base(4) + new_base(4) + old_path_len(2) +
/// new_path_len(2) = 16
pub const RENAME_HEADER_SIZE: usize = 16;

/// Size of an operation identifier.
const SIZE_OF_OPERATION_ID: usize = mem::size_of::<u32>();
/// Size of the base descriptor of a path.
const SIZE_OF_BASE: usize = mem::size_of::<i32>();
/// Offset of the base descriptor of the first path of a request, which follows its operation
/// identifier.
const OFFSET_OF_BASE: usize = SIZE_OF_OPERATION_ID;
/// Size of request flags.
const SIZE_OF_FLAGS: usize = mem::size_of::<i32>();
/// Size of a path length.
const SIZE_OF_PATH_LEN: usize = mem::size_of::<u16>();
/// Offset of the link flags, which follow the bases of both paths.
const LINK_OFFSET_OF_FLAGS: usize = OFFSET_OF_BASE + 2 * SIZE_OF_BASE;
/// Offset of the old path length.
const LINK_OFFSET_OF_OLD_PATH_LEN: usize = LINK_OFFSET_OF_FLAGS + SIZE_OF_FLAGS;
/// Offset of the new path length.
const LINK_OFFSET_OF_NEW_PATH_LEN: usize = LINK_OFFSET_OF_OLD_PATH_LEN + SIZE_OF_PATH_LEN;
/// Header size for long link.
pub const LINK_HEADER_SIZE: usize = LINK_OFFSET_OF_NEW_PATH_LEN + SIZE_OF_PATH_LEN;

/// Header size for long symlink: op_id(4) + base(4) + target_len(2) + linkpath_len(2) = 12
pub const SYMLINK_HEADER_SIZE: usize = 12;

/// Header size for long readlink: op_id(4) + base(4) + path_len(2) = 10
pub const READLINK_HEADER_SIZE: usize = 10;

/// Header size for long lstat: op_id(4) + base(4) + path_len(2) = 10
pub const LSTAT_HEADER_SIZE: usize = 10;

/// Header size for long chownat: op_id(4) + base(4) + owner(4) + group(4) + flags(4) +
/// path_len(2) = 22.
pub const CHOWNAT_HEADER_SIZE: usize = 22;

/// Header size for long timestamp update: op_id(4) + base(4) + flags(4) + times(32) +
/// path_len(2) = 46.
pub const UPDATE_TIMES_HEADER_SIZE: usize = 4 + 4 + 4 + 2 * ::sysapi::time::timespec::WIRE_SIZE + 2;
/// Size of a file mode.
const SIZE_OF_MODE: usize = mem::size_of::<i32>();
/// Offset of the file mode, which follows the base.
const MODE_PATH_OFFSET_OF_MODE: usize = OFFSET_OF_BASE + SIZE_OF_BASE;
/// Offset of the mode/path flags.
const MODE_PATH_OFFSET_OF_FLAGS: usize = MODE_PATH_OFFSET_OF_MODE + SIZE_OF_MODE;
/// Offset of the mode/path length.
const MODE_PATH_OFFSET_OF_PATH_LEN: usize = MODE_PATH_OFFSET_OF_FLAGS + SIZE_OF_FLAGS;
/// Header size for a long mode/path request.
pub const MODE_PATH_HEADER_SIZE: usize = MODE_PATH_OFFSET_OF_PATH_LEN + SIZE_OF_PATH_LEN;

/// Header size for the long Readlink *response* body:
/// `op_id(4) + status(4) + target_len(2) = 10`.
pub const READLINK_RESPONSE_HEADER_SIZE: usize = 10;

/// Header size for the long ReadDir *response* body:
/// `op_id(4) + is_dir(1) + size(8) + name_len(2) = 15`.
pub const READDIR_RESPONSE_HEADER_SIZE: usize = 15;

/// Maximum number of body bytes that can be carried by a single multi-part
/// long-response message.
///
/// Derived from the wire layout enforced by [`build_long_response_part`]: the
/// outer `SystemCallMessage` header (2 bytes), request identifier (4 bytes), the inner
/// `SystemCallMessagePart` framing (`total_parts:2 + part_number:2 + payload_size:1` = 5 bytes),
/// and then the body chunk. Total framing overhead is 11 bytes, so the per-part chunk cap is
/// `Message::PAYLOAD_SIZE - 11`.
pub const LONG_RESPONSE_CHUNK_SIZE: usize = Message::PAYLOAD_SIZE - 11;

//==================================================================================================
// Request Paths
//==================================================================================================

/// A path of a long request, and the base descriptor that it is relative to.
///
/// A plain byte slice converts to a path relative to the hostfs mount point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestPath<'a> {
    /// Remote descriptor of the directory that the path is relative to, or [`HOSTFS_NO_BASE`].
    base: i32,
    /// Bytes of the path.
    path: &'a [u8],
}

impl<'a> RequestPath<'a> {
    /// Returns `path`, relative to the directory that the remote descriptor `base` refers to, or to
    /// the hostfs mount point if `base` is [`HOSTFS_NO_BASE`].
    pub const fn at(base: i32, path: &'a [u8]) -> Self {
        Self { base, path }
    }

    /// Returns the remote descriptor of the directory that the path is relative to, or
    /// [`HOSTFS_NO_BASE`].
    pub const fn base(&self) -> i32 {
        self.base
    }

    /// Returns the bytes of the path.
    pub const fn path(&self) -> &'a [u8] {
        self.path
    }
}

impl<'a> From<&'a [u8]> for RequestPath<'a> {
    fn from(path: &'a [u8]) -> Self {
        Self::at(HOSTFS_NO_BASE, path)
    }
}

impl<'a, const N: usize> From<&'a [u8; N]> for RequestPath<'a> {
    fn from(path: &'a [u8; N]) -> Self {
        Self::at(HOSTFS_NO_BASE, path)
    }
}

/// Reads the base descriptor of path `index` of an assembled long request: `0` for its first path,
/// and `1` for the new path of a rename or a link.
#[cfg(feature = "std")]
fn base_of(bytes: &[u8], index: usize) -> Option<i32> {
    let start: usize = OFFSET_OF_BASE + index * SIZE_OF_BASE;
    Some(i32::from_le_bytes(bytes.get(start..start + SIZE_OF_BASE)?.try_into().ok()?))
}

//==================================================================================================
// Long-response Deserialization (no_std-friendly)
//==================================================================================================

/// Result of deserializing the body of a long READLINK *response*.
///
/// The `target` field borrows directly from the input buffer; no allocation is
/// performed. This makes the helper usable from `no_std` callers (e.g., vfsd).
pub struct LongReadlinkResponse<'a> {
    /// Operation identifier echoed by hostfsd. Matches the request's `op_id`.
    pub op_id: crate::OperationId,
    /// Status code (`0` on success, negative `HOSTFS_ERR_*` value on failure).
    pub status: i32,
    /// Symbolic-link target bytes, exactly `target_len` long.
    pub target: &'a [u8],
}

/// Deserializes the body of a long READLINK response.
///
/// `bytes` is the assembled body in wire format
/// `[op_id:4][status:4][target_len:2][target:N]`. Returns `None` if the buffer is
/// shorter than the declared header, or if the declared `target_len` exceeds the
/// remainder of the buffer.
pub fn deserialize_long_readlink_response(bytes: &[u8]) -> Option<LongReadlinkResponse<'_>> {
    if bytes.len() < READLINK_RESPONSE_HEADER_SIZE {
        return None;
    }
    let op_id: crate::OperationId =
        crate::OperationId::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let status: i32 = i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let target_len: usize = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let target_start: usize = READLINK_RESPONSE_HEADER_SIZE;
    let target_end: usize = target_start.checked_add(target_len)?;
    if bytes.len() < target_end {
        return None;
    }
    Some(LongReadlinkResponse {
        op_id,
        status,
        target: &bytes[target_start..target_end],
    })
}

/// Builds a single multi-part long-response message payload.
///
/// Wire layout (within `Message::PAYLOAD_SIZE`):
///
/// ```text
/// bytes  0..2   : outer SystemCallMessageKind discriminant (u16, native-endian)
/// bytes  2..6   : request identifier / hostfs op_id (u32, native-endian)
/// bytes  6..8   : total_parts (u16 LE)
/// bytes  8..10  : part_number (u16 LE)
/// byte   10     : payload_size (u8)
/// bytes 11..    : payload chunk (`chunk.len()` bytes)
/// ```
///
/// This mirrors the existing multi-part *request* wire format: the inner
/// `SystemCallMessagePart` fields (`total_parts`, `part_number`, `payload_size`,
/// payload) are encoded into the outer `SystemCallMessage` payload so the receiver
/// can decode it with the standard
/// `SystemCallMessage::try_from_bytes` → `SystemCallMessagePart::from_bytes` path.
///
/// `kind_value` is the outer `SystemCallMessageKind` discriminant (as a raw
/// `u16`) of the *Part* response variant being emitted (e.g.
/// `SystemCallMessageKind::HostFsReadlinkResponsePart as u16`). It is taken as a
/// raw value so this crate does not need to depend on the `syscall` crate.
///
/// The request `op_id` is echoed as the outer request identifier and remains in the first four
/// bytes of the assembled body for compatibility with the hostfs response assembler.
///
/// `chunk` must not exceed [`LONG_RESPONSE_CHUNK_SIZE`]. The byte at offset 10 encodes the chunk
/// length, so it must also fit in a `u8`.
///
/// Returns `None` if `chunk` does not fit in the message payload.
pub fn build_long_response_part(
    kind_value: u16,
    op_id: OperationId,
    total_parts: u16,
    part_number: u16,
    chunk: &[u8],
) -> Option<[u8; Message::PAYLOAD_SIZE]> {
    // The chunk length is written into a single byte at offset 10 and must also fit
    // within the outer Message payload after the 11-byte framing header.
    if chunk.len() > LONG_RESPONSE_CHUNK_SIZE || chunk.len() > u8::MAX as usize {
        return None;
    }

    let mut out: [u8; Message::PAYLOAD_SIZE] = [0u8; Message::PAYLOAD_SIZE];
    // Outer SystemCallMessage header.
    out[0..2].copy_from_slice(&kind_value.to_ne_bytes());
    // Outer request identifier, using the existing hostfs operation identifier.
    out[2..6].copy_from_slice(&op_id.raw().to_ne_bytes());
    // Inner SystemCallMessagePart fields, encoded little-endian to match
    // `SystemCallMessagePart::from_bytes` on the receiving side. Offsets are
    // relative to the outer Message::PAYLOAD because SystemCallMessage::PAYLOAD starts at byte 6.
    out[6..8].copy_from_slice(&total_parts.to_le_bytes());
    out[8..10].copy_from_slice(&part_number.to_le_bytes());
    out[10] = chunk.len() as u8;
    out[11..11 + chunk.len()].copy_from_slice(chunk);
    Some(out)
}

/// Maximum number of chunks a single long response stream may contain.
///
/// `total_parts` and `part_number` are encoded as `u16` in the
/// `SystemCallMessagePart` framing, so the assembled body cannot be split into
/// more than `u16::MAX` parts without producing a malformed (wrapped) stream.
pub const MAX_LONG_RESPONSE_PARTS: usize = u16::MAX as usize;

/// Splits an assembled long-response `body` into a sequence of framed multi-part
/// payloads, each stamped with `kind_value` as the outer
/// `SystemCallMessageKind` discriminant.
///
/// `body` is chunked into [`LONG_RESPONSE_CHUNK_SIZE`]-byte slices; each slice is
/// wrapped with [`build_long_response_part`] using `total_parts =
/// ceil(body.len() / LONG_RESPONSE_CHUNK_SIZE)` and a sequential `part_number`.
///
/// Returns `None` if `body` would require more than [`MAX_LONG_RESPONSE_PARTS`]
/// chunks (i.e. its chunk count does not fit in the `u16` wire-format field),
/// to avoid producing a malformed stream with wrapped `total_parts`/`part_number`
/// values. Otherwise returns a `Vec` that is non-empty for a non-empty `body`;
/// callers are responsible for queueing/distributing the resulting parts (e.g.
/// writing the first into a response slot and pushing the rest onto a tail queue).
pub fn chunk_long_response(
    kind_value: u16,
    op_id: OperationId,
    body: &[u8],
) -> Option<Vec<[u8; Message::PAYLOAD_SIZE]>> {
    let chunk_size: usize = LONG_RESPONSE_CHUNK_SIZE;
    let total_parts_usize: usize = body.len().div_ceil(chunk_size);
    if total_parts_usize > MAX_LONG_RESPONSE_PARTS {
        return None;
    }
    let total_parts: u16 = total_parts_usize as u16;
    let mut parts: Vec<[u8; Message::PAYLOAD_SIZE]> = Vec::with_capacity(total_parts_usize);
    for (part_number, chunk) in body.chunks(chunk_size).enumerate() {
        parts.push(build_long_response_part(
            kind_value,
            op_id,
            total_parts,
            part_number as u16,
            chunk,
        )?);
    }
    Some(parts)
}

/// Serializes the body of a long READLINK *response*.
///
/// Wire format: `[op_id:4][status:4][target_len:2][target:N]` (see
/// [`READLINK_RESPONSE_HEADER_SIZE`]). This is the inverse of
/// [`deserialize_long_readlink_response`]. Returns `None` if `target` is longer
/// than [`MAX_PATH_LEN`].
pub fn serialize_long_readlink_response(
    op_id: OperationId,
    status: i32,
    target: &[u8],
) -> Option<Vec<u8>> {
    let target_len: u16 = u16::try_from(target.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(READLINK_RESPONSE_HEADER_SIZE + target.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&status.to_le_bytes());
    buf.extend_from_slice(&target_len.to_le_bytes());
    buf.extend_from_slice(target);
    Some(buf)
}

/// Result of deserializing the body of a long READDIR *response*.
///
/// The `name` field borrows directly from the input buffer; no allocation is
/// performed, making the helper usable from `no_std` callers (e.g., vfsd).
pub struct LongReaddirResponse<'a> {
    /// Operation identifier echoed by hostfsd. Matches the request's `op_id`.
    pub op_id: crate::OperationId,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// File size in bytes.
    pub size: u64,
    /// Entry name bytes, exactly `name_len` long.
    pub name: &'a [u8],
}

/// Serializes the body of a long READDIR *response*.
///
/// Wire format: `[op_id:4][is_dir:1][size:8][name_len:2][name:N]` (see
/// [`READDIR_RESPONSE_HEADER_SIZE`]). This is the inverse of
/// [`deserialize_long_readdir_response`]. Returns `None` if `name` is longer than
/// [`MAX_PATH_LEN`] (the `u16` name-length field cannot represent it).
pub fn serialize_long_readdir_response(
    op_id: OperationId,
    is_dir: bool,
    size: u64,
    name: &[u8],
) -> Option<Vec<u8>> {
    let name_len: u16 = u16::try_from(name.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(READDIR_RESPONSE_HEADER_SIZE + name.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.push(if is_dir { 1 } else { 0 });
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(name);
    Some(buf)
}

/// Deserializes the body of a long READDIR response.
///
/// `bytes` is the assembled body in wire format
/// `[op_id:4][is_dir:1][size:8][name_len:2][name:N]`. Returns `None` if the buffer is
/// shorter than the declared header, or if the declared `name_len` exceeds the
/// remainder of the buffer.
pub fn deserialize_long_readdir_response(bytes: &[u8]) -> Option<LongReaddirResponse<'_>> {
    if bytes.len() < READDIR_RESPONSE_HEADER_SIZE {
        return None;
    }
    let op_id: crate::OperationId =
        crate::OperationId::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let is_dir: bool = bytes[4] != 0;
    let size: u64 = u64::from_le_bytes([
        bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11], bytes[12],
    ]);
    let name_len: usize = u16::from_le_bytes([bytes[13], bytes[14]]) as usize;
    let name_start: usize = READDIR_RESPONSE_HEADER_SIZE;
    let name_end: usize = name_start.checked_add(name_len)?;
    if bytes.len() < name_end {
        return None;
    }
    Some(LongReaddirResponse {
        op_id,
        is_dir,
        size,
        name: &bytes[name_start..name_end],
    })
}

//==================================================================================================
// Deserialization (hostfsd, std)
//==================================================================================================

/// Deserializes the operation identifier, base, and path of a long request that carries only a
/// path.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`, where `header_size` is the size of the
/// `op_id`, `base`, and `path_len` fields. Returns `None` if `bytes` is shorter than the header plus
/// the declared path, or if the path is not valid UTF-8.
#[cfg(feature = "std")]
fn deserialize_long_path_request(
    bytes: &[u8],
    header_size: usize,
) -> Option<(OperationId, i32, std::string::String)> {
    if bytes.len() < header_size {
        return None;
    }
    let op_id: OperationId =
        OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let base: i32 = base_of(bytes, 0)?;
    let path_len: usize = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    if bytes.len() < header_size + path_len {
        return None;
    }
    let path: std::string::String =
        std::string::String::from_utf8(bytes[header_size..header_size + path_len].to_vec()).ok()?;
    Some((op_id, base, path))
}

/// Result of deserializing a long OPEN request.
#[cfg(feature = "std")]
pub struct LongOpenRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub flags: i32,
    pub mode: u32,
    pub path: std::string::String,
}

/// Deserializes a long OPEN request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_open(bytes: &[u8]) -> Option<LongOpenRequest> {
    if bytes.len() < OPEN_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let base = base_of(bytes, 0)?;
    let flags = i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let mode = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let path_len = u16::from_le_bytes([bytes[16], bytes[17]]) as usize;
    if bytes.len() < OPEN_HEADER_SIZE + path_len {
        return None;
    }
    let path = std::string::String::from_utf8(
        bytes[OPEN_HEADER_SIZE..OPEN_HEADER_SIZE + path_len].to_vec(),
    )
    .ok()?;
    Some(LongOpenRequest {
        op_id,
        base,
        flags,
        mode,
        path,
    })
}

/// Result of deserializing a long UNLINK request.
#[cfg(feature = "std")]
pub struct LongUnlinkRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub path: std::string::String,
}

/// Deserializes a long UNLINK request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_unlink(bytes: &[u8]) -> Option<LongUnlinkRequest> {
    let (op_id, base, path): (OperationId, i32, std::string::String) =
        deserialize_long_path_request(bytes, UNLINK_HEADER_SIZE)?;
    Some(LongUnlinkRequest { op_id, base, path })
}

/// Result of deserializing a long RMDIR request.
#[cfg(feature = "std")]
pub struct LongRmdirRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub path: std::string::String,
}

/// Deserializes a long RMDIR request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_rmdir(bytes: &[u8]) -> Option<LongRmdirRequest> {
    let (op_id, base, path): (OperationId, i32, std::string::String) =
        deserialize_long_path_request(bytes, RMDIR_HEADER_SIZE)?;
    Some(LongRmdirRequest { op_id, base, path })
}

/// Result of deserializing a long MKDIR request.
#[cfg(feature = "std")]
pub struct LongMkdirRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub mode: u32,
    pub path: std::string::String,
}

/// Deserializes a long MKDIR request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_mkdir(bytes: &[u8]) -> Option<LongMkdirRequest> {
    if bytes.len() < MKDIR_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let base = base_of(bytes, 0)?;
    let mode = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let path_len = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    if bytes.len() < MKDIR_HEADER_SIZE + path_len {
        return None;
    }
    let path = std::string::String::from_utf8(
        bytes[MKDIR_HEADER_SIZE..MKDIR_HEADER_SIZE + path_len].to_vec(),
    )
    .ok()?;
    Some(LongMkdirRequest {
        op_id,
        base,
        mode,
        path,
    })
}

/// Result of deserializing a long RENAME request.
#[cfg(feature = "std")]
pub struct LongRenameRequest {
    pub op_id: OperationId,
    /// Base descriptor of the old path.
    pub old_base: i32,
    /// Base descriptor of the new path.
    pub new_base: i32,
    pub old_path: std::string::String,
    pub new_path: std::string::String,
}

/// Deserializes a long RENAME request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_rename(bytes: &[u8]) -> Option<LongRenameRequest> {
    if bytes.len() < RENAME_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let old_base = base_of(bytes, 0)?;
    let new_base = base_of(bytes, 1)?;
    let old_path_len = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let new_path_len = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
    if bytes.len() < RENAME_HEADER_SIZE + old_path_len + new_path_len {
        return None;
    }
    let old_start = RENAME_HEADER_SIZE;
    let new_start = old_start + old_path_len;
    let old_path =
        std::string::String::from_utf8(bytes[old_start..old_start + old_path_len].to_vec()).ok()?;
    let new_path =
        std::string::String::from_utf8(bytes[new_start..new_start + new_path_len].to_vec()).ok()?;
    Some(LongRenameRequest {
        op_id,
        old_base,
        new_base,
        old_path,
        new_path,
    })
}

/// Result of deserializing a long LINK request.
#[cfg(feature = "std")]
pub struct LongLinkRequest {
    pub op_id: OperationId,
    /// Base descriptor of the old path.
    pub old_base: i32,
    /// Base descriptor of the new path.
    pub new_base: i32,
    pub flags: i32,
    pub old_path: std::string::String,
    pub new_path: std::string::String,
}

/// Deserializes a long LINK request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_link(bytes: &[u8]) -> Option<LongLinkRequest> {
    if bytes.len() < LINK_HEADER_SIZE {
        return None;
    }
    let op_id =
        OperationId::new(u32::from_le_bytes(bytes[..SIZE_OF_OPERATION_ID].try_into().ok()?));
    let old_base = base_of(bytes, 0)?;
    let new_base = base_of(bytes, 1)?;
    let flags = i32::from_le_bytes(
        bytes[LINK_OFFSET_OF_FLAGS..LINK_OFFSET_OF_OLD_PATH_LEN]
            .try_into()
            .ok()?,
    );
    let old_path_len = u16::from_le_bytes(
        bytes[LINK_OFFSET_OF_OLD_PATH_LEN..LINK_OFFSET_OF_NEW_PATH_LEN]
            .try_into()
            .ok()?,
    ) as usize;
    let new_path_len = u16::from_le_bytes(
        bytes[LINK_OFFSET_OF_NEW_PATH_LEN..LINK_HEADER_SIZE]
            .try_into()
            .ok()?,
    ) as usize;
    if bytes.len() < LINK_HEADER_SIZE + old_path_len + new_path_len {
        return None;
    }
    let old_start = LINK_HEADER_SIZE;
    let new_start = old_start + old_path_len;
    let old_path =
        std::string::String::from_utf8(bytes[old_start..old_start + old_path_len].to_vec()).ok()?;
    let new_path =
        std::string::String::from_utf8(bytes[new_start..new_start + new_path_len].to_vec()).ok()?;
    Some(LongLinkRequest {
        op_id,
        old_base,
        new_base,
        flags,
        old_path,
        new_path,
    })
}

/// Result of deserializing a long SYMLINK request.
///
/// `target` is the textual target stored in the symbolic link (interpreted verbatim;
/// it is not validated to be a sandbox-relative path). `linkpath` is the path of the
/// link to be created.
#[cfg(feature = "std")]
pub struct LongSymlinkRequest {
    pub op_id: OperationId,
    /// Base descriptor of the link path.
    pub base: i32,
    pub target: std::string::String,
    pub linkpath: std::string::String,
}

/// Deserializes a long SYMLINK request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_symlink(bytes: &[u8]) -> Option<LongSymlinkRequest> {
    if bytes.len() < SYMLINK_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let base = base_of(bytes, 0)?;
    let target_len = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let linkpath_len = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
    if bytes.len() < SYMLINK_HEADER_SIZE + target_len + linkpath_len {
        return None;
    }
    let target_start = SYMLINK_HEADER_SIZE;
    let linkpath_start = target_start + target_len;
    let target =
        std::string::String::from_utf8(bytes[target_start..target_start + target_len].to_vec())
            .ok()?;
    let linkpath = std::string::String::from_utf8(
        bytes[linkpath_start..linkpath_start + linkpath_len].to_vec(),
    )
    .ok()?;
    Some(LongSymlinkRequest {
        op_id,
        base,
        target,
        linkpath,
    })
}

/// Result of deserializing a long READLINK request.
#[cfg(feature = "std")]
pub struct LongReadlinkRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub path: std::string::String,
}

/// Deserializes a long READLINK request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_readlink(bytes: &[u8]) -> Option<LongReadlinkRequest> {
    let (op_id, base, path): (OperationId, i32, std::string::String) =
        deserialize_long_path_request(bytes, READLINK_HEADER_SIZE)?;
    Some(LongReadlinkRequest { op_id, base, path })
}

/// Result of deserializing a long LSTAT request.
#[cfg(feature = "std")]
pub struct LongLstatRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub path: std::string::String,
}

/// Deserializes a long LSTAT request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_lstat(bytes: &[u8]) -> Option<LongLstatRequest> {
    let (op_id, base, path): (OperationId, i32, std::string::String) =
        deserialize_long_path_request(bytes, LSTAT_HEADER_SIZE)?;
    Some(LongLstatRequest { op_id, base, path })
}

/// Result of deserializing a long CHOWNAT request.
#[cfg(feature = "std")]
pub struct LongChownAtRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub owner: u32,
    pub group: u32,
    pub flags: i32,
    pub path: std::string::String,
}

/// Deserializes a long CHOWNAT request from assembled bytes.
#[cfg(feature = "std")]
pub fn deserialize_long_chownat(bytes: &[u8]) -> Option<LongChownAtRequest> {
    if bytes.len() < CHOWNAT_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let base = base_of(bytes, 0)?;
    let owner = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let group = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let flags = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let path_len = u16::from_le_bytes([bytes[20], bytes[21]]) as usize;
    if bytes.len() < CHOWNAT_HEADER_SIZE + path_len {
        return None;
    }
    let path = std::string::String::from_utf8(
        bytes[CHOWNAT_HEADER_SIZE..CHOWNAT_HEADER_SIZE + path_len].to_vec(),
    )
    .ok()?;
    Some(LongChownAtRequest {
        op_id,
        base,
        owner,
        group,
        flags,
        path,
    })
}

/// Result of deserializing a long path-based timestamp update request.
#[cfg(feature = "std")]
pub struct LongUpdateTimesRequest {
    pub op_id: OperationId,
    /// Base descriptor of the path.
    pub base: i32,
    pub flags: i32,
    pub times: [::sysapi::time::timespec; 2],
    pub path: std::string::String,
}

/// Deserializes a long path-based timestamp update request.
#[cfg(feature = "std")]
pub fn deserialize_long_update_times(bytes: &[u8]) -> Option<LongUpdateTimesRequest> {
    use ::sysapi::time::timespec;

    if bytes.len() < UPDATE_TIMES_HEADER_SIZE {
        return None;
    }
    let op_id = OperationId::new(u32::from_le_bytes(bytes[0..4].try_into().ok()?));
    let base = base_of(bytes, 0)?;
    let flags = i32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let times_start: usize = 12;
    let times = [
        timespec::try_from_bytes(&bytes[times_start..times_start + timespec::WIRE_SIZE]).ok()?,
        timespec::try_from_bytes(
            &bytes[times_start + timespec::WIRE_SIZE..times_start + 2 * timespec::WIRE_SIZE],
        )
        .ok()?,
    ];
    let path_len_start: usize = times_start + 2 * timespec::WIRE_SIZE;
    let path_len =
        u16::from_le_bytes(bytes[path_len_start..path_len_start + 2].try_into().ok()?) as usize;
    let path_start: usize = UPDATE_TIMES_HEADER_SIZE;
    let path_end: usize = path_start.checked_add(path_len)?;
    let path = std::string::String::from_utf8(bytes.get(path_start..path_end)?.to_vec()).ok()?;
    Some(LongUpdateTimesRequest {
        op_id,
        base,
        flags,
        times,
        path,
    })
}

/// Result of deserializing a path request carrying a mode and flags.
#[cfg(feature = "std")]
pub struct LongModePathRequest {
    op_id: OperationId,
    base: i32,
    mode: i32,
    flags: i32,
    path: std::string::String,
}

#[cfg(feature = "std")]
impl LongModePathRequest {
    /// Returns the operation identifier.
    pub const fn op_id(&self) -> OperationId {
        self.op_id
    }

    /// Returns the base descriptor of the path.
    pub const fn base(&self) -> i32 {
        self.base
    }

    /// Returns the requested file mode.
    pub const fn mode(&self) -> i32 {
        self.mode
    }

    /// Returns the request flags.
    pub const fn flags(&self) -> i32 {
        self.flags
    }

    /// Returns the requested path.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Deserializes a long mode/path request.
#[cfg(feature = "std")]
pub fn deserialize_long_mode_path(bytes: &[u8]) -> Option<LongModePathRequest> {
    if bytes.len() < MODE_PATH_HEADER_SIZE {
        return None;
    }
    let op_id =
        OperationId::new(u32::from_le_bytes(bytes[..SIZE_OF_OPERATION_ID].try_into().ok()?));
    let base = base_of(bytes, 0)?;
    let mode = i32::from_le_bytes(
        bytes[MODE_PATH_OFFSET_OF_MODE..MODE_PATH_OFFSET_OF_FLAGS]
            .try_into()
            .ok()?,
    );
    let flags = i32::from_le_bytes(
        bytes[MODE_PATH_OFFSET_OF_FLAGS..MODE_PATH_OFFSET_OF_PATH_LEN]
            .try_into()
            .ok()?,
    );
    let path_len = u16::from_le_bytes(
        bytes[MODE_PATH_OFFSET_OF_PATH_LEN..MODE_PATH_HEADER_SIZE]
            .try_into()
            .ok()?,
    ) as usize;
    let path_end = MODE_PATH_HEADER_SIZE.checked_add(path_len)?;
    if bytes.len() < path_end {
        return None;
    }
    let path =
        std::string::String::from_utf8(bytes[MODE_PATH_HEADER_SIZE..path_end].to_vec()).ok()?;
    Some(LongModePathRequest {
        op_id,
        base,
        mode,
        flags,
        path,
    })
}

//==================================================================================================
// Serialization (vfsd, no_std + alloc)
//==================================================================================================

/// Serializes the body of a long request that carries only a path.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`, where `header_size` is the size of the
/// `op_id`, `base`, and `path_len` fields. Returns `None` if `path` is longer than
/// [`MAX_PATH_LEN`].
fn serialize_long_path_request(
    op_id: OperationId,
    path: RequestPath<'_>,
    header_size: usize,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'_> = path;
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(header_size + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

/// Serializes the body of a long OPEN request.
///
/// Wire format: `[op_id:4][base:4][flags:4][mode:4][path_len:2][path:N]`. Returns `None` if
/// `path` is longer than [`MAX_PATH_LEN`].
pub fn serialize_long_open_request<'a>(
    op_id: OperationId,
    flags: i32,
    mode: u32,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'a> = path.into();
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(OPEN_HEADER_SIZE + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&mode.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

/// Serializes the body of a long UNLINK request.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`. Returns `None` if `path` is
/// longer than [`MAX_PATH_LEN`].
pub fn serialize_long_unlink_request<'a>(
    op_id: OperationId,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    serialize_long_path_request(op_id, path.into(), UNLINK_HEADER_SIZE)
}

/// Serializes the body of a long RMDIR request.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`. Returns `None` if `path` is
/// longer than [`MAX_PATH_LEN`].
pub fn serialize_long_rmdir_request<'a>(
    op_id: OperationId,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    serialize_long_path_request(op_id, path.into(), RMDIR_HEADER_SIZE)
}

/// Serializes the body of a long MKDIR request.
///
/// Wire format: `[op_id:4][base:4][mode:4][path_len:2][path:N]`. Returns `None` if `path`
/// is longer than [`MAX_PATH_LEN`].
pub fn serialize_long_mkdir_request<'a>(
    op_id: OperationId,
    mode: u32,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'a> = path.into();
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(MKDIR_HEADER_SIZE + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&mode.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

/// Serializes the body of a long RENAME request.
///
/// Wire format:
/// `[op_id:4][old_base:4][new_base:4][old_path_len:2][new_path_len:2][old_path:N][new_path:M]`.
/// Returns `None` if either path is longer than [`MAX_PATH_LEN`].
pub fn serialize_long_rename_request<'a, 'b>(
    op_id: OperationId,
    old_path: impl Into<RequestPath<'a>>,
    new_path: impl Into<RequestPath<'b>>,
) -> Option<Vec<u8>> {
    let RequestPath {
        base: old_base,
        path: old_path,
    }: RequestPath<'a> = old_path.into();
    let RequestPath {
        base: new_base,
        path: new_path,
    }: RequestPath<'b> = new_path.into();
    let old_path_len: u16 = u16::try_from(old_path.len()).ok()?;
    let new_path_len: u16 = u16::try_from(new_path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(RENAME_HEADER_SIZE + old_path.len() + new_path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&old_base.to_le_bytes());
    buf.extend_from_slice(&new_base.to_le_bytes());
    buf.extend_from_slice(&old_path_len.to_le_bytes());
    buf.extend_from_slice(&new_path_len.to_le_bytes());
    buf.extend_from_slice(old_path);
    buf.extend_from_slice(new_path);
    Some(buf)
}

/// Serializes the body of a long LINK request.
///
/// Wire format: `[op_id:4][old_base:4][new_base:4][flags:4][old_path_len:2][new_path_len:2]
/// [old_path:N][new_path:M]`. Returns `None` if either path is longer than [`MAX_PATH_LEN`].
pub fn serialize_long_link_request<'a, 'b>(
    op_id: OperationId,
    flags: i32,
    old_path: impl Into<RequestPath<'a>>,
    new_path: impl Into<RequestPath<'b>>,
) -> Option<Vec<u8>> {
    let RequestPath {
        base: old_base,
        path: old_path,
    }: RequestPath<'a> = old_path.into();
    let RequestPath {
        base: new_base,
        path: new_path,
    }: RequestPath<'b> = new_path.into();
    let old_path_len: u16 = u16::try_from(old_path.len()).ok()?;
    let new_path_len: u16 = u16::try_from(new_path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(LINK_HEADER_SIZE + old_path.len() + new_path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&old_base.to_le_bytes());
    buf.extend_from_slice(&new_base.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&old_path_len.to_le_bytes());
    buf.extend_from_slice(&new_path_len.to_le_bytes());
    buf.extend_from_slice(old_path);
    buf.extend_from_slice(new_path);
    Some(buf)
}

/// Serializes the body of a long SYMLINK request.
///
/// Wire format: `[op_id:4][base:4][target_len:2][linkpath_len:2][target:N][linkpath:M]`, where
/// `base` is that of `linkpath`. Returns `None` if either string is longer than [`MAX_PATH_LEN`].
pub fn serialize_long_symlink_request<'a>(
    op_id: OperationId,
    target: &[u8],
    linkpath: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath {
        base,
        path: linkpath,
    }: RequestPath<'a> = linkpath.into();
    let target_len: u16 = u16::try_from(target.len()).ok()?;
    let link_len: u16 = u16::try_from(linkpath.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(SYMLINK_HEADER_SIZE + target.len() + linkpath.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&target_len.to_le_bytes());
    buf.extend_from_slice(&link_len.to_le_bytes());
    buf.extend_from_slice(target);
    buf.extend_from_slice(linkpath);
    Some(buf)
}

/// Serializes the body of a long READLINK request.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`. Returns `None` if `path` is
/// longer than [`MAX_PATH_LEN`].
pub fn serialize_long_readlink_request<'a>(
    op_id: OperationId,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    serialize_long_path_request(op_id, path.into(), READLINK_HEADER_SIZE)
}

/// Serializes the body of a long LSTAT request.
///
/// Wire format: `[op_id:4][base:4][path_len:2][path:N]`. Returns `None` if `path` is
/// longer than [`MAX_PATH_LEN`].
pub fn serialize_long_lstat_request<'a>(
    op_id: OperationId,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    serialize_long_path_request(op_id, path.into(), LSTAT_HEADER_SIZE)
}

/// Serializes the body of a long CHOWNAT request.
///
/// Wire format: `[op_id:4][base:4][owner:4][group:4][flags:4][path_len:2][path:N]`.
pub fn serialize_long_chownat_request<'a>(
    op_id: OperationId,
    owner: u32,
    group: u32,
    flags: i32,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'a> = path.into();
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(CHOWNAT_HEADER_SIZE + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&owner.to_le_bytes());
    buf.extend_from_slice(&group.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

/// Serializes a long path-based timestamp update request.
///
/// Wire format: `[op_id:4][base:4][flags:4][times:32][path_len:2][path:N]`.
pub fn serialize_long_update_times_request<'a>(
    op_id: OperationId,
    flags: i32,
    times: &[::sysapi::time::timespec; 2],
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'a> = path.into();
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(UPDATE_TIMES_HEADER_SIZE + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&times[0].to_bytes());
    buf.extend_from_slice(&times[1].to_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

/// Serializes a long mode/path request.
///
/// Wire format: `[op_id:4][base:4][mode:4][flags:4][path_len:2][path:N]`.
pub fn serialize_long_mode_path_request<'a>(
    op_id: OperationId,
    mode: i32,
    flags: i32,
    path: impl Into<RequestPath<'a>>,
) -> Option<Vec<u8>> {
    let RequestPath { base, path }: RequestPath<'a> = path.into();
    let path_len: u16 = u16::try_from(path.len()).ok()?;
    let mut buf: Vec<u8> = Vec::with_capacity(MODE_PATH_HEADER_SIZE + path.len());
    buf.extend_from_slice(&op_id.to_le_bytes());
    buf.extend_from_slice(&base.to_le_bytes());
    buf.extend_from_slice(&mode.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path);
    Some(buf)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
