// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host egress filtering for guest network connections.
//!
//! Nanvix proxies guest sockets through the host-side network daemon, so the
//! daemon is the natural enforcement point for per-host egress policy. The types
//! here carry a resolved policy -- a default action plus allow and deny rules,
//! each an IPv4 or IPv6 address or CIDR block, or the local host, optionally
//! narrowed to a transport and a port (typically forwarded by a consumer such as
//! MXC) -- and answer the single question the daemon asks before completing a
//! `connect()` or `sendto()`: *is this destination permitted?*

//==================================================================================================
// Imports
//==================================================================================================

use ::std::{
    cell::OnceCell,
    fmt,
    net::{
        IpAddr,
        Ipv4Addr,
        Ipv6Addr,
    },
    num::NonZeroU16,
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
};

//==================================================================================================
// IpCidr
//==================================================================================================

///
/// # Description
///
/// A single IPv4 or IPv6 address, or a CIDR block of either family.
///
/// A block of IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d/n`, with `n` of 96 or more) is the IPv4
/// block that it maps, since destinations are matched in the same form (see
/// [`HostFilter::permits_endpoint`]). A wider IPv6 block, such as `::/0`, covers no IPv4-mapped
/// destination.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpCidr {
    /// Network address (already masked), whose family is that of the block.
    base: IpAddr,
    /// Length of the prefix, in bits: at most 32 for an IPv4 block, and 128 for an IPv6 one.
    prefix: u8,
}

impl IpCidr {
    ///
    /// # Description
    ///
    /// Parses an entry of the form `a.b.c.d` or an IPv6 address (a single host, implicit `/32` or
    /// `/128`), or of the form `a.b.c.d/n` or `<ipv6>/n` (a CIDR block).
    ///
    /// # Returns
    ///
    /// The parsed block, or `None` if the address is malformed or the prefix is longer than the
    /// address.
    ///
    pub fn parse(entry: &str) -> Option<Self> {
        let (addr, prefix): (&str, Option<&str>) = match entry.trim().split_once('/') {
            Some((addr, prefix)) => (addr.trim(), Some(prefix.trim())),
            None => (entry.trim(), None),
        };
        let addr: IpAddr = addr.parse().ok()?;
        let prefix: u8 = match prefix {
            Some(prefix) => prefix
                .parse()
                .ok()
                .filter(|prefix| *prefix <= width(addr))?,
            None => width(addr),
        };
        Some(Self::new(addr, prefix))
    }

    /// Creates the block of the addresses whose first `prefix` bits are those of `addr`, which is
    /// at most as long as `addr`.
    fn new(addr: IpAddr, prefix: u8) -> Self {
        let masked: u128 = bits(addr) & mask(width(addr), prefix);
        let base: IpAddr = match addr {
            // The bits of an IPv4 address are the lowest 32 bits, so the cast loses none.
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::from(masked as u32)),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::from(masked)),
        };
        match base {
            IpAddr::V6(v6) if prefix >= 96 => match v6.to_ipv4_mapped() {
                Some(v4) => Self::new(IpAddr::V4(v4), prefix - 96),
                None => Self { base, prefix },
            },
            _ => Self { base, prefix },
        }
    }

    /// Returns whether `addr` falls within this block, which it does only if it has the family of
    /// the block, an IPv4-mapped IPv6 address as the IPv4 address that it maps (see [`IpCidr`]).
    pub fn contains(&self, addr: impl Into<IpAddr>) -> bool {
        let addr: IpAddr = addr.into().to_canonical();
        addr.is_ipv4() == self.base.is_ipv4()
            && (bits(addr) & mask(width(addr), self.prefix)) == bits(self.base)
    }

    /// Returns whether the block is an IPv4 one.
    pub fn is_ipv4(&self) -> bool {
        self.base.is_ipv4()
    }

    /// Returns the address of a single-address block (`/32` or `/128`), or `None`.
    pub fn single_address(&self) -> Option<IpAddr> {
        (self.prefix == width(self.base)).then_some(self.base)
    }
}

impl fmt::Display for IpCidr {
    /// Formats the block as [`IpCidr::parse`] reads it: the address if single, else the address
    /// and the length of the prefix.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.single_address() {
            Some(_) => write!(f, "{}", self.base),
            None => write!(f, "{}/{}", self.base, self.prefix),
        }
    }
}

/// Returns the length of an address of the family of `addr`, in bits.
fn width(addr: IpAddr) -> u8 {
    match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

/// Returns the bits of `addr`, those of an IPv4 address in the lowest 32 bits.
fn bits(addr: IpAddr) -> u128 {
    match addr {
        IpAddr::V4(addr) => u128::from(u32::from(addr)),
        IpAddr::V6(addr) => u128::from(addr),
    }
}

/// Returns the mask of the first `prefix` bits of an address of `width` bits, in the lowest `width`
/// bits (e.g. `/24` of 32 bits -> `0xffff_ff00`).
fn mask(width: u8, prefix: u8) -> u128 {
    match prefix {
        0 => 0,
        prefix => (u128::MAX << (128 - u32::from(prefix))) >> (128 - u32::from(width)),
    }
}

//==================================================================================================
// Local Host
//==================================================================================================

mod addresses;

///
/// # Description
///
/// Lists the unicast IPv4 and IPv6 addresses that the interfaces of the local host have now.
///
/// The addresses of the host change at run time (DHCP leases, VPNs, interfaces that come up or go
/// down), so rules for the local host ([`HostTarget::LocalHost`]) look them up each time they check
/// a destination other than a loopback address, instead of once. A lookup lists them again only
/// after the host notifies a change of them, which Linux does before the change takes effect, and
/// Windows shortly after it, or for each lookup if the host cannot notify changes.
///
/// # Returns
///
/// The addresses, or `None` if the host cannot list them. Only the first of consecutive failures is
/// logged, so that a persistent one does not flood the log with an error for each check.
///
pub fn interface_addresses() -> Option<Vec<IpAddr>> {
    /// Whether the last listing failed.
    static FAILING: AtomicBool = AtomicBool::new(false);
    match addresses::lookup() {
        Ok(addresses) => {
            FAILING.store(false, Ordering::Relaxed);
            Some(addresses)
        },
        Err(error) => {
            if !FAILING.swap(true, Ordering::Relaxed) {
                ::log::error!(
                    "interface_addresses(): failed to list the addresses of the host, which are \
                     unknown to the check that needed them (error={error}); further failures are \
                     not logged until a listing succeeds"
                );
            }
            None
        },
    }
}

/// Lists the addresses of the interfaces of the local host, as [`interface_addresses`] does.
type InterfaceLookup<'a> = &'a dyn Fn() -> Option<Vec<IpAddr>>;

///
/// # Description
///
/// Returns whether the routes of the local host deliver traffic of `flow` (its transport and
/// destination port), if known, to `addr`, an address of one of its interfaces, to the host
/// itself. A Linux host routes traffic to an address of an interface of another routing domain
/// (VRF) than the one of the sockets of the network daemon by their routes, which may lead off the
/// host, as may its routing rules for some protocols or ports. Routing rules that match the source
/// address or port of the traffic, which the host picks when a socket connects or sends, and the
/// destination NAT of the host are not checked.
///
/// # Returns
///
/// Whether it does, or `None` if the host cannot tell. Only the first of consecutive failures is
/// logged.
///
fn delivers_locally(addr: IpAddr, flow: Option<(Transport, u16)>) -> Option<bool> {
    /// Whether the last check failed.
    static FAILING: AtomicBool = AtomicBool::new(false);
    match crate::platform::delivers_locally(addr, flow) {
        Ok(local) => {
            FAILING.store(false, Ordering::Relaxed);
            Some(local)
        },
        Err(error) => {
            if !FAILING.swap(true, Ordering::Relaxed) {
                ::log::error!(
                    "delivers_locally(): failed to look up the route to {addr}, which rules for \
                     the local host do not permit (error={error}); further failures are not \
                     logged until a lookup succeeds"
                );
            }
            None
        },
    }
}

/// Finds out whether the local host delivers traffic to an address of one of its interfaces to
/// itself, as [`delivers_locally`] does.
type DeliveryLookup<'a> = &'a dyn Fn(IpAddr) -> Option<bool>;

///
/// # Description
///
/// Destination that a policy checks, which finds out whether it is an address of the local host
/// only if a rule for the local host needs to know, and then only once.
///
struct Destination<'a> {
    /// Destination address, an IPv4-mapped IPv6 one as the IPv4 address that it maps.
    addr: IpAddr,
    /// Lists the addresses of the interfaces of the local host.
    interfaces: InterfaceLookup<'a>,
    /// Finds out whether the local host delivers traffic to an address of one of its interfaces to
    /// itself.
    delivery: DeliveryLookup<'a>,
    /// Whether the destination is an address of the local host, once known.
    local_host: OnceCell<Option<bool>>,
    /// Whether traffic to the destination stays on the local host, once known (see
    /// [`Destination::stays_on_local_host`]).
    stays: OnceCell<Option<bool>>,
}

impl<'a> Destination<'a> {
    /// Creates the destination `addr`, which `interfaces` and `delivery` can tell an address of the
    /// local host to which it delivers traffic to itself. An IPv4-mapped IPv6 address leads to the
    /// IPv4 address that it maps, as which it is checked.
    fn new(addr: IpAddr, interfaces: InterfaceLookup<'a>, delivery: DeliveryLookup<'a>) -> Self {
        Self {
            addr: addr.to_canonical(),
            interfaces,
            delivery,
            local_host: OnceCell::new(),
            stays: OnceCell::new(),
        }
    }

    /// Returns whether the destination is a loopback address (of `127.0.0.0/8`, or `::1`) or an
    /// address of an interface of the host, or `None` if that is unknown, because the host cannot
    /// list its interfaces.
    fn is_local_host(&self) -> Option<bool> {
        *self.local_host.get_or_init(|| {
            if self.addr.is_loopback() {
                return Some(true);
            }
            (self.interfaces)().map(|addresses| addresses.contains(&self.addr))
        })
    }

    /// Returns whether traffic to the destination stays on the local host: whether it is a loopback
    /// address, or an address of an interface of the host to which the host delivers traffic to
    /// itself. Returns `None` if that is unknown. An IPv6 link-local address (`fe80::/10`) does not:
    /// it names an interface of the host only with its scope, which the check does not get, and a
    /// host of another link may have it.
    fn stays_on_local_host(&self) -> Option<bool> {
        *self.stays.get_or_init(|| {
            if self.addr.is_loopback() {
                return Some(true);
            }
            if matches!(self.addr, IpAddr::V6(addr) if addr.is_unicast_link_local()) {
                return Some(false);
            }
            if !self.is_local_host()? {
                return Some(false);
            }
            (self.delivery)(self.addr)
        })
    }
}

//==================================================================================================
// HostTarget
//==================================================================================================

///
/// # Description
///
/// Destination addresses that a [`HostRule`] names.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTarget {
    /// An IPv4 or IPv6 address or CIDR block.
    Cidr(IpCidr),
    /// Every address of the local host ([`HostTarget::LOCAL_HOST`]): the loopback addresses
    /// (`127.0.0.0/8` and `::1`) and the unicast IPv4 and IPv6 addresses (on Windows, not anycast
    /// ones) that the interfaces have when a destination is checked (see [`interface_addresses`]).
    /// A wildcard listener of the host may be reached through several of them. An allow rule
    /// covers an address of an interface only if the routes of the host deliver the traffic to it,
    /// on its transport and port, to the host itself, which they do not on a Linux host for an
    /// address of another VRF than the one of the network daemon. Routing rules that match the
    /// source of the traffic and the destination NAT of the host are not checked. An allow rule
    /// covers no IPv6 link-local address (`fe80::/10`), which names an interface of the host only
    /// with its scope: a host of another link may have it.
    LocalHost,
}

impl HostTarget {
    /// Textual form of [`HostTarget::LocalHost`] in a host rule.
    pub const LOCAL_HOST: &'static str = "host";

    /// Parses a target: [`HostTarget::LOCAL_HOST`], an IPv4 address or CIDR block, or an IPv6
    /// address or CIDR block in brackets, which hold nothing else.
    fn parse(target: &str) -> Option<Self> {
        let target: &str = target.trim();
        if target == Self::LOCAL_HOST {
            return Some(Self::LocalHost);
        }
        match target
            .strip_prefix('[')
            .and_then(|block| block.strip_suffix(']'))
        {
            Some(block) => {
                let addr: &str = block.split_once('/').map_or(block, |(addr, _)| addr);
                addr.trim().parse::<Ipv6Addr>().ok()?;
                IpCidr::parse(block).map(Self::Cidr)
            },
            // Only an IPv6 address has colons, and it needs brackets.
            None if target.contains(':') => None,
            None => IpCidr::parse(target).map(Self::Cidr),
        }
    }

    /// Returns whether the target covers `destination`, or `None` if the interfaces are unknown.
    fn covers(&self, destination: &Destination<'_>) -> Option<bool> {
        match self {
            Self::Cidr(cidr) => Some(cidr.contains(destination.addr)),
            Self::LocalHost => destination.is_local_host(),
        }
    }
}

impl From<IpCidr> for HostTarget {
    fn from(cidr: IpCidr) -> Self {
        Self::Cidr(cidr)
    }
}

impl fmt::Display for HostTarget {
    /// Formats the target as [`HostRule::parse`] reads it, an IPv6 block in brackets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cidr(cidr) if cidr.is_ipv4() => write!(f, "{cidr}"),
            Self::Cidr(cidr) => write!(f, "[{cidr}]"),
            Self::LocalHost => f.write_str(Self::LOCAL_HOST),
        }
    }
}

//==================================================================================================
// Transport
//==================================================================================================

///
/// # Description
///
/// Transport protocol that a [`HostRule`] can name and that traffic to a destination can use.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Transmission Control Protocol.
    Tcp,
    /// User Datagram Protocol.
    Udp,
}

//==================================================================================================
// HostRule
//==================================================================================================

///
/// # Description
///
/// A host rule: an IPv4 or IPv6 address or CIDR block, or the local host, optionally narrowed to a
/// transport and a port.
///
/// The textual form is [`HostRule::SYNTAX`], with an IPv6 address or block in brackets:
///
/// | Rule                 | Matches                                          |
/// |----------------------|--------------------------------------------------|
/// | `10.0.0.0/8`         | every port, over every transport                 |
/// | `tcp:10.0.0.0/8`     | every TCP port                                   |
/// | `tcp:127.0.0.1:8080` | TCP port 8080 only                               |
/// | `10.0.0.1:22`        | port 22, over TCP and UDP                        |
/// | `[2001:db8::/32]`    | every port of the block, over every transport    |
/// | `tcp:[::1]:8080`     | TCP port 8080 of the IPv6 loopback address only  |
/// | `tcp:host:8080`      | TCP port 8080 of every address of the local host |
///
/// A rule for an address of the local host does not cover its other addresses, through which
/// a service of the host that listens on the wildcard address may stay reachable: a rule for the
/// local host ([`HostTarget::LocalHost`]) does.
///
/// An IPv4-mapped IPv6 destination (`::ffff:a.b.c.d`) is matched as the IPv4 address that it maps,
/// so the rules for that address cover it, and the rules for IPv6 blocks do not (see [`IpCidr`]).
///
/// A socket that has no ports, such as a raw socket, can reach every port over every transport.
/// So it matches an allow rule only if the rule names neither a transport nor a port, and it
/// matches every deny rule that covers its destination address.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostRule {
    /// Destination addresses.
    target: HostTarget,
    /// Transport, or `None` for every transport.
    transport: Option<Transport>,
    /// Destination port, or `None` for every port.
    port: Option<NonZeroU16>,
}

impl HostRule {
    /// Textual form of a host rule: an optional transport, an IPv4 address or CIDR block, an IPv6
    /// one in brackets, or [`HostTarget::LOCAL_HOST`] for every address of the local host, and an
    /// optional port.
    pub const SYNTAX: &'static str = r"[tcp:|udp:](<ipv4>[/<n>]|\[<ipv6>[/<n>]\]|host)[:<port>]";

    ///
    /// # Description
    ///
    /// Creates a host rule.
    ///
    /// # Parameters
    ///
    /// - `target`: Destination addresses.
    /// - `transport`: Transport, or `None` for every transport.
    /// - `port`: Destination port, or `None` for every port.
    ///
    /// # Returns
    ///
    /// The host rule.
    ///
    pub fn new(
        target: impl Into<HostTarget>,
        transport: Option<Transport>,
        port: Option<NonZeroU16>,
    ) -> Self {
        Self {
            target: target.into(),
            transport,
            port,
        }
    }

    ///
    /// # Description
    ///
    /// Parses a rule of the form [`HostRule::SYNTAX`].
    ///
    /// # Returns
    ///
    /// The parsed rule, or `None` if the transport is unknown, the address or CIDR block is
    /// malformed, an IPv6 one is not in brackets, or the port is not a decimal number in
    /// `1..=65535`.
    ///
    pub fn parse(entry: &str) -> Option<Self> {
        let entry: &str = entry.trim();
        let (transport, rest): (Option<Transport>, &str) =
            if let Some(rest) = entry.strip_prefix("tcp:") {
                (Some(Transport::Tcp), rest)
            } else if let Some(rest) = entry.strip_prefix("udp:") {
                (Some(Transport::Udp), rest)
            } else {
                (None, entry)
            };
        // The colons of an IPv6 target are in its brackets, so the port follows the closing one.
        let end: usize = match rest.starts_with('[') {
            true => rest.find(']')? + 1,
            false => rest.find(':').unwrap_or(rest.len()),
        };
        let (target, port): (&str, &str) = rest.split_at(end);
        let port: Option<NonZeroU16> = match port {
            "" => None,
            port => Some(parse_port(port.strip_prefix(':')?)?),
        };
        Some(Self::new(HostTarget::parse(target)?, transport, port))
    }

    /// Returns the destination addresses of the rule.
    pub fn target(&self) -> HostTarget {
        self.target
    }

    /// Returns the transport of the rule, or `None` if it names every transport.
    pub fn transport(&self) -> Option<Transport> {
        self.transport
    }

    /// Returns the destination port of the rule, or `None` if it names every port.
    pub fn port(&self) -> Option<NonZeroU16> {
        self.port
    }

    /// Returns whether the rule names every port over every transport of its addresses.
    pub fn is_address_only(&self) -> bool {
        self.transport.is_none() && self.port.is_none()
    }

    /// Returns whether the rule, as an allow rule, permits traffic to `destination`:`port` over
    /// `transport`, which is `None` for a socket that has no ports.
    fn allows(
        &self,
        transport: Option<Transport>,
        destination: &Destination<'_>,
        port: u16,
    ) -> bool {
        let named: bool = match transport {
            Some(transport) => self.names(transport, port),
            None => self.is_address_only(),
        };
        // The transport and the port are checked first, since checking the address may require
        // listing the addresses of the host. A destination that may not be covered is not, and
        // neither is an address of the local host to which the host may not deliver traffic.
        named
            && match self.target {
                HostTarget::Cidr(cidr) => cidr.contains(destination.addr),
                HostTarget::LocalHost => destination.stays_on_local_host() == Some(true),
            }
    }

    /// Returns whether the rule, as a deny rule, denies traffic to `destination`:`port` over
    /// `transport`, which is `None` for a socket that has no ports.
    fn denies(
        &self,
        transport: Option<Transport>,
        destination: &Destination<'_>,
        port: u16,
    ) -> bool {
        let named: bool = match transport {
            Some(transport) => self.names(transport, port),
            None => true,
        };
        // A destination that may be covered is, so that a deny rule fails closed without the list.
        named && self.target.covers(destination) != Some(false)
    }

    /// Returns whether the rule names `port` over `transport`.
    fn names(&self, transport: Transport, port: u16) -> bool {
        self.transport.is_none_or(|rule| rule == transport)
            && self.port.is_none_or(|rule| rule.get() == port)
    }
}

impl From<IpCidr> for HostRule {
    /// Creates an address-only rule, which names every port over every transport.
    fn from(cidr: IpCidr) -> Self {
        Self::new(cidr, None, None)
    }
}

impl fmt::Display for HostRule {
    /// Formats the rule as [`HostRule::parse`] reads it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.transport {
            Some(Transport::Tcp) => f.write_str("tcp:")?,
            Some(Transport::Udp) => f.write_str("udp:")?,
            None => {},
        }
        write!(f, "{}", self.target)?;
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// Parses the port of a host rule: a decimal number in `1..=65535`.
fn parse_port(port: &str) -> Option<NonZeroU16> {
    let port: &str = port.trim();
    // `u16::from_str` accepts a leading `+`, which is not part of the syntax.
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    NonZeroU16::new(port.parse::<u16>().ok()?)
}

//==================================================================================================
// InvalidHostRule
//==================================================================================================

///
/// # Description
///
/// Error returned when a host filter rule is not of the form [`HostRule::SYNTAX`].
///
/// Policies are built fail-closed: a single malformed rule rejects the whole policy instead of
/// being dropped, since silently skipping a deny rule would widen egress.
///
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidHostRule {
    /// The offending rule, verbatim.
    entry: String,
}

impl InvalidHostRule {
    /// Returns the offending rule, verbatim.
    pub fn entry(&self) -> &str {
        &self.entry
    }
}

impl ::std::fmt::Display for InvalidHostRule {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        write!(f, "invalid host rule (expected {}): {}", HostRule::SYNTAX, self.entry)
    }
}

impl ::std::error::Error for InvalidHostRule {}

///
/// # Description
///
/// Parses every entry in `entries`, failing on the first malformed one.
///
fn parse_rules(entries: &[String]) -> Result<Vec<HostRule>, InvalidHostRule> {
    entries
        .iter()
        .map(|entry| {
            HostRule::parse(entry).ok_or_else(|| InvalidHostRule {
                entry: entry.clone(),
            })
        })
        .collect()
}

//==================================================================================================
// HostAction
//==================================================================================================

///
/// # Description
///
/// Verdict a [`HostFilter`] reaches for a destination. Also used as the action applied to
/// destinations that match no rule.
///
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostAction {
    /// Permit the destination.
    #[default]
    Allow,
    /// Deny the destination.
    Deny,
}

//==================================================================================================
// HostFilter
//==================================================================================================

///
/// # Description
///
/// Host network egress policy applied to guest `connect()` / `sendto()` destinations.
///
/// A policy composes an explicit default action with simultaneous allow and deny rule
/// collections. Each rule names IPv4 or IPv6 destinations or the local host, optionally narrowed
/// to a transport and a port (see [`HostRule`]). Destinations of both families are evaluated with
/// fixed precedence:
///
/// 1. A destination matching any deny rule is denied.
/// 2. Otherwise, a destination matching any allow rule is permitted.
/// 3. Otherwise, if the DNS exception is enabled, a destination on the DNS port is permitted over
///    TCP and UDP (see [`HostFilter::permits_endpoint`]).
/// 4. Otherwise, the default action applies.
///
/// Deny always wins, so the verdict does not depend on the order in which rules were declared,
/// and neither an allow rule nor the DNS exception can reopen an explicitly denied destination.
///
/// The legacy postures map onto this model as follows:
///
/// | Posture   | Default action | Allow rules | Deny rules |
/// |-----------|----------------|-------------|------------|
/// | allow-all | allow          | none        | none       |
/// | deny-all  | deny           | none        | none       |
/// | allowlist | deny           | list        | none       |
/// | blocklist | allow          | none        | list       |
///
/// The [`Default`] policy is allow-all with the DNS exception disabled. It is used when host
/// networking is enabled with no rules and when no explicit policy has been configured.
///
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostFilter {
    /// Action applied to destinations that match no rule.
    default_action: HostAction,
    /// Destinations permitted unless they also match a deny rule.
    allow: Vec<HostRule>,
    /// Destinations that are always denied.
    deny: Vec<HostRule>,
    /// Whether destinations on the DNS port are permitted over TCP and UDP when no rule matches.
    allow_dns: bool,
}

impl HostFilter {
    /// Destination port used for DNS. Destinations on this port are permitted over TCP and UDP
    /// when the DNS exception is enabled and no deny rule matches (see
    /// [`HostFilter::permits_endpoint`]).
    const DNS_PORT: u16 = 53;

    ///
    /// # Description
    ///
    /// Builds a policy from already-parsed rules.
    ///
    /// # Parameters
    ///
    /// - `default_action`: Action applied to destinations that match no rule.
    /// - `allow`: Destinations permitted unless they also match a deny rule.
    /// - `deny`: Destinations that are always denied.
    /// - `allow_dns`: Whether to enable the DNS exception. Pass `false` unless name resolution
    ///   must work for destinations the default action would otherwise deny.
    ///
    /// Each list keeps its rules for addresses before its rules for the local host, which may need
    /// the addresses of the host, and the given order otherwise, since checks try them in order.
    ///
    pub fn new(
        default_action: HostAction,
        mut allow: Vec<HostRule>,
        mut deny: Vec<HostRule>,
        allow_dns: bool,
    ) -> Self {
        for rules in [&mut allow, &mut deny] {
            rules.sort_by_key(|rule| rule.target == HostTarget::LocalHost);
        }
        Self {
            default_action,
            allow,
            deny,
            allow_dns,
        }
    }

    /// Returns a policy that permits every destination.
    pub fn allow_all() -> Self {
        Self::default()
    }

    /// Returns a policy that denies every destination, including DNS.
    pub fn deny_all() -> Self {
        Self::new(HostAction::Deny, Vec::new(), Vec::new(), false)
    }

    ///
    /// # Description
    ///
    /// Builds a policy from textual allow and deny rules of the form [`HostRule::SYNTAX`].
    ///
    /// See [`HostFilter::new`] for the meaning of the parameters.
    ///
    /// # Errors
    ///
    /// Every rule is validated before the policy is built. Returns [`InvalidHostRule`] for the
    /// first malformed rule; no partially-built policy is returned.
    ///
    pub fn from_rules(
        default_action: HostAction,
        allow: &[String],
        deny: &[String],
        allow_dns: bool,
    ) -> Result<Self, InvalidHostRule> {
        let allow: Vec<HostRule> = parse_rules(allow)?;
        let deny: Vec<HostRule> = parse_rules(deny)?;
        Ok(Self::new(default_action, allow, deny, allow_dns))
    }

    ///
    /// # Description
    ///
    /// Builds a policy from legacy allow / block lists.
    ///
    /// The default action is derived from the lists: a non-empty `allow` list selects
    /// deny-by-default (allowlist posture), otherwise the default is allow (blocklist or
    /// allow-all posture). `block` entries always become deny rules, so when both lists are
    /// given the result is an allowlist narrowed by explicit denies.
    ///
    /// `allow_dns` enables the DNS exception for the allowlist posture only; it is ignored when
    /// `allow` is empty, where the default action already permits DNS.
    ///
    /// # Errors
    ///
    /// Same as [`HostFilter::from_rules`].
    ///
    pub fn from_lists(
        allow: &[String],
        block: &[String],
        allow_dns: bool,
    ) -> Result<Self, InvalidHostRule> {
        let allowlist: bool = !allow.is_empty();
        let default_action: HostAction = if allowlist {
            HostAction::Deny
        } else {
            HostAction::Allow
        };
        Self::from_rules(default_action, allow, block, allowlist && allow_dns)
    }

    /// Returns the action applied to destinations that match no rule.
    pub fn default_action(&self) -> HostAction {
        self.default_action
    }

    /// Returns the allow rules, in the order in which checks try them (see [`HostFilter::new`]).
    pub fn allow_rules(&self) -> &[HostRule] {
        &self.allow
    }

    /// Returns the deny rules, in the order in which checks try them (see [`HostFilter::new`]).
    pub fn deny_rules(&self) -> &[HostRule] {
        &self.deny
    }

    /// Returns whether the DNS exception is enabled.
    pub fn allows_dns(&self) -> bool {
        self.allow_dns
    }

    ///
    /// # Description
    ///
    /// Evaluates the policy for traffic to `addr` and `port` over `transport`, which is `None` for
    /// a socket that has no ports. An IPv4-mapped IPv6 address is evaluated as the IPv4 address
    /// that it maps, to which the traffic goes.
    ///
    /// `interfaces` lists the addresses of the interfaces of the local host, for the rules for
    /// the local host. It is called at most once, and only if such a rule names the transport and
    /// the port of the traffic, `addr` is not a loopback address, and nothing that needs no list
    /// decides first: a rule for addresses, the DNS exception, or the default action. `delivery`
    /// finds out whether the local host delivers traffic to `addr` to itself, for the allow rules
    /// for the local host. It is called at most once, and only if `interfaces` lists `addr`.
    ///
    fn evaluate(
        &self,
        transport: Option<Transport>,
        addr: IpAddr,
        port: u16,
        interfaces: InterfaceLookup<'_>,
        delivery: DeliveryLookup<'_>,
    ) -> HostAction {
        let destination: Destination<'_> = Destination::new(addr, interfaces, delivery);
        // Checking a rule for the local host may need the addresses of the host, so the deny rules
        // for it, which come last (see `new()`), are checked only if the destination would be
        // permitted otherwise, and the allow rules only if nothing else permits it.
        let split: usize = self
            .deny
            .partition_point(|rule| rule.target != HostTarget::LocalHost);
        let (for_addresses, for_local_host): (&[HostRule], &[HostRule]) = self.deny.split_at(split);
        let denied = |rules: &[HostRule]| {
            rules
                .iter()
                .any(|rule| rule.denies(transport, &destination, port))
        };
        let allowed_as_dns: bool = self.allow_dns && transport.is_some() && port == Self::DNS_PORT;
        let allowed = || {
            allowed_as_dns
                || self.default_action == HostAction::Allow
                || self
                    .allow
                    .iter()
                    .any(|rule| rule.allows(transport, &destination, port))
        };
        if !denied(for_addresses) && allowed() && !denied(for_local_host) {
            HostAction::Allow
        } else {
            HostAction::Deny
        }
    }

    /// Returns whether every port of `addr` is permitted over every transport, ignoring the DNS
    /// exception. This is the verdict for a socket that has no ports, such as a raw socket.
    pub fn permits(&self, addr: impl Into<IpAddr>) -> bool {
        let delivery = |addr: IpAddr| delivers_locally(addr, None);
        self.evaluate(None, addr.into(), 0, &interface_addresses, &delivery) == HostAction::Allow
    }

    /// Returns whether a TCP connection to `addr`:`port` is permitted (see
    /// [`HostFilter::permits_endpoint`]).
    pub fn permits_connection(&self, addr: impl Into<IpAddr>, port: u16) -> bool {
        self.permits_endpoint(Some(Transport::Tcp), addr, port)
    }

    ///
    /// # Description
    ///
    /// Returns whether traffic to `addr`:`port` over `transport` is permitted. `transport` is
    /// `None` for a socket that has no ports, such as a raw socket, which can reach every port
    /// over every transport: an allow rule permits it only if the rule names neither a transport
    /// nor a port, and every deny rule that covers `addr` denies it.
    ///
    /// `addr` is an IPv4 or an IPv6 address. An IPv4-mapped IPv6 address (`::ffff:a.b.c.d`), as
    /// which a dual-stack socket reaches an IPv4 destination, is checked as the IPv4 address that
    /// it maps, so that it cannot bypass the rules for that address.
    ///
    /// Under a deny-by-default policy the configured resolver is usually not among the allowed
    /// destinations, yet name resolution must succeed for those destinations to be reachable.
    /// When the DNS exception is enabled, destinations on the DNS port are permitted over TCP and
    /// UDP regardless of destination IP, mirroring the always-allow `:53` rule other Nanvix
    /// consumers (e.g. MXC's LXC and WSLC backends) install in allowlist mode.
    ///
    /// The exception is disabled by default and is evaluated after the deny rules, so it never
    /// overrides an explicit deny. Restricting it to specific resolver IPs is left to the
    /// caller, which can encode them as allow rules instead.
    ///
    /// A rule for the local host covers `addr` if [`HostTarget::LocalHost`] matches it when the
    /// traffic is checked, and, for an allow rule, if the routes of the host deliver the traffic to
    /// it, over `transport` to `port`, to the host itself. If the host cannot tell, such a rule
    /// denies the destinations other than loopback addresses that it may cover, as a deny rule,
    /// and permits none of them, as an allow rule.
    ///
    pub fn permits_endpoint(
        &self,
        transport: Option<Transport>,
        addr: impl Into<IpAddr>,
        port: u16,
    ) -> bool {
        let delivery = |addr: IpAddr| delivers_locally(addr, transport.map(|t| (t, port)));
        self.evaluate(transport, addr.into(), port, &interface_addresses, &delivery)
            == HostAction::Allow
    }

    ///
    /// # Description
    ///
    /// Returns the deny rules that name a single address of the local host that
    /// [`HostTarget::LocalHost`] matches: a loopback address or an address of an interface.
    ///
    /// Such a rule does not deny the other addresses of the local host, through which a service of
    /// the host that listens on the wildcard address may stay reachable, so it may need the local
    /// host as its target instead (see [`HostTarget::LocalHost`]).
    ///
    pub fn local_address_deny_rules(&self) -> Vec<HostRule> {
        self.local_address_deny_rules_with(&interface_addresses)
    }

    /// Returns what [`HostFilter::local_address_deny_rules`] does, with `interfaces` listing the
    /// addresses of the interfaces of the local host.
    fn local_address_deny_rules_with(&self, interfaces: InterfaceLookup<'_>) -> Vec<HostRule> {
        // Lists the addresses of the interfaces once, and only if a rule needs them.
        let listed: OnceCell<Option<Vec<IpAddr>>> = OnceCell::new();
        self.deny
            .iter()
            .filter(|rule| {
                let HostTarget::Cidr(cidr) = rule.target else {
                    return false;
                };
                cidr.single_address().is_some_and(|addr| {
                    addr.is_loopback()
                        || listed
                            .get_or_init(interfaces)
                            .as_ref()
                            .is_some_and(|addresses| addresses.contains(&addr))
                })
            })
            .copied()
            .collect()
    }

    /// Returns `true` if this policy applies no restrictions: the default action is allow and
    /// there are no deny rules. Used to decide whether traffic that the rules cannot describe,
    /// such as traffic of a socket other than an IPv4 or IPv6 one, or to a destination other than
    /// an IPv4 or IPv6 one, should be permitted.
    pub fn is_allow_all(&self) -> bool {
        self.default_action == HostAction::Allow && self.deny.is_empty()
    }
}

//==================================================================================================
// Unit tests
//==================================================================================================

#[cfg(test)]
mod tests;
