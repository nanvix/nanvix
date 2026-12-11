// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host egress filtering for guest network connections.
//!
//! Nanvix proxies guest sockets through the host-side network daemon, so the
//! daemon is the natural enforcement point for per-host egress policy. The types
//! here carry a resolved policy -- a default action plus allow and deny rules,
//! each an IPv4 address or CIDR block optionally narrowed to a transport and a
//! port (typically forwarded by a consumer such as MXC) -- and answer the single
//! question the daemon asks before completing a `connect()` or `sendto()`: *is
//! this destination permitted?*

//==================================================================================================
// Imports
//==================================================================================================

use ::std::num::NonZeroU16;

//==================================================================================================
// Ipv4Cidr
//==================================================================================================

///
/// # Description
///
/// A single IPv4 address or CIDR block.
///
/// Stored as a network-order base address and mask so membership tests reduce to
/// a pair of bitwise operations.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Cidr {
    /// Network address (already masked).
    base: u32,
    /// Prefix mask (e.g. `/24` -> `0xffff_ff00`).
    mask: u32,
}

impl Ipv4Cidr {
    ///
    /// # Description
    ///
    /// Parses an entry of the form `a.b.c.d` (a single host, implicit `/32`) or
    /// `a.b.c.d/n` (a CIDR block).
    ///
    /// # Returns
    ///
    /// The parsed block, or `None` if the address is malformed or the prefix is
    /// outside `0..=32`.
    ///
    pub fn parse(entry: &str) -> Option<Self> {
        let (addr_str, prefix): (&str, u8) = match entry.trim().split_once('/') {
            Some((addr, pfx)) => {
                let p: u8 = pfx.trim().parse().ok()?;
                if p > 32 {
                    return None;
                }
                (addr.trim(), p)
            },
            None => (entry.trim(), 32u8),
        };
        let addr: ::std::net::Ipv4Addr = addr_str.parse().ok()?;
        let base: u32 = u32::from(addr);
        let mask: u32 = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        Some(Self {
            base: base & mask,
            mask,
        })
    }

    /// Returns whether `addr` (network-order octets) falls within this block.
    pub fn contains(&self, addr: [u8; 4]) -> bool {
        let ip: u32 = u32::from_be_bytes(addr);
        (ip & self.mask) == self.base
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
/// A host rule: an IPv4 address or CIDR block, optionally narrowed to a transport and a port.
///
/// The textual form is [`HostRule::SYNTAX`]:
///
/// | Rule                 | Matches                          |
/// |----------------------|----------------------------------|
/// | `10.0.0.0/8`         | every port, over every transport |
/// | `tcp:10.0.0.0/8`     | every TCP port                   |
/// | `tcp:127.0.0.1:8080` | TCP port 8080 only               |
/// | `10.0.0.1:22`        | port 22, over TCP and UDP        |
///
/// A socket that has no ports, such as a raw socket, can reach every port over every transport.
/// So it matches an allow rule only if the rule names neither a transport nor a port, and it
/// matches every deny rule that covers its destination address.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostRule {
    /// Destination addresses.
    cidr: Ipv4Cidr,
    /// Transport, or `None` for every transport.
    transport: Option<Transport>,
    /// Destination port, or `None` for every port.
    port: Option<NonZeroU16>,
}

impl HostRule {
    /// Textual form of a host rule: an optional transport, an IPv4 address or CIDR block, and an
    /// optional port.
    pub const SYNTAX: &'static str = "[tcp:|udp:]<ipv4>[/<n>][:<port>]";

    ///
    /// # Description
    ///
    /// Creates a host rule.
    ///
    /// # Parameters
    ///
    /// - `cidr`: Destination addresses.
    /// - `transport`: Transport, or `None` for every transport.
    /// - `port`: Destination port, or `None` for every port.
    ///
    /// # Returns
    ///
    /// The host rule.
    ///
    pub fn new(cidr: Ipv4Cidr, transport: Option<Transport>, port: Option<NonZeroU16>) -> Self {
        Self {
            cidr,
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
    /// malformed, or the port is not a decimal number in `1..=65535`.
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
        let (cidr, port): (&str, Option<NonZeroU16>) = match rest.split_once(':') {
            Some((cidr, port)) => (cidr, Some(parse_port(port)?)),
            None => (rest, None),
        };
        Some(Self::new(Ipv4Cidr::parse(cidr)?, transport, port))
    }

    /// Returns the destination addresses of the rule.
    pub fn cidr(&self) -> Ipv4Cidr {
        self.cidr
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

    /// Returns whether the rule, as an allow rule, permits traffic to `addr`:`port` over
    /// `transport`, which is `None` for a socket that has no ports.
    fn allows(&self, transport: Option<Transport>, addr: [u8; 4], port: u16) -> bool {
        self.cidr.contains(addr)
            && match transport {
                Some(transport) => self.names(transport, port),
                None => self.is_address_only(),
            }
    }

    /// Returns whether the rule, as a deny rule, denies traffic to `addr`:`port` over
    /// `transport`, which is `None` for a socket that has no ports.
    fn denies(&self, transport: Option<Transport>, addr: [u8; 4], port: u16) -> bool {
        self.cidr.contains(addr)
            && match transport {
                Some(transport) => self.names(transport, port),
                None => true,
            }
    }

    /// Returns whether the rule names `port` over `transport`.
    fn names(&self, transport: Transport, port: u16) -> bool {
        self.transport.is_none_or(|rule| rule == transport)
            && self.port.is_none_or(|rule| rule.get() == port)
    }
}

impl From<Ipv4Cidr> for HostRule {
    /// Creates an address-only rule, which names every port over every transport.
    fn from(cidr: Ipv4Cidr) -> Self {
        Self::new(cidr, None, None)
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
/// collections. Each rule names IPv4 destinations, optionally narrowed to a transport and a port
/// (see [`HostRule`]). Destinations are evaluated with fixed precedence:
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
    pub fn new(
        default_action: HostAction,
        allow: Vec<HostRule>,
        deny: Vec<HostRule>,
        allow_dns: bool,
    ) -> Self {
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

    /// Returns the allow rules.
    pub fn allow_rules(&self) -> &[HostRule] {
        &self.allow
    }

    /// Returns the deny rules.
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
    /// Evaluates the policy for traffic to `addr` (IPv4 octets) and `port` over `transport`,
    /// which is `None` for a socket that has no ports.
    ///
    fn evaluate(&self, transport: Option<Transport>, addr: [u8; 4], port: u16) -> HostAction {
        if self
            .deny
            .iter()
            .any(|rule| rule.denies(transport, addr, port))
        {
            return HostAction::Deny;
        }
        let allowed_by_rule: bool = self
            .allow
            .iter()
            .any(|rule| rule.allows(transport, addr, port));
        let allowed_as_dns: bool = self.allow_dns && transport.is_some() && port == Self::DNS_PORT;
        if allowed_by_rule || allowed_as_dns {
            HostAction::Allow
        } else {
            self.default_action
        }
    }

    /// Returns whether every port of `addr` (IPv4 octets) is permitted over every transport,
    /// ignoring the DNS exception. This is the verdict for a socket that has no ports, such as a
    /// raw socket.
    pub fn permits(&self, addr: [u8; 4]) -> bool {
        self.evaluate(None, addr, 0) == HostAction::Allow
    }

    /// Returns whether a TCP connection to `addr`:`port` is permitted (see
    /// [`HostFilter::permits_endpoint`]).
    pub fn permits_connection(&self, addr: [u8; 4], port: u16) -> bool {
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
    pub fn permits_endpoint(&self, transport: Option<Transport>, addr: [u8; 4], port: u16) -> bool {
        self.evaluate(transport, addr, port) == HostAction::Allow
    }

    /// Returns `true` if this policy applies no restrictions: the default action is allow and
    /// there are no deny rules. Used to decide whether traffic that the rules cannot describe,
    /// such as traffic of a socket other than an IPv4 one or to a destination other than an IPv4
    /// one, should be permitted.
    pub fn is_allow_all(&self) -> bool {
        self.default_action == HostAction::Allow && self.deny.is_empty()
    }
}

//==================================================================================================
// Unit tests
//==================================================================================================

#[cfg(test)]
mod tests;
