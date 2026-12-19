// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::core::{
    mem::{
        self,
        MaybeUninit,
    },
    ptr,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::sys_types::{
    c_size_t,
    c_ssize_t,
    off_t,
};

//==================================================================================================
// PartialWriteRequest
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct PartialWriteRequest {
    pub fd: i32,
    pub count: u32,
    pub offset: off_t,
    pub buffer: [u8; Self::BUFFER_SIZE],
}
::static_assert::assert_eq_size!(PartialWriteRequest, SystemCallMessage::PAYLOAD_SIZE);
::static_assert::assert_eq!(
    PartialWriteRequest::MESSAGE_BUFFER_OFFSET + PartialWriteRequest::BUFFER_SIZE
        == mem::size_of::<Message>()
);

impl PartialWriteRequest {
    pub const BUFFER_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE
        - mem::size_of::<i32>()
        - mem::size_of::<u32>()
        - mem::size_of::<off_t>();

    /// Offset of the buffer of a request in its message, in bytes.
    const MESSAGE_BUFFER_OFFSET: usize = mem::offset_of!(Message, payload)
        + mem::offset_of!(SystemCallMessage, payload)
        + mem::offset_of!(PartialWriteRequest, buffer);

    fn new(fd: i32, count: c_size_t, offset: off_t, buffer: [u8; Self::BUFFER_SIZE]) -> Self {
        Self {
            fd,
            count,
            offset,
            buffer,
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        fd: i32,
        count: c_size_t,
        offset: off_t,
        buffer: [u8; Self::BUFFER_SIZE],
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: PartialWriteRequest = PartialWriteRequest::new(fd, count, offset, buffer);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::PartialWriteRequest,
            message.into_bytes(),
        );
        let message: Message = Message::new(
            MessageSender::new(ProcessIdentifier::from(i32::from(tid)), tid),
            MessageReceiver::new(destination, ThreadIdentifier::NONE),
            message_type,
            None,
            message.into_bytes(),
        );
        message
    }

    ///
    /// # Description
    ///
    /// Builds a request to write the `count` bytes at `buffer`, as [`Self::build()`] does, without
    /// reading these bytes as `u8` values: they are copied into the message as raw memory, so they
    /// may be uninitialized, such as the padding of a C structure. The rest of the buffer of the
    /// request is zeroed.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread that issues the request.
    /// - `fd`: File descriptor to write to.
    /// - `offset`: Offset to write to.
    /// - `buffer`: Start of the bytes to write.
    /// - `count`: Number of bytes to write.
    /// - `destination`: Process that serves the request.
    /// - `message_type`: Type of the message.
    ///
    /// # Returns
    ///
    /// Upon successful completion, the request is returned. Its header holds valid values, as
    /// [`Self::build()`] sets them, but its payload may hold uninitialized bytes, so it must be sent
    /// without being read as a [`Message`] value. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::InvalidArgument`]: `count` exceeds [`Self::BUFFER_SIZE`].
    ///
    /// # Safety
    ///
    /// `buffer` must be valid for reads of `count` bytes.
    ///
    pub unsafe fn build_raw(
        tid: ThreadIdentifier,
        fd: i32,
        offset: off_t,
        buffer: *const u8,
        count: usize,
        destination: ProcessIdentifier,
        message_type: MessageType,
    ) -> Result<MaybeUninit<Message>, Error> {
        if count > Self::BUFFER_SIZE {
            return Err(Error::new(ErrorCode::InvalidArgument, "write exceeds the request buffer"));
        }

        let mut message: MaybeUninit<Message> = MaybeUninit::new(Self::build(
            tid,
            fd,
            count as c_size_t,
            offset,
            [0; Self::BUFFER_SIZE],
            destination,
            message_type,
        ));
        let data: *mut u8 = message.as_mut_ptr().cast::<u8>();
        // SAFETY: the caller guarantees that `buffer` is valid for reads of `count` bytes, which fit
        // in the buffer of the request. The copy moves them as raw memory, which the message may
        // hold, as it is a `MaybeUninit`.
        unsafe { ptr::copy_nonoverlapping(buffer, data.add(Self::MESSAGE_BUFFER_OFFSET), count) };

        Ok(message)
    }
}

//==================================================================================================
// PartialWriteResponse
//==================================================================================================

#[derive(Debug)]
#[repr(C, packed)]
pub struct PartialWriteResponse {
    pub count: i32,
    _padding: [u8; Self::PADDING_SIZE],
}
::static_assert::assert_eq_size!(PartialWriteResponse, SystemCallMessage::PAYLOAD_SIZE);

impl PartialWriteResponse {
    pub const PADDING_SIZE: usize = SystemCallMessage::PAYLOAD_SIZE - mem::size_of::<i32>();

    fn new(count: c_ssize_t) -> Self {
        Self {
            count,
            _padding: [0; Self::PADDING_SIZE],
        }
    }

    pub fn from_bytes(bytes: [u8; SystemCallMessage::PAYLOAD_SIZE]) -> Self {
        unsafe { mem::transmute(bytes) }
    }

    fn into_bytes(self) -> [u8; SystemCallMessage::PAYLOAD_SIZE] {
        unsafe { mem::transmute(self) }
    }

    pub fn build(
        tid: ThreadIdentifier,
        count: c_ssize_t,
        source: ProcessIdentifier,
        message_type: MessageType,
    ) -> Message {
        let message: PartialWriteResponse = PartialWriteResponse::new(count);
        let message: SystemCallMessage = SystemCallMessage::new(
            SystemCallMessageKind::PartialWriteResponse,
            message.into_bytes(),
        );
        let message: Message = Message::new(
            MessageSender::new(source, ThreadIdentifier::NONE),
            MessageReceiver::new(ProcessIdentifier::from(i32::from(tid)), tid),
            message_type,
            None,
            message.into_bytes(),
        );
        message
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
