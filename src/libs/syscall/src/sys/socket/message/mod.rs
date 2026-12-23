// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::ffi::c_int;

//==================================================================================================
// Modules
//==================================================================================================

mod accept;
mod bind;
mod cancel;
mod connect;
mod getpeername;
mod getsockname;
mod listen;
mod recv;
mod recvfrom;
mod send;
mod sendto;
mod shutdown;
mod socket;
mod socketpair;
mod sockopt;

//==================================================================================================
// Exports
//==================================================================================================

pub use self::{
    accept::{
        AcceptSocketRequest,
        AcceptSocketResponse,
    },
    bind::{
        BindSocketRequest,
        BindSocketResponse,
    },
    cancel::SocketCancel,
    connect::{
        ConnectSocketRequest,
        ConnectSocketResponse,
    },
    getpeername::{
        GetPeerNameRequest,
        GetPeerNameResponse,
    },
    getsockname::{
        GetSockNameRequest,
        GetSockNameResponse,
    },
    listen::{
        ListenSocketRequest,
        ListenSocketResponse,
    },
    recv::{
        ReceiveSocketRequest,
        ReceiveSocketResponse,
    },
    recvfrom::{
        ReceiveFromSocketRequest,
        ReceiveFromSocketResponse,
    },
    send::{
        SendSocketRequest,
        SendSocketResponse,
    },
    sendto::{
        SendToSocketRequest,
        SendToSocketResponse,
    },
    shutdown::{
        ShutdownSocketRequest,
        ShutdownSocketResponse,
    },
    socket::{
        CreateSocketRequest,
        CreateSocketResponse,
    },
    socketpair::{
        CreateSocketPairRequest,
        CreateSocketPairResponse,
    },
    sockopt::{
        SocketOptionRequest,
        SocketOptionResponse,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Decodes a field of a request into the type that it encodes.
///
/// Requests are decoded from payloads that another process wrote, so their fields hold the raw
/// values instead of enums: a value that is not valid for the type must be rejected, not turned
/// into an invalid enum.
///
/// # Parameters
///
/// - `raw`: Raw value of the field.
/// - `reason`: Reason of the error returned when `raw` is not valid.
///
/// # Returns
///
/// On success, this function returns the decoded value. On failure, it returns an error instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `raw` is not a valid value of `T`.
///
fn decode_field<T: TryFrom<c_int>>(raw: c_int, reason: &'static str) -> Result<T, Error> {
    T::try_from(raw).map_err(|_| Error::new(ErrorCode::InvalidArgument, reason))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
mod tests;
