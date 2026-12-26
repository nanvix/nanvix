// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Crate Configuration
//==================================================================================================

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    mem,
    ptr,
    slice,
};
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
        c_void,
    },
    netdb::{
        addrinfo,
        AI_ADDRCONFIG,
        AI_ALL,
        AI_CANONNAME,
        AI_NUMERICHOST,
        AI_NUMERICSERV,
        AI_PASSIVE,
        AI_V4MAPPED,
        EAI_BADFLAGS,
        EAI_FAIL,
        EAI_FAMILY,
        EAI_MEMORY,
        EAI_NONAME,
        EAI_OVERFLOW,
        EAI_SERVICE,
        EAI_SOCKTYPE,
        NI_DGRAM,
        NI_NAMEREQD,
        NI_NOFQDN,
        NI_NUMERICHOST,
        NI_NUMERICSERV,
    },
    netinet_in::{
        in6_addr,
        in_addr,
        sockaddr_in,
        sockaddr_in6,
        sockopt_levels::{
            IPPROTO_TCP,
            IPPROTO_UDP,
        },
        INET6_ADDRSTRLEN,
    },
    sys_socket::{
        sa_family_t,
        sockaddr,
        socket_address_family::{
            AF_INET,
            AF_INET6,
            AF_UNSPEC,
        },
        socket_types::{
            SOCK_DGRAM,
            SOCK_RAW,
            SOCK_STREAM,
        },
        socklen_t,
    },
    sys_types::c_size_t,
};
use ::syslog::{
    trace_libcall,
    trace_syscall,
};

//==================================================================================================
// External Functions
//==================================================================================================

extern "C" {
    fn malloc(size: c_size_t) -> *mut c_void;
    fn free(ptr: *mut c_void);
    fn inet_aton(cp: *const c_char, inp: *mut in_addr) -> c_int;
    fn inet_ntop(af: c_int, src: *const c_void, dst: *mut c_char, size: socklen_t)
        -> *const c_char;
    fn inet_pton(af: c_int, src: *const c_char, dst: *mut c_void) -> c_int;
}

//==================================================================================================
// Constants
//==================================================================================================

/// Set of all recognized `getaddrinfo()` flags.
const AI_MASK: c_int = AI_PASSIVE
    | AI_CANONNAME
    | AI_NUMERICHOST
    | AI_NUMERICSERV
    | AI_V4MAPPED
    | AI_ALL
    | AI_ADDRCONFIG;

/// Set of all recognized `getnameinfo()` flags.
const NI_MASK: c_int = NI_NUMERICHOST | NI_NUMERICSERV | NI_NOFQDN | NI_NAMEREQD | NI_DGRAM;

/// Most addresses that `getaddrinfo()` resolves a host to: an IPv4 and an IPv6 one, for a null host
/// and an unspecified family.
const MAX_ADDRESSES: usize = 2;

/// IPv6 loopback address (`::1`).
const IN6ADDR_LOOPBACK: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// IPv4 loopback address (`127.0.0.1`).
const INADDR_LOOPBACK: [u8; 4] = [127, 0, 0, 1];

/// Character that separates an IPv6 address from the identifier of its scope in text form.
const SCOPE_DELIMITER: u8 = b'%';

/// Most decimal digits of a 32-bit unsigned integer.
const DECIMAL_U32_SIZE: usize = 10;

/// Size of a buffer that holds the text form of any IPv6 address with the identifier of its scope,
/// and a null byte.
const HOST_TEXT_SIZE: usize = INET6_ADDRSTRLEN + 1 + DECIMAL_U32_SIZE;

//==================================================================================================
// Structures
//==================================================================================================

/// Address of a host, in network byte order.
#[derive(Clone, Copy)]
enum HostAddress {
    /// IPv4 address.
    V4([u8; 4]),
    /// IPv6 address, and the identifier of its scope.
    V6([u8; 16], u32),
}

//==================================================================================================
// Global State
//==================================================================================================

/// Error code reported by the legacy host-resolution functions (`gethostbyname`).
#[unsafe(no_mangle)]
pub static mut h_errno: c_int = 0;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Frees the memory allocated for the linked list of addrinfo structures returned by `getaddrinfo()`.
///
/// # Parameters
///
/// - `res`: Pointer to the linked list of addrinfo structures to be freed.
///
/// # Returns
///
/// This function does not return a value.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `res` points to a valid linked list of addrinfo structures previously allocated by `getaddrinfo()`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn freeaddrinfo(res: *mut addrinfo) {
    // Each node returned by `getaddrinfo()` is a single allocation whose `ai_addr` and
    // `ai_canonname` buffers live inside the same block, so freeing the node pointer releases the
    // whole entry. Walk the list, capturing `ai_next` before releasing each node.
    let mut cursor: *mut addrinfo = res;
    while !cursor.is_null() {
        let next: *mut addrinfo = (*cursor).ai_next;
        free(cursor as *mut c_void);
        cursor = next;
    }
}

///
/// # Description
///
/// Translates the name of a service location (such as a host name) and/or a service name
/// into a set of socket addresses.
///
/// No name resolver is available, so the host must be a numeric address: an IPv4 address in any of
/// the forms that `inet_aton()` takes, or an IPv6 address, optionally followed by `%` and the
/// decimal identifier of its scope. An IPv4 address resolves to an IPv6 one only with `AF_INET6`
/// and `AI_V4MAPPED`, as the IPv4-mapped address (`::ffff:a.b.c.d`), and an IPv6 address does not
/// resolve with `AF_INET`. A null host resolves to the loopback address, or to the wildcard address
/// with `AI_PASSIVE`, of the family, and of both families with `AF_UNSPEC`: IPv4 first, then IPv6.
/// `AI_ADDRCONFIG` has no effect.
///
/// # Parameters
///
/// - `node`: Pointer to a null-terminated string containing a host name or address string.
/// - `service`: Pointer to a null-terminated string containing a service name or port number.
/// - `hints`: Pointer to an addrinfo structure that specifies criteria for selecting the socket address structures returned.
/// - `res`: Pointer to a pointer where the resulting list of addrinfo structures will be stored.
///
/// # Returns
///
/// The `getaddrinfo()` function returns `0` on success. On error, it returns a nonzero error code.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `node` and `service` are valid null-terminated strings (if not null).
/// - `hints` points to a valid addrinfo structure (if not null).
/// - `res` points to a valid pointer to store the result.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const addrinfo,
    res: *mut *mut addrinfo,
) -> c_int {
    // The caller must provide somewhere to store the resulting list.
    if res.is_null() {
        return EAI_FAIL;
    }
    // Start from an empty list so the caller never observes a stale pointer on error.
    *res = ptr::null_mut();

    // At least one of `node` and `service` must be supplied.
    if node.is_null() && service.is_null() {
        return EAI_NONAME;
    }

    // Read the criteria from `hints`, defaulting to an unconstrained lookup when it is null.
    let (flags, family, hint_socktype, hint_protocol): (c_int, c_int, c_int, c_int) =
        if hints.is_null() {
            (0, AF_UNSPEC, 0, 0)
        } else {
            ((*hints).ai_flags, (*hints).ai_family, (*hints).ai_socktype, (*hints).ai_protocol)
        };

    // Reject flags outside the recognized set.
    if flags & !AI_MASK != 0 {
        return EAI_BADFLAGS;
    }

    // IPv4 and IPv6 are supported, and an unspecified family takes both.
    if family != AF_UNSPEC && family != AF_INET && family != AF_INET6 {
        return EAI_FAMILY;
    }

    // Only stream, datagram, and raw socket types are recognized.
    if hint_socktype != 0
        && hint_socktype != SOCK_STREAM
        && hint_socktype != SOCK_DGRAM
        && hint_socktype != SOCK_RAW
    {
        return EAI_SOCKTYPE;
    }

    // Resolve the host and service. No name resolver is available, so only numeric forms succeed.
    let (addrs, addr_count): ([HostAddress; MAX_ADDRESSES], usize) =
        match resolve_node(node, family, flags) {
            Ok(resolved) => resolved,
            Err(code) => return code,
        };
    let port: u16 = match resolve_service(service, flags) {
        Ok(port) => port,
        Err(code) => return code,
    };

    // Determine the (socket type, protocol) pairs to emit, one addrinfo node per pair and address.
    let mut pairs: [(c_int, c_int); 2] = [(0, 0); 2];
    let count: usize = match fill_socktype_pairs(hint_socktype, hint_protocol, &mut pairs) {
        Ok(count) => count,
        Err(code) => return code,
    };

    // The canonical name, when requested, is attached to the first node only: the host, or the text
    // form of the first address of a null host.
    let mut null_host_text: [u8; HOST_TEXT_SIZE] = [0; HOST_TEXT_SIZE];
    let canon: Option<&[u8]> = if flags & AI_CANONNAME != 0 {
        Some(if node.is_null() {
            match format_host(addrs[0], &mut null_host_text) {
                Some(len) => &null_host_text[..len],
                None => return EAI_FAIL,
            }
        } else {
            slice::from_raw_parts(node as *const u8, c_str_len(node))
        })
    } else {
        None
    };

    // Build the linked list, with the nodes of each address in turn, freeing any partial result on
    // allocation failure.
    let mut head: *mut addrinfo = ptr::null_mut();
    let mut tail: *mut addrinfo = ptr::null_mut();
    for &addr in addrs.iter().take(addr_count) {
        for &(socktype, protocol) in pairs.iter().take(count) {
            let node_canon: Option<&[u8]> = if head.is_null() { canon } else { None };
            let entry: *mut addrinfo = alloc_node(socktype, protocol, port, addr, node_canon);
            if entry.is_null() {
                freeaddrinfo(head);
                return EAI_MEMORY;
            }
            if head.is_null() {
                head = entry;
            } else {
                (*tail).ai_next = entry;
            }
            tail = entry;
        }
    }

    *res = head;
    0
}

///
/// # Description
///
/// Retrieves host information corresponding to a network address.
///
/// # Parameters
///
/// - `addr`: Pointer to the network address.
/// - `len`: Length of the address.
/// - `type_`: Address type.
///
/// # Returns
///
/// Returns a pointer to a hostent structure on success, or null on error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `addr` points to a valid network address of length `len`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn gethostbyaddr(
    addr: *const c_void,
    len: c_size_t,
    type_: c_int,
) -> *mut c_void {
    ::syslog::debug!("gethostbyaddr(): not implemented");
    ::core::ptr::null_mut()
}

///
/// # Description
///
/// Retrieves host information corresponding to a host name.
///
/// # Parameters
///
/// - `name`: Pointer to a null-terminated string containing the host name.
///
/// # Returns
///
/// Returns a pointer to a hostent structure on success, or null on error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `name` points to a valid null-terminated string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn gethostbyname(name: *const c_char) -> *mut c_void {
    ::syslog::debug!("gethostbyname(): not implemented");
    ::core::ptr::null_mut()
}

///
/// # Description
///
/// Retrieves protocol information corresponding to a protocol name.
///
/// # Parameters
///
/// - `name`: Pointer to a null-terminated string containing the protocol name.
///
/// # Returns
///
/// Returns a pointer to a protoent structure on success, or null on error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `name` points to a valid null-terminated string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn getprotobyname(name: *const c_char) -> *mut c_void {
    ::syslog::debug!("getprotobyname(): not implemented");
    ::core::ptr::null_mut()
}

///
/// # Description
///
/// Retrieves service information corresponding to a service name and protocol.
///
/// # Parameters
///
/// - `name`: Pointer to a null-terminated string containing the service name.
/// - `proto`: Pointer to a null-terminated string containing the protocol name.
///
/// # Returns
///
/// Returns a pointer to a servent structure on success, or null on error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `name` and `proto` point to valid null-terminated strings.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn getservbyname(name: *const c_char, proto: *const c_char) -> *mut c_void {
    ::syslog::debug!("getservbyname(): not implemented");
    ::core::ptr::null_mut()
}

///
/// # Description
///
/// Retrieves service information corresponding to a port and protocol.
///
/// # Parameters
///
/// - `port`: Port number.
/// - `proto`: Pointer to a null-terminated string containing the protocol name.
///
/// # Returns
///
/// Returns a pointer to a servent structure on success, or null on error.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `proto` points to a valid null-terminated string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn getservbyport(port: c_int, proto: *const c_char) -> *mut c_void {
    ::syslog::debug!("getservbyport(): not implemented");
    ::core::ptr::null_mut()
}

///
/// # Description
///
/// Converts a socket address to a corresponding host and service, in a protocol-independent manner.
///
/// No name resolver and no service database are available, so the host is the numeric form of the
/// address that `inet_ntop()` writes, followed, for an IPv6 address with a scope, by `%` and the
/// decimal identifier of the scope, and the service is the decimal port. So the flags other than
/// `NI_NAMEREQD`, which fails, have no effect.
///
/// # Parameters
///
/// - `sa`: Pointer to the socket address structure.
/// - `salen`: Length of the socket address structure.
/// - `host`: Pointer to a buffer to store the host name.
/// - `hostlen`: Length of the host buffer.
/// - `serv`: Pointer to a buffer to store the service name.
/// - `servlen`: Length of the service buffer.
/// - `flags`: Flags to modify function behavior.
///
/// # Returns
///
/// Returns `0` on success, or one of these error codes on failure:
///
/// - `EAI_BADFLAGS`: `flags` has a bit set that is not a recognized flag.
/// - `EAI_FAMILY`: the address is not an IPv4 or an IPv6 one, or `salen` is too small for it.
/// - `EAI_NONAME`: both `host` and `serv` are null, or the host is requested with `NI_NAMEREQD`.
/// - `EAI_OVERFLOW`: the host or the service does not fit in its buffer with a null byte.
///
/// The host is not returned if `host` is null or `hostlen` is zero, and neither is the service if
/// `serv` is null or `servlen` is zero.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
/// - `sa` points to a valid socket address structure of length `salen`.
/// - `host` and `serv` point to valid buffers of length `hostlen` and `servlen`, respectively.
///
#[unsafe(no_mangle)]
#[trace_syscall]
pub unsafe extern "C" fn getnameinfo(
    sa: *const c_void,
    salen: socklen_t,
    host: *mut c_char,
    hostlen: socklen_t,
    serv: *mut c_char,
    servlen: socklen_t,
    flags: c_int,
) -> c_int {
    // Reject flags outside the recognized set.
    if flags & !NI_MASK != 0 {
        return EAI_BADFLAGS;
    }

    // At least one of `host` and `serv` must be supplied.
    if host.is_null() && serv.is_null() {
        return EAI_NONAME;
    }

    let (addr, port): (HostAddress, u16) = match read_socket_address(sa, salen) {
        Some(found) => found,
        None => return EAI_FAMILY,
    };

    if !host.is_null() && hostlen != 0 {
        // A name is required, but there is no resolver to find one.
        if flags & NI_NAMEREQD != 0 {
            return EAI_NONAME;
        }
        let mut text: [u8; HOST_TEXT_SIZE] = [0; HOST_TEXT_SIZE];
        let len: usize = match format_host(addr, &mut text) {
            Some(len) => len,
            None => return EAI_FAIL,
        };
        if !copy_text(&text[..len], host, hostlen) {
            return EAI_OVERFLOW;
        }
    }

    if !serv.is_null() && servlen != 0 {
        let mut text: [u8; DECIMAL_U32_SIZE] = [0; DECIMAL_U32_SIZE];
        let len: usize = match write_decimal(u32::from(port), &mut text, 0) {
            Some(len) => len,
            None => return EAI_FAIL,
        };
        if !copy_text(&text[..len], serv, servlen) {
            return EAI_OVERFLOW;
        }
    }

    0
}

///
/// # Description
///
/// Returns a string describing a network-related error code.
///
/// # Parameters
///
/// - `errcode`: The error code to describe.
///
/// # Returns
///
/// Returns a pointer to a null-terminated string describing the error.
///
/// # Safety
///
/// This function is unsafe because it may return a pointer to a static string.
///
/// It is safe to call this function with any valid error code.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn gai_strerror(errcode: c_int) -> *const c_char {
    ::syslog::debug!("gai_strerror(): not implemented");
    ::core::ptr::null()
}

///
/// # Description
///
/// Returns a string describing a host-resolution error code, as found in `h_errno`.
///
/// # Parameters
///
/// - `err`: The error code to describe (`HOST_NOT_FOUND`, `TRY_AGAIN`, `NO_RECOVERY`, `NO_DATA`,
///   or `0`).
///
/// # Returns
///
/// Returns a pointer to a static null-terminated string describing the error.
///
/// # Safety
///
/// This function is unsafe because it returns a pointer to a static string. The returned pointer
/// must not be freed and is valid for the lifetime of the program.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn hstrerror(err: c_int) -> *const c_char {
    let message: &::core::ffi::CStr = match err {
        0 => c"Resolver error 0 (no error)",
        1 => c"Unknown host",                    // HOST_NOT_FOUND
        2 => c"Host name lookup failure",        // TRY_AGAIN
        3 => c"Unknown server error",            // NO_RECOVERY
        4 => c"No address associated with name", // NO_DATA / NO_ADDRESS
        _ => c"Unknown resolver error",
    };
    message.as_ptr()
}

///
/// # Description
///
/// Returns a pointer to the location where the error code for network database operations is stored.
///
/// # Returns
///
/// Returns a pointer to an integer containing the error code.
///
/// # Safety
///
/// This function is unsafe because it returns a raw pointer.
///
/// It is safe to call this function if the caller expects a pointer to a thread-local or global error variable.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn __h_errno() -> *mut c_int {
    ::syslog::debug!("__h_errno(): not implemented");
    ::core::ptr::null_mut()
}

//==================================================================================================
// Private Helper Functions
//==================================================================================================

///
/// # Description
///
/// Resolves the `node` argument of `getaddrinfo()` into addresses of the family `family`. Because
/// no name resolver is available, only numeric address strings are accepted (see `getaddrinfo()`);
/// a null `node` yields the loopback address, or the wildcard address when `AI_PASSIVE` is set, of
/// the family, or of both families, IPv4 first, if it is unspecified.
///
/// # Parameters
///
/// - `node`: Pointer to a null-terminated host string, or null.
/// - `family`: The `ai_family` value supplied through the `hints` structure.
/// - `flags`: The `ai_flags` value supplied through the `hints` structure.
///
/// # Returns
///
/// The resolved addresses and their number on success, or an `EAI_*` error code on failure.
///
/// # Safety
///
/// The caller must ensure `node` is either null or a valid null-terminated string.
///
unsafe fn resolve_node(
    node: *const c_char,
    family: c_int,
    flags: c_int,
) -> Result<([HostAddress; MAX_ADDRESSES], usize), c_int> {
    let mut addrs: [HostAddress; MAX_ADDRESSES] = [HostAddress::V4([0; 4]); MAX_ADDRESSES];

    if node.is_null() {
        // With `AI_PASSIVE` the result is meant for binding, so use the wildcard address;
        // otherwise use the loopback address.
        let passive: bool = flags & AI_PASSIVE != 0;
        let mut count: usize = 0;
        if family != AF_INET6 {
            addrs[count] = HostAddress::V4(if passive { [0; 4] } else { INADDR_LOOPBACK });
            count += 1;
        }
        if family != AF_INET {
            addrs[count] = HostAddress::V6(if passive { [0; 16] } else { IN6ADDR_LOOPBACK }, 0);
            count += 1;
        }
        return Ok((addrs, count));
    }

    // An IPv4 address resolves to an IPv6 one only as its IPv4-mapped address, on request.
    let mut addr: in_addr = in_addr { s_addr: 0 };
    if inet_aton(node, &raw mut addr) != 0 {
        // The address is in network byte order, so its bytes are in that order.
        let octets: [u8; 4] = addr.s_addr.to_ne_bytes();
        addrs[0] = match family {
            AF_INET6 if flags & AI_V4MAPPED != 0 => HostAddress::V6(ipv4_mapped(octets), 0),
            AF_INET6 => return Err(EAI_NONAME),
            _ => HostAddress::V4(octets),
        };
        return Ok((addrs, 1));
    }

    match parse_ipv6_host(node) {
        Some((octets, scope)) if family != AF_INET => {
            addrs[0] = HostAddress::V6(octets, scope);
            Ok((addrs, 1))
        },
        // Not a numeric address of the family, and there is no resolver to consult.
        _ => Err(EAI_NONAME),
    }
}

///
/// # Description
///
/// Parses a numeric IPv6 host: an IPv6 address in a text form that `inet_pton()` takes, optionally
/// followed by `%` and the decimal identifier of its scope.
///
/// # Parameters
///
/// - `node`: Pointer to a null-terminated host string.
///
/// # Returns
///
/// The address, in network byte order, and the identifier of its scope (0 if it has none), or
/// [`None`] if `node` is not a numeric IPv6 host.
///
/// # Safety
///
/// The caller must ensure `node` is a valid null-terminated string.
///
unsafe fn parse_ipv6_host(node: *const c_char) -> Option<([u8; 16], u32)> {
    let host: &[u8] = slice::from_raw_parts(node as *const u8, c_str_len(node));
    let (address, scope): (&[u8], Option<&[u8]>) =
        match host.iter().position(|byte| *byte == SCOPE_DELIMITER) {
            Some(index) => (&host[..index], Some(&host[index + 1..])),
            None => (host, None),
        };

    // Copy the address, which `inet_pton()` takes as a null-terminated string.
    let mut text: [u8; INET6_ADDRSTRLEN] = [0; INET6_ADDRSTRLEN];
    if address.len() >= text.len() {
        return None;
    }
    text[..address.len()].copy_from_slice(address);
    let mut octets: [u8; 16] = [0; 16];
    if inet_pton(AF_INET6, text.as_ptr().cast::<c_char>(), octets.as_mut_ptr().cast::<c_void>())
        != 1
    {
        return None;
    }

    let scope_id: u32 = match scope {
        Some(digits) => parse_decimal(digits)?,
        None => 0,
    };
    Some((octets, scope_id))
}

///
/// # Description
///
/// Parses a decimal 32-bit unsigned integer.
///
/// # Returns
///
/// The integer, or [`None`] if `digits` is empty, holds a byte other than a decimal digit, or
/// exceeds a 32-bit unsigned integer.
///
fn parse_decimal(digits: &[u8]) -> Option<u32> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u32, |value, &byte| {
        if !byte.is_ascii_digit() {
            return None;
        }
        value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))
    })
}

///
/// # Description
///
/// Returns the IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) of the IPv4 address `octets`, both in
/// network byte order.
///
fn ipv4_mapped(octets: [u8; 4]) -> [u8; 16] {
    let mut mapped: [u8; 16] = [0; 16];
    mapped[10] = 0xff;
    mapped[11] = 0xff;
    mapped[12..].copy_from_slice(&octets);
    mapped
}

///
/// # Description
///
/// Reads the IPv4 or IPv6 socket address of `salen` bytes at `sa` that `getnameinfo()` converts.
///
/// # Returns
///
/// The address and its port, in host byte order, or [`None`] if `sa` is null, or if the address
/// is not an IPv4 or an IPv6 one, or is shorter than the structure of its family.
///
/// # Safety
///
/// The caller must ensure that `sa`, if not null, points to at least `salen` readable bytes.
///
unsafe fn read_socket_address(sa: *const c_void, salen: socklen_t) -> Option<(HostAddress, u16)> {
    if sa.is_null() {
        return None;
    }
    // Read only the members that the conversion uses.
    let bytes: *const u8 = sa.cast::<u8>();
    let len: usize = salen as usize;
    if len < mem::offset_of!(sockaddr, sa_family) + mem::size_of::<sa_family_t>() {
        return None;
    }
    let family: c_int = c_int::from(*bytes.add(mem::offset_of!(sockaddr, sa_family)));
    match family {
        AF_INET if len >= mem::size_of::<sockaddr_in>() => {
            let port: [u8; 2] = read_bytes(bytes, mem::offset_of!(sockaddr_in, sin_port));
            let octets: [u8; 4] = read_bytes(bytes, mem::offset_of!(sockaddr_in, sin_addr));
            Some((HostAddress::V4(octets), u16::from_be_bytes(port)))
        },
        AF_INET6 if len >= mem::size_of::<sockaddr_in6>() => {
            let port: [u8; 2] = read_bytes(bytes, mem::offset_of!(sockaddr_in6, sin6_port));
            let octets: [u8; 16] = read_bytes(bytes, mem::offset_of!(sockaddr_in6, sin6_addr));
            let scope: [u8; 4] = read_bytes(bytes, mem::offset_of!(sockaddr_in6, sin6_scope_id));
            // The identifier of the scope is in host byte order.
            Some((HostAddress::V6(octets, u32::from_ne_bytes(scope)), u16::from_be_bytes(port)))
        },
        _ => None,
    }
}

///
/// # Description
///
/// Reads the `N` bytes at the offset `offset` from `bytes`, which need no alignment.
///
/// # Safety
///
/// The caller must ensure that the bytes are readable.
///
unsafe fn read_bytes<const N: usize>(bytes: *const u8, offset: usize) -> [u8; N] {
    bytes.add(offset).cast::<[u8; N]>().read()
}

///
/// # Description
///
/// Writes the text form of the address `addr` into `text`: the numeric form that `inet_ntop()`
/// writes, followed, for an IPv6 address with a scope, by `%` and the decimal identifier of the
/// scope.
///
/// # Returns
///
/// The length of the text, without a terminating null byte, or [`None`] if the address cannot be
/// formatted.
///
fn format_host(addr: HostAddress, text: &mut [u8; HOST_TEXT_SIZE]) -> Option<usize> {
    let (af, scope): (c_int, u32) = match addr {
        HostAddress::V4(_) => (AF_INET, 0),
        HostAddress::V6(_, scope) => (AF_INET6, scope),
    };
    let src: *const c_void = match &addr {
        HostAddress::V4(octets) => octets.as_ptr().cast::<c_void>(),
        HostAddress::V6(octets, _) => octets.as_ptr().cast::<c_void>(),
    };
    let dst: *mut c_char = text.as_mut_ptr().cast::<c_char>();
    // SAFETY: `src` points to the bytes of an address of the family `af`, and `dst` to a buffer
    // larger than the text form of any address of the family, with its null byte.
    if unsafe { inet_ntop(af, src, dst, INET6_ADDRSTRLEN as socklen_t) }.is_null() {
        return None;
    }
    let mut len: usize = text.iter().position(|byte| *byte == 0)?;
    if scope != 0 {
        text[len] = SCOPE_DELIMITER;
        len = write_decimal(scope, text, len + 1)?;
    }
    Some(len)
}

///
/// # Description
///
/// Writes the decimal digits of `value` into `buffer`, from the offset `start` on.
///
/// # Returns
///
/// The offset past the last digit, or [`None`] if the digits do not fit.
///
fn write_decimal(mut value: u32, buffer: &mut [u8], start: usize) -> Option<usize> {
    let mut digits: [u8; DECIMAL_U32_SIZE] = [0; DECIMAL_U32_SIZE];
    let mut count: usize = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let end: usize = start.checked_add(count)?;
    for (byte, digit) in buffer
        .get_mut(start..end)?
        .iter_mut()
        .zip(digits[..count].iter().rev())
    {
        *byte = *digit;
    }
    Some(end)
}

///
/// # Description
///
/// Copies `text` into the buffer of `size` bytes at `dst`, with a terminating null byte, if it
/// fits.
///
/// # Returns
///
/// Whether `text` fits in the buffer, with its null byte.
///
/// # Safety
///
/// The caller must ensure that `dst` points to at least `size` writable bytes.
///
unsafe fn copy_text(text: &[u8], dst: *mut c_char, size: socklen_t) -> bool {
    if text.len() >= size as usize {
        return false;
    }
    ptr::copy_nonoverlapping(text.as_ptr(), dst.cast::<u8>(), text.len());
    *dst.add(text.len()) = 0;
    true
}

///
/// # Description
///
/// Resolves the `service` argument of `getaddrinfo()` into a port number. Because no service
/// database is available, only numeric port strings are accepted; a null `service` yields port 0.
///
/// # Parameters
///
/// - `service`: Pointer to a null-terminated service string, or null.
/// - `flags`: The `ai_flags` value supplied through the `hints` structure.
///
/// # Returns
///
/// The resolved port in host byte order on success, or an `EAI_*` error code on failure.
///
/// # Safety
///
/// The caller must ensure `service` is either null or a valid null-terminated string.
///
unsafe fn resolve_service(service: *const c_char, flags: c_int) -> Result<u16, c_int> {
    if service.is_null() {
        return Ok(0);
    }

    match parse_port(service) {
        Some(port) => Ok(port),
        None => {
            if flags & AI_NUMERICSERV != 0 {
                // A numeric service was required but the string was not numeric.
                Err(EAI_NONAME)
            } else {
                // Named services cannot be resolved without a services database.
                Err(EAI_SERVICE)
            }
        },
    }
}

///
/// # Description
///
/// Parses a decimal port number from a null-terminated string.
///
/// # Parameters
///
/// - `service`: Pointer to a null-terminated string.
///
/// # Returns
///
/// The parsed port on success, or [`None`] if the string is empty, contains a non-digit, or the
/// value exceeds 65535.
///
/// # Safety
///
/// The caller must ensure `service` points to a valid null-terminated string.
///
unsafe fn parse_port(service: *const c_char) -> Option<u16> {
    let mut index: usize = 0;
    let mut value: u32 = 0;
    let mut digits: usize = 0;
    loop {
        let byte: u8 = *service.add(index) as u8;
        if byte == 0 {
            break;
        }
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
        if value > u32::from(u16::MAX) {
            return None;
        }
        digits += 1;
        index += 1;
    }

    if digits == 0 {
        return None;
    }

    Some(value as u16)
}

///
/// # Description
///
/// Determines the `(socket type, protocol)` pairs that `getaddrinfo()` should emit for the given
/// hints. When the socket type is unspecified, both stream (TCP) and datagram (UDP) entries are
/// produced unless a protocol pins a single one.
///
/// # Parameters
///
/// - `socktype`: The requested socket type, or 0 if unspecified.
/// - `protocol`: The requested protocol, or 0 if unspecified.
/// - `out`: Destination array that receives the pairs.
///
/// # Returns
///
/// The number of pairs written to `out`, or an `EAI_*` error code when the requested protocol
/// cannot be represented by the requested socket type.
///
fn fill_socktype_pairs(
    socktype: c_int,
    protocol: c_int,
    out: &mut [(c_int, c_int); 2],
) -> Result<usize, c_int> {
    if socktype == SOCK_STREAM && protocol != 0 && protocol != IPPROTO_TCP {
        return Err(EAI_SOCKTYPE);
    }
    if socktype == SOCK_DGRAM && protocol != 0 && protocol != IPPROTO_UDP {
        return Err(EAI_SOCKTYPE);
    }

    if socktype != 0 {
        out[0] = (socktype, resolve_protocol(socktype, protocol));
        Ok(1)
    } else if protocol == IPPROTO_TCP {
        out[0] = (SOCK_STREAM, IPPROTO_TCP);
        Ok(1)
    } else if protocol == IPPROTO_UDP {
        out[0] = (SOCK_DGRAM, IPPROTO_UDP);
        Ok(1)
    } else if protocol != 0 {
        Err(EAI_SERVICE)
    } else {
        out[0] = (SOCK_STREAM, resolve_protocol(SOCK_STREAM, protocol));
        out[1] = (SOCK_DGRAM, resolve_protocol(SOCK_DGRAM, protocol));
        Ok(2)
    }
}

///
/// # Description
///
/// Selects the protocol for an addrinfo entry, honoring an explicit protocol and otherwise
/// inferring it from the socket type.
///
/// # Parameters
///
/// - `socktype`: The socket type of the entry.
/// - `protocol`: The requested protocol, or 0 if unspecified.
///
/// # Returns
///
/// The protocol to record in the entry.
///
fn resolve_protocol(socktype: c_int, protocol: c_int) -> c_int {
    if protocol != 0 {
        protocol
    } else if socktype == SOCK_STREAM {
        IPPROTO_TCP
    } else if socktype == SOCK_DGRAM {
        IPPROTO_UDP
    } else {
        0
    }
}

///
/// # Description
///
/// Allocates and initializes a single addrinfo node. The node, its socket address (a
/// [`sockaddr_in`] or a [`sockaddr_in6`]), and its optional canonical name are packed into one
/// allocation so that `freeaddrinfo()` can release the whole entry with a single call to `free()`.
///
/// # Parameters
///
/// - `socktype`: Socket type to record in the node.
/// - `protocol`: Protocol to record in the node.
/// - `port`: Port number in host byte order.
/// - `addr`: Address of the node.
/// - `canon`: Optional canonical name bytes (without the terminating NUL).
///
/// # Returns
///
/// A pointer to the initialized node, or null if allocation fails.
///
/// # Safety
///
/// This function allocates memory with `malloc` and writes through raw pointers.
///
unsafe fn alloc_node(
    socktype: c_int,
    protocol: c_int,
    port: u16,
    addr: HostAddress,
    canon: Option<&[u8]>,
) -> *mut addrinfo {
    // The socket address follows the node, which keeps it aligned.
    const {
        assert!(mem::size_of::<addrinfo>().is_multiple_of(mem::align_of::<sockaddr_in>()));
        assert!(mem::size_of::<addrinfo>().is_multiple_of(mem::align_of::<sockaddr_in6>()));
    }
    let ai_size: usize = mem::size_of::<addrinfo>();
    let sa_size: usize = match addr {
        HostAddress::V4(_) => mem::size_of::<sockaddr_in>(),
        HostAddress::V6(..) => mem::size_of::<sockaddr_in6>(),
    };
    let canon_size: usize = canon.map_or(0, |bytes| bytes.len() + 1);
    let total: usize = ai_size + sa_size + canon_size;

    let block: *mut u8 = malloc(total as c_size_t) as *mut u8;
    if block.is_null() {
        return ptr::null_mut();
    }

    // Carve the block into the addrinfo header, the socket address, and the canonical name.
    let sa_ptr: *mut u8 = block.add(ai_size);
    let canon_ptr: *const c_char = match canon {
        Some(bytes) => {
            let dst: *mut u8 = block.add(ai_size + sa_size);
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            *dst.add(bytes.len()) = 0;
            dst as *const c_char
        },
        None => ptr::null(),
    };

    // Build the socket address and write it as a whole.
    let family: c_int = match addr {
        HostAddress::V4(octets) => {
            let sin: sockaddr_in = sockaddr_in {
                sin_len: sa_size as u8,
                sin_family: AF_INET as sa_family_t,
                sin_port: port.to_be(),
                sin_addr: in_addr {
                    s_addr: u32::from_ne_bytes(octets),
                },
                sin_zero: [0; 8],
            };
            ptr::write(sa_ptr as *mut sockaddr_in, sin);
            AF_INET
        },
        HostAddress::V6(octets, scope_id) => {
            let sin6: sockaddr_in6 = sockaddr_in6 {
                sin6_len: sa_size as u8,
                sin6_family: AF_INET6 as sa_family_t,
                sin6_port: port.to_be(),
                sin6_flowinfo: 0,
                sin6_addr: in6_addr { s6_addr: octets },
                sin6_scope_id: scope_id,
            };
            ptr::write(sa_ptr as *mut sockaddr_in6, sin6);
            AF_INET6
        },
    };

    let info: addrinfo = addrinfo {
        ai_flags: 0,
        ai_family: family,
        ai_socktype: socktype,
        ai_protocol: protocol,
        ai_addrlen: sa_size as socklen_t,
        ai_canonname: canon_ptr,
        ai_addr: sa_ptr as *const sockaddr,
        ai_next: ptr::null_mut(),
    };
    ptr::write(block as *mut addrinfo, info);

    block as *mut addrinfo
}

///
/// # Description
///
/// Computes the length of a null-terminated string, excluding the terminating NUL.
///
/// # Parameters
///
/// - `s`: Pointer to a null-terminated string.
///
/// # Returns
///
/// The number of bytes preceding the terminating NUL.
///
/// # Safety
///
/// The caller must ensure `s` points to a valid null-terminated string.
///
unsafe fn c_str_len(s: *const c_char) -> usize {
    let mut len: usize = 0;
    while *s.add(len) != 0 {
        len += 1;
    }
    len
}
