// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn deny_all_blocks_everything() {
    let f = HostFilter::deny_all();
    assert!(!f.permits([0, 0, 0, 0]));
    assert!(!f.permits([8, 8, 8, 8]));
    assert!(!f.is_allow_all());
}

#[test]
fn default_is_allow_all() {
    assert_eq!(HostFilter::default(), HostFilter::allow_all());
}

#[test]
fn cidr_host_match() {
    let c = IpCidr::parse("192.168.1.10").unwrap();
    assert!(c.contains([192, 168, 1, 10]));
    assert!(!c.contains([192, 168, 1, 11]));
}

#[test]
fn cidr_block_match() {
    let c = IpCidr::parse("10.0.0.0/8").unwrap();
    assert!(c.contains([10, 1, 2, 3]));
    assert!(!c.contains([11, 0, 0, 1]));
}

#[test]
fn cidr_rejects_bad_input() {
    assert!(IpCidr::parse("nope").is_none());
    assert!(IpCidr::parse("1.2.3.4/33").is_none());
    assert!(IpCidr::parse("256.0.0.1").is_none());
}

#[test]
fn allowlist_denies_by_default() {
    let f = HostFilter::from_lists(&["1.1.1.1".to_string()], &[], false).unwrap();
    assert!(f.permits([1, 1, 1, 1]));
    assert!(!f.permits([8, 8, 8, 8]));
}

#[test]
fn blocklist_allows_by_default() {
    let f = HostFilter::from_lists(&[], &["8.8.8.8".to_string()], false).unwrap();
    assert!(!f.permits([8, 8, 8, 8]));
    assert!(f.permits([1, 1, 1, 1]));
}

#[test]
fn empty_is_allow_all() {
    let f = HostFilter::from_lists(&[], &[], false).unwrap();
    assert_eq!(f, HostFilter::allow_all());
    assert!(f.permits([8, 8, 8, 8]));
}

#[test]
fn is_allow_all_reflects_filtering() {
    assert!(HostFilter::allow_all().is_allow_all());
    assert!(!HostFilter::from_lists(&["1.1.1.1".to_string()], &[], false)
        .unwrap()
        .is_allow_all());
    assert!(!HostFilter::from_lists(&[], &["8.8.8.8".to_string()], false)
        .unwrap()
        .is_allow_all());
}

#[test]
fn allowlist_exempts_dns_port_when_opted_in() {
    let f = HostFilter::from_lists(&["1.1.1.1".to_string()], &[], true).unwrap();
    // A resolver outside the allowlist is reachable on port 53 only.
    assert!(f.permits_connection([8, 8, 8, 8], 53));
    assert!(!f.permits_connection([8, 8, 8, 8], 443));
    // Allowed hosts remain reachable on any port.
    assert!(f.permits_connection([1, 1, 1, 1], 443));
}

#[test]
fn strict_allowlist_denies_dns_port() {
    // Without the opt-in carve-out, even :53 must match an allowlist block.
    let f = HostFilter::from_lists(&["1.1.1.1".to_string()], &[], false).unwrap();
    assert!(!f.permits_connection([8, 8, 8, 8], 53));
    assert!(f.permits_connection([1, 1, 1, 1], 53));
}

#[test]
fn dns_exemption_scoped_to_allowlist() {
    // Deny-all stays fully closed, including DNS.
    assert!(!HostFilter::deny_all().permits_connection([8, 8, 8, 8], 53));
    // Blocklist never has the carve-out override an explicit block.
    let f = HostFilter::from_lists(&[], &["8.8.8.8".to_string()], true).unwrap();
    assert!(!f.permits_connection([8, 8, 8, 8], 53));
    assert!(f.permits_connection([1, 1, 1, 1], 53));
}

#[test]
fn from_lists_rejects_malformed_allow_rule() {
    let err = HostFilter::from_lists(&["1.1.1.1".to_string(), "nope".to_string()], &[], false)
        .expect_err("malformed allow rule must be rejected");
    assert_eq!(err.entry(), "nope");
}

#[test]
fn from_lists_rejects_malformed_block_rule() {
    // A dropped block rule would widen egress, so the whole policy must fail.
    let err =
        HostFilter::from_lists(&[], &["8.8.8.8".to_string(), "8.8.4.4/33".to_string()], false)
            .expect_err("malformed block rule must be rejected");
    assert_eq!(err.entry(), "8.8.4.4/33");
}

#[test]
fn from_lists_validates_block_rules_alongside_allow_rules() {
    // Block rules are validated even when the allowlist would take precedence.
    let res = HostFilter::from_lists(&["1.1.1.1".to_string()], &["bad".to_string()], false);
    assert_eq!(
        res.expect_err("malformed block rule must be rejected")
            .entry(),
        "bad"
    );
}

#[test]
fn from_lists_composes_allowlist_with_block_rules() {
    let f = HostFilter::from_lists(&["10.0.0.0/8".to_string()], &["10.0.0.1".to_string()], true)
        .unwrap();
    assert_eq!(f.default_action(), HostAction::Deny);
    // The block rule narrows the allowlist instead of being ignored.
    assert!(!f.permits([10, 0, 0, 1]));
    assert!(f.permits([10, 0, 0, 2]));
    assert!(!f.permits([8, 8, 8, 8]));
    // The DNS exception never reopens an explicitly denied destination.
    assert!(!f.permits_connection([10, 0, 0, 1], 53));
    assert!(f.permits_connection([8, 8, 8, 8], 53));
}

//==================================================================================================
// Composed policy
//==================================================================================================

/// Converts string literals into owned rule entries.
fn rules(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|e| e.to_string()).collect()
}

/// Builds a validated policy from string-literal rules.
fn policy(
    default_action: HostAction,
    allow: &[&str],
    deny: &[&str],
    allow_dns: bool,
) -> HostFilter {
    HostFilter::from_rules(default_action, &rules(allow), &rules(deny), allow_dns).unwrap()
}

#[test]
fn empty_rules_follow_default_action() {
    let open = policy(HostAction::Allow, &[], &[], false);
    assert!(open.permits([8, 8, 8, 8]));
    assert!(open.is_allow_all());
    let closed = policy(HostAction::Deny, &[], &[], false);
    assert!(!closed.permits([8, 8, 8, 8]));
    assert!(!closed.is_allow_all());
    assert_eq!(closed, HostFilter::deny_all());
}

#[test]
fn combined_rules_fall_back_to_default_action() {
    for default_action in [HostAction::Allow, HostAction::Deny] {
        let f = policy(default_action, &["10.0.0.0/8"], &["10.1.0.0/16"], false);
        assert!(f.permits([10, 2, 0, 1]));
        assert!(!f.permits([10, 1, 0, 1]));
        // Unmatched traffic follows the explicit default action.
        assert_eq!(f.permits([8, 8, 8, 8]), default_action == HostAction::Allow);
        // Deny rules always restrict, so non-IPv4 destinations are never waved through.
        assert!(!f.is_allow_all());
    }
}

#[test]
fn deny_wins_on_overlap_regardless_of_order() {
    let forward = policy(HostAction::Allow, &["1.1.1.1", "10.0.0.0/8"], &["10.0.0.0/8"], false);
    let reverse = policy(HostAction::Allow, &["10.0.0.0/8", "1.1.1.1"], &["10.0.0.0/8"], false);
    for f in [&forward, &reverse] {
        assert!(!f.permits([10, 0, 0, 1]));
        assert!(f.permits([1, 1, 1, 1]));
    }
    // A narrow deny carves a hole out of a broad allow, and a narrow allow cannot reopen a
    // broad deny.
    let narrow_deny = policy(HostAction::Deny, &["10.0.0.0/8"], &["10.0.0.1"], false);
    assert!(!narrow_deny.permits([10, 0, 0, 1]));
    assert!(narrow_deny.permits([10, 0, 0, 2]));
    let broad_deny = policy(HostAction::Allow, &["10.0.0.1"], &["10.0.0.0/8"], false);
    assert!(!broad_deny.permits([10, 0, 0, 1]));
}

#[test]
fn duplicate_rules_do_not_change_verdicts() {
    let single = policy(HostAction::Deny, &["1.1.1.1"], &["10.0.0.1"], false);
    let duplicated =
        policy(HostAction::Deny, &["1.1.1.1", "1.1.1.1/32"], &["10.0.0.1", "10.0.0.1"], false);
    for addr in [[1, 1, 1, 1], [10, 0, 0, 1], [8, 8, 8, 8]] {
        assert_eq!(single.permits(addr), duplicated.permits(addr));
    }
}

#[test]
fn zero_prefix_matches_every_address() {
    let allow_any = policy(HostAction::Deny, &["0.0.0.0/0"], &["8.8.8.8"], false);
    assert!(allow_any.permits([255, 255, 255, 255]));
    assert!(allow_any.permits([0, 0, 0, 0]));
    assert!(!allow_any.permits([8, 8, 8, 8]));
    // A /0 deny closes every IPv4 destination, even explicitly allowed ones and DNS.
    let deny_any = policy(HostAction::Allow, &["1.1.1.1"], &["0.0.0.0/0"], true);
    assert!(!deny_any.permits([1, 1, 1, 1]));
    assert!(!deny_any.permits_connection([8, 8, 8, 8], 53));
    assert!(!deny_any.is_allow_all());
}

#[test]
fn dns_exception_is_disabled_by_default() {
    assert!(!HostFilter::default().allows_dns());
    assert!(!HostFilter::allow_all().allows_dns());
    assert!(!HostFilter::deny_all().allows_dns());
    assert!(
        !policy(HostAction::Deny, &["1.1.1.1"], &[], false).permits_connection([8, 8, 8, 8], 53)
    );
}

#[test]
fn dns_exception_permits_only_dns_port() {
    let f = policy(HostAction::Deny, &[], &[], true);
    assert!(f.permits_connection([8, 8, 8, 8], 53));
    assert!(!f.permits_connection([8, 8, 8, 8], 443));
    // permits() has no port, so it never applies the exception.
    assert!(!f.permits([8, 8, 8, 8]));
}

#[test]
fn dns_exception_never_overrides_deny_rule() {
    let f = policy(HostAction::Deny, &["8.8.8.8"], &["8.8.8.8"], true);
    assert!(!f.permits_connection([8, 8, 8, 8], 53));
    assert!(f.permits_connection([8, 8, 4, 4], 53));
}

#[test]
fn from_rules_rejects_malformed_rules() {
    let err = HostFilter::from_rules(HostAction::Deny, &rules(&["1.1.1.1"]), &rules(&["x"]), false)
        .expect_err("malformed deny rule must be rejected");
    assert_eq!(err.entry(), "x");
    let err = HostFilter::from_rules(HostAction::Allow, &rules(&["1.1.1.1/-1"]), &[], false)
        .expect_err("malformed allow rule must be rejected");
    assert_eq!(err.entry(), "1.1.1.1/-1");
}

#[test]
fn from_lists_translates_legacy_postures() {
    let allowlist = HostFilter::from_lists(&rules(&["1.1.1.1"]), &[], true).unwrap();
    assert_eq!(allowlist, policy(HostAction::Deny, &["1.1.1.1"], &[], true));
    let blocklist = HostFilter::from_lists(&[], &rules(&["8.8.8.8"]), true).unwrap();
    assert_eq!(blocklist, policy(HostAction::Allow, &[], &["8.8.8.8"], false));
    assert_eq!(HostFilter::from_lists(&[], &[], true).unwrap(), HostFilter::allow_all());
}

//==================================================================================================
// Endpoint rules
//==================================================================================================

/// IPv4 loopback address.
const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

#[test]
fn rule_parses_transport_and_port() {
    let cases: [(&str, Option<Transport>, Option<u16>); 6] = [
        ("127.0.0.1", None, None),
        ("tcp:127.0.0.1:8080", Some(Transport::Tcp), Some(8080)),
        ("udp:0.0.0.0/0:53", Some(Transport::Udp), Some(53)),
        ("tcp:10.0.0.0/8", Some(Transport::Tcp), None),
        ("10.0.0.1:22", None, Some(22)),
        (" udp:10.0.0.1:65535 ", Some(Transport::Udp), Some(65535)),
    ];
    for (entry, transport, port) in cases {
        let rule: HostRule = HostRule::parse(entry).expect(entry);
        assert_eq!(rule.transport(), transport, "transport of {entry}");
        assert_eq!(rule.port().map(NonZeroU16::get), port, "port of {entry}");
        assert_eq!(rule.is_address_only(), transport.is_none() && port.is_none(), "{entry}");
    }
    let any: HostRule = HostRule::parse("udp:0.0.0.0/0:53").expect("valid rule");
    assert!(matches!(any.target(), HostTarget::Cidr(cidr) if cidr.contains([8, 8, 8, 8])));
    let block: IpCidr = IpCidr::parse("10.0.0.0/8").expect("valid block");
    assert_eq!(HostRule::parse("10.0.0.0/8"), Some(HostRule::from(block)));
}

#[test]
fn rule_rejects_malformed_entries() {
    for entry in [
        "tcp:",
        "tcp:1.2.3.4:",
        "1.2.3.4:0",
        "1.2.3.4:65536",
        "1.2.3.4:+80",
        "1.2.3.4:80:90",
        "1.2.3.4:http",
        "TCP:1.2.3.4",
        "sctp:1.2.3.4",
        "udp:tcp:1.2.3.4",
        "tcp:1.2.3.4/33:80",
    ] {
        assert_eq!(HostRule::parse(entry), None, "{entry} should be rejected");
    }
    let err = HostFilter::from_rules(HostAction::Deny, &rules(&["tcp:1.2.3.4:0"]), &[], false)
        .expect_err("port 0 must be rejected");
    assert_eq!(err.entry(), "tcp:1.2.3.4:0");
}

#[test]
fn endpoint_rule_permits_only_its_transport_and_port() {
    let f = policy(HostAction::Deny, &["tcp:127.0.0.1:8080"], &[], false);
    assert!(f.permits_endpoint(Some(Transport::Tcp), LOOPBACK, 8080));
    // The same address on another port, or over another transport, stays denied.
    assert!(!f.permits_endpoint(Some(Transport::Tcp), LOOPBACK, 8081));
    assert!(!f.permits_endpoint(Some(Transport::Udp), LOOPBACK, 8080));
    assert!(!f.permits_endpoint(None, LOOPBACK, 8080));
    assert!(!f.permits(LOOPBACK));
    // So do DNS and every other destination.
    assert!(!f.permits_endpoint(Some(Transport::Udp), [8, 8, 8, 8], 53));
    assert!(!f.permits_endpoint(Some(Transport::Tcp), LOOPBACK, 53));
    assert!(!f.permits_endpoint(Some(Transport::Tcp), [127, 0, 0, 2], 8080));
}

#[test]
fn transport_and_port_rules_widen_independently() {
    let tcp_any_port = policy(HostAction::Deny, &["tcp:10.0.0.0/8"], &[], false);
    assert!(tcp_any_port.permits_endpoint(Some(Transport::Tcp), [10, 1, 2, 3], 1));
    assert!(!tcp_any_port.permits_endpoint(Some(Transport::Udp), [10, 1, 2, 3], 1));
    assert!(!tcp_any_port.permits_endpoint(None, [10, 1, 2, 3], 0));

    let both_transports = policy(HostAction::Deny, &["10.0.0.1:22"], &[], false);
    assert!(both_transports.permits_endpoint(Some(Transport::Tcp), [10, 0, 0, 1], 22));
    assert!(both_transports.permits_endpoint(Some(Transport::Udp), [10, 0, 0, 1], 22));
    assert!(!both_transports.permits_endpoint(Some(Transport::Tcp), [10, 0, 0, 1], 23));
    assert!(!both_transports.permits_endpoint(None, [10, 0, 0, 1], 22));

    // An address-only rule keeps its meaning: every port, over every transport.
    let address_only = policy(HostAction::Deny, &["127.0.0.1"], &[], false);
    for transport in [Some(Transport::Tcp), Some(Transport::Udp), None] {
        assert!(address_only.permits_endpoint(transport, LOOPBACK, 9));
    }
}

#[test]
fn deny_rules_cover_sockets_without_ports() {
    let f = policy(HostAction::Allow, &[], &["tcp:10.0.0.1:22"], false);
    assert!(!f.permits_endpoint(Some(Transport::Tcp), [10, 0, 0, 1], 22));
    assert!(f.permits_endpoint(Some(Transport::Tcp), [10, 0, 0, 1], 23));
    assert!(f.permits_endpoint(Some(Transport::Udp), [10, 0, 0, 1], 22));
    // A raw socket could reach the denied port, so any deny rule for its address denies it.
    assert!(!f.permits_endpoint(None, [10, 0, 0, 1], 0));
    assert!(f.permits_endpoint(None, [10, 0, 0, 2], 0));
    assert!(!f.is_allow_all());
}

#[test]
fn dns_exception_covers_tcp_and_udp_only() {
    let f = policy(HostAction::Deny, &[], &[], true);
    assert!(f.permits_endpoint(Some(Transport::Tcp), [8, 8, 8, 8], 53));
    assert!(f.permits_endpoint(Some(Transport::Udp), [8, 8, 8, 8], 53));
    assert!(!f.permits_endpoint(Some(Transport::Udp), [8, 8, 8, 8], 54));
    assert!(!f.permits_endpoint(None, [8, 8, 8, 8], 53));
    // A deny rule for one transport still wins over the exception.
    let f = policy(HostAction::Deny, &[], &["udp:0.0.0.0/0:53"], true);
    assert!(!f.permits_endpoint(Some(Transport::Udp), [8, 8, 8, 8], 53));
    assert!(f.permits_endpoint(Some(Transport::Tcp), [8, 8, 8, 8], 53));
}

//==================================================================================================
// Rules for the local host
//==================================================================================================

/// Address of an interface of the local host, in the tests that do not use the real interfaces.
const INTERFACE: [u8; 4] = [192, 168, 1, 10];

/// Address outside of the local host, next to [`INTERFACE`].
const NEIGHBOR: [u8; 4] = [192, 168, 1, 11];

/// Lists the loopback address and [`INTERFACE`] as the interface addresses of the local host.
fn one_interface() -> Option<Vec<IpAddr>> {
    Some(vec![IpAddr::from(LOOPBACK), IpAddr::from(INTERFACE)])
}

/// Fails to list the addresses of the interfaces of the local host.
fn no_interfaces() -> Option<Vec<IpAddr>> {
    None
}

/// Confirms that the local host delivers traffic to every address of its interfaces to itself.
fn delivered_locally(_: IpAddr) -> Option<bool> {
    Some(true)
}

/// Returns whether `f` permits traffic to `addr`:`port` over `transport`, with the interfaces of
/// the local host that `interfaces` lists, to which the host delivers traffic to itself.
fn permits_with(
    f: &HostFilter,
    interfaces: InterfaceLookup<'_>,
    transport: Option<Transport>,
    addr: impl Into<IpAddr>,
    port: u16,
) -> bool {
    f.evaluate(transport, addr.into(), port, interfaces, &delivered_locally) == HostAction::Allow
}

/// Returns whether `f` permits TCP traffic to `addr`:8080, with the interface that
/// [`one_interface`] lists, to which `delivery` tells whether the host delivers traffic to itself.
fn permits_via(f: &HostFilter, delivery: DeliveryLookup<'_>, addr: impl Into<IpAddr>) -> bool {
    let tcp: Option<Transport> = Some(Transport::Tcp);
    f.evaluate(tcp, addr.into(), 8080, &one_interface, delivery) == HostAction::Allow
}

/// Returns the address from which this host sends to a remote IPv4 destination, an address of one
/// of its interfaces that routing finds without listing them, or `None` if the host has no route to
/// one.
fn source_address() -> Option<IpAddr> {
    // Connecting a UDP socket sends nothing: it only picks the route and the source address.
    let socket: ::std::net::UdpSocket = ::std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[test]
fn local_host_rule_parses_and_formats() {
    let cases: [(&str, Option<Transport>, Option<u16>); 5] = [
        ("host", None, None),
        ("tcp:host", Some(Transport::Tcp), None),
        ("tcp:host:8080", Some(Transport::Tcp), Some(8080)),
        ("udp:host:53", Some(Transport::Udp), Some(53)),
        ("host:22", None, Some(22)),
    ];
    for (entry, transport, port) in cases {
        let rule: HostRule = HostRule::parse(entry).expect(entry);
        assert_eq!(rule.target(), HostTarget::LocalHost, "target of {entry}");
        assert_eq!(rule.transport(), transport, "transport of {entry}");
        assert_eq!(rule.port().map(NonZeroU16::get), port, "port of {entry}");
        assert_eq!(rule.to_string(), entry, "{entry} should format as it parses");
    }
    // Every rule formats as it parses, so that it parses back to itself.
    for entry in "10.0.0.0/8 tcp:127.0.0.1:8080 udp:0.0.0.0/0:53 10.0.0.1:22 host".split(' ') {
        let rule: HostRule = HostRule::parse(entry).expect(entry);
        assert_eq!(rule.to_string(), entry, "{entry} should format as it parses");
    }
    // A block formats with its network address.
    let block: HostRule = HostRule::parse("10.1.2.3/8").expect("valid rule");
    assert_eq!(block.to_string(), "10.0.0.0/8");
    for entry in "host/8 tcp:host/32:80 HOST localhost tcp:host:0 hosts host:".split(' ') {
        assert_eq!(HostRule::parse(entry), None, "{entry} should be rejected");
    }
}

#[test]
fn local_host_deny_rule_covers_every_local_address() {
    let f = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    let tcp: Option<Transport> = Some(Transport::Tcp);
    // Every address of the loopback block and of the interfaces of the host is denied.
    for addr in [LOOPBACK, [127, 0, 0, 2], [127, 255, 255, 254], INTERFACE] {
        assert!(!permits_with(&f, &one_interface, tcp, addr, 8080), "{addr:?}:8080");
        // A socket without ports could reach the denied port.
        assert!(!permits_with(&f, &one_interface, None, addr, 0), "{addr:?} without ports");
    }
    // Other destinations, ports and transports are not.
    assert!(permits_with(&f, &one_interface, tcp, NEIGHBOR, 8080));
    assert!(permits_with(&f, &one_interface, tcp, [10, 0, 0, 1], 8080));
    assert!(permits_with(&f, &one_interface, tcp, LOOPBACK, 8081));
    assert!(permits_with(&f, &one_interface, Some(Transport::Udp), INTERFACE, 8080));
    assert!(permits_with(&f, &one_interface, None, NEIGHBOR, 0));
    // A deny rule for the local host wins over an allow rule for a block that covers the address.
    let f = policy(HostAction::Deny, &["192.168.1.0/24"], &["tcp:host:8080"], false);
    assert!(!permits_with(&f, &one_interface, tcp, INTERFACE, 8080));
    assert!(permits_with(&f, &one_interface, tcp, NEIGHBOR, 8080));
}

#[test]
fn local_host_allow_rule_permits_every_local_address() {
    let f = policy(HostAction::Deny, &["tcp:host:8080"], &[], false);
    let tcp: Option<Transport> = Some(Transport::Tcp);
    for addr in [LOOPBACK, [127, 0, 0, 2], INTERFACE] {
        assert!(permits_with(&f, &one_interface, tcp, addr, 8080), "{addr:?}:8080");
        // A rule with a transport and a port does not permit a socket without ports.
        assert!(!permits_with(&f, &one_interface, None, addr, 0), "{addr:?} without ports");
    }
    assert!(!permits_with(&f, &one_interface, tcp, NEIGHBOR, 8080));
    assert!(!permits_with(&f, &one_interface, tcp, INTERFACE, 8081));
    // A rule for every port over every transport permits a socket without ports.
    let f = policy(HostAction::Deny, &["host"], &[], false);
    assert!(permits_with(&f, &one_interface, None, INTERFACE, 0));
    assert!(!permits_with(&f, &one_interface, None, NEIGHBOR, 0));
}

#[test]
fn local_host_rule_fails_closed_without_interface_addresses() {
    let tcp: Option<Transport> = Some(Transport::Tcp);
    // A deny rule denies the destinations that it may cover, and an allow rule permits none.
    let blocklist = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    assert!(!permits_with(&blocklist, &no_interfaces, tcp, NEIGHBOR, 8080));
    assert!(permits_with(&blocklist, &no_interfaces, tcp, NEIGHBOR, 8081));
    let allowlist = policy(HostAction::Deny, &["tcp:host:8080", "host"], &[], false);
    assert!(!permits_with(&allowlist, &no_interfaces, tcp, INTERFACE, 8080));
    // A failed listing is not retried for the next rule of the check, which a retry would match.
    let lookups: ::std::cell::Cell<usize> = ::std::cell::Cell::new(0);
    let flaky = || one_interface().filter(|_| lookups.replace(lookups.get() + 1) > 0);
    assert!(!permits_with(&allowlist, &flaky, tcp, INTERFACE, 8080));
    assert_eq!(lookups.get(), 1, "the check should list the interfaces once");
    // The loopback block needs no list.
    assert!(!permits_with(&blocklist, &no_interfaces, tcp, [127, 0, 0, 2], 8080));
    assert!(permits_with(&allowlist, &no_interfaces, tcp, [127, 0, 0, 2], 8080));
}

#[test]
fn local_host_allow_rule_needs_local_delivery() {
    /// Routes traffic to every address of an interface elsewhere, as for one of another VRF.
    fn routed_elsewhere(_: IpAddr) -> Option<bool> {
        Some(false)
    }
    /// Fails to find out whether the local host delivers traffic to an address to itself.
    fn unknown(_: IpAddr) -> Option<bool> {
        None
    }
    let allowlist = policy(HostAction::Deny, &["tcp:host:8080"], &[], false);
    let blocklist = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    assert!(permits_via(&allowlist, &delivered_locally, INTERFACE));
    for delivery in [&routed_elsewhere as DeliveryLookup<'_>, &unknown] {
        // An allow rule fails closed, but the loopback block needs no route.
        assert!(!permits_via(&allowlist, delivery, INTERFACE));
        assert!(permits_via(&allowlist, delivery, [127, 0, 0, 2]));
        // A deny rule does not need local delivery, since denying more traffic is safe.
        assert!(!permits_via(&blocklist, delivery, INTERFACE));
    }
}

#[test]
fn local_delivery_is_looked_up_once_for_an_address_of_an_interface() {
    let lookups: ::std::cell::Cell<usize> = ::std::cell::Cell::new(0);
    let counting = |_: IpAddr| {
        lookups.set(lookups.get() + 1);
        Some(false)
    };
    // Two allow rules for the local host look up the route once.
    let f = policy(HostAction::Deny, &["tcp:host:8080", "host"], &[], false);
    assert!(!permits_via(&f, &counting, INTERFACE));
    assert_eq!(lookups.get(), 1);
    // Neither a deny rule, the loopback block, nor an address of no interface needs a route.
    let blocklist = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    assert!(!permits_via(&blocklist, &counting, INTERFACE));
    assert!(permits_via(&f, &counting, [127, 0, 0, 2]));
    assert!(!permits_via(&f, &counting, NEIGHBOR));
    assert_eq!(lookups.get(), 1);
}

#[test]
fn local_host_rule_follows_interface_changes() {
    let interfaces: ::std::cell::RefCell<Vec<IpAddr>> =
        ::std::cell::RefCell::new(vec![IpAddr::from(LOOPBACK)]);
    let listing = || Some(interfaces.borrow().clone());
    let tcp: Option<Transport> = Some(Transport::Tcp);
    let f = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    // The same policy denies an address only while an interface of the host has it.
    assert!(permits_with(&f, &listing, tcp, NEIGHBOR, 8080));
    interfaces.borrow_mut().push(IpAddr::from(NEIGHBOR));
    assert!(!permits_with(&f, &listing, tcp, NEIGHBOR, 8080));
    interfaces
        .borrow_mut()
        .retain(|addr| *addr != IpAddr::from(NEIGHBOR));
    assert!(permits_with(&f, &listing, tcp, NEIGHBOR, 8080));
}

#[test]
fn local_host_deny_rule_overrides_the_dns_exception() {
    let udp: Option<Transport> = Some(Transport::Udp);
    let f = policy(HostAction::Deny, &["10.0.0.0/8"], &["udp:host:53"], true);
    // DNS to the local host is denied, even when the interfaces cannot be listed.
    assert!(!permits_with(&f, &one_interface, udp, INTERFACE, 53));
    assert!(!permits_with(&f, &no_interfaces, udp, NEIGHBOR, 53));
    // The DNS exception permits DNS to other destinations.
    assert!(permits_with(&f, &one_interface, udp, NEIGHBOR, 53));
}

#[test]
fn interfaces_are_listed_only_when_a_local_host_rule_needs_them() {
    let lookups: ::std::cell::Cell<usize> = ::std::cell::Cell::new(0);
    let counting = || {
        lookups.set(lookups.get() + 1);
        one_interface()
    };
    let tcp: Option<Transport> = Some(Transport::Tcp);
    let f = policy(HostAction::Deny, &["tcp:host:8080"], &["tcp:host:8080", "10.0.0.0/8"], false);
    // Rules for other ports or transports, rules for addresses, even when listed after a rule for
    // the local host, and loopback destinations do not need the list.
    assert!(!permits_with(&f, &counting, tcp, NEIGHBOR, 8081));
    assert!(!permits_with(&f, &counting, Some(Transport::Udp), NEIGHBOR, 8080));
    assert!(!permits_with(&f, &counting, tcp, [127, 0, 0, 2], 8080));
    assert!(!permits_with(&f, &counting, tcp, [10, 0, 0, 1], 8080));
    let allowlist = policy(HostAction::Deny, &["tcp:host:8080", "10.0.0.0/8"], &[], false);
    assert!(permits_with(&allowlist, &counting, tcp, [10, 0, 0, 1], 8080));
    assert_eq!(lookups.get(), 0);
    // Two rules for the local host that need the list list the interfaces once, and deny wins.
    assert!(!permits_with(&f, &counting, tcp, INTERFACE, 8080));
    assert_eq!(lookups.get(), 1);
    // Neither does a destination that the DNS exception permits, or one that nothing would permit.
    let f = policy(HostAction::Deny, &["host"], &[], true);
    assert!(permits_with(&f, &counting, Some(Transport::Udp), NEIGHBOR, 53));
    let f = policy(HostAction::Deny, &["10.0.0.0/8"], &["host"], false);
    assert!(!permits_with(&f, &counting, Some(Transport::Udp), NEIGHBOR, 9));
    assert_eq!(lookups.get(), 1);
}

#[test]
fn local_address_deny_rules_name_one_local_address() {
    let deny: Vec<&str> = "tcp:127.0.0.1:8080 127.0.0.2 udp:192.168.1.10:53 tcp:host:8080 \
                           127.0.0.0/8 192.168.1.0/24 192.168.1.11"
        .split_whitespace()
        .collect();
    let f = policy(HostAction::Allow, &["127.0.0.1"], &deny, false);
    let rules = |interfaces: InterfaceLookup<'_>| -> Vec<String> {
        let rules: Vec<HostRule> = f.local_address_deny_rules_with(interfaces);
        rules.iter().map(HostRule::to_string).collect()
    };
    assert_eq!(rules(&one_interface), ["tcp:127.0.0.1:8080", "127.0.0.2", "udp:192.168.1.10:53"]);
    // Without the list of interfaces, only the loopback addresses are known to be local.
    assert_eq!(rules(&no_interfaces), ["tcp:127.0.0.1:8080", "127.0.0.2"]);
}

/// Tests that this host lists its addresses, and that a rule for the local host covers every one.
#[test]
fn local_host_rule_covers_the_interfaces_of_this_host() {
    // Addresses may change (DHCP, VPN): they are listed up to three times, until the list has the
    // loopback address and the one from which the host sends to a remote destination, if any.
    let addresses: Vec<IpAddr> = (0..3)
        .map(|_| interface_addresses().expect("the host should list its addresses"))
        .find(|list| {
            list.contains(&IpAddr::from(LOOPBACK))
                && source_address().is_none_or(|s| list.contains(&s))
        })
        .expect("the loopback address and the one from which the host sends should be listed");
    let listing = || Some(addresses.clone());
    let f = policy(HostAction::Allow, &[], &["udp:host:5353"], false);
    for addr in &addresses {
        assert!(!permits_with(&f, &listing, Some(Transport::Udp), *addr, 5353), "{addr:?}");
    }
    // Documentation addresses (RFC 5737) belong to no host, unless this one has one of them.
    let documentation: [[u8; 4]; 3] = [[192, 0, 2, 1], [198, 51, 100, 1], [203, 0, 113, 1]];
    if let Some(remote) = documentation
        .into_iter()
        .find(|a| !addresses.contains(&IpAddr::from(*a)))
    {
        assert!(permits_with(&f, &listing, Some(Transport::Udp), remote, 5353), "{remote:?}");
    }
}

//==================================================================================================
// IPv6
//==================================================================================================

/// Address of an IPv6 interface of the local host, in the tests that do not use the real ones.
const INTERFACE6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x10);

/// IPv6 address outside of the local host, next to [`INTERFACE6`].
const NEIGHBOR6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x11);

/// Link-local address of an IPv6 interface of the local host, in the tests that do not use the
/// real ones, which a host of another link may have too.
const LINK_LOCAL6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x10);

/// Returns the IPv6 address `addr`.
fn v6(addr: &str) -> Ipv6Addr {
    addr.parse().expect(addr)
}

/// Returns the IPv4-mapped IPv6 address of the IPv4 address `octets`.
fn mapped(octets: [u8; 4]) -> Ipv6Addr {
    Ipv4Addr::from(octets).to_ipv6_mapped()
}

/// Lists the loopback addresses, [`INTERFACE`], [`INTERFACE6`], and [`LINK_LOCAL6`] as the
/// interface addresses of the local host.
fn dual_stack_interface() -> Option<Vec<IpAddr>> {
    let ipv6: [Ipv6Addr; 3] = [Ipv6Addr::LOCALHOST, INTERFACE6, LINK_LOCAL6];
    Some(
        one_interface()?
            .into_iter()
            .chain(ipv6.map(IpAddr::V6))
            .collect(),
    )
}

#[test]
fn ipv6_cidr_matches_prefix_boundaries() {
    let any: IpCidr = IpCidr::parse("::/0").expect("valid block");
    assert!(any.contains(Ipv6Addr::UNSPECIFIED) && any.contains(v6("ffff::1")));
    assert!(!any.contains([0, 0, 0, 0]), "an IPv6 block covers no IPv4 address");
    let subnet: IpCidr = IpCidr::parse("2001:db8:1:2::5/64").expect("valid block");
    assert_eq!(subnet.to_string(), "2001:db8:1:2::/64");
    assert!(subnet.contains(v6("2001:db8:1:2::")));
    assert!(subnet.contains(v6("2001:db8:1:2:ffff:ffff:ffff:ffff")));
    assert!(!subnet.contains(v6("2001:db8:1:1:ffff:ffff:ffff:ffff")));
    assert!(!subnet.contains(v6("2001:db8:1:3::")));
    let single: IpCidr = IpCidr::parse("2001:db8::1").expect("valid address");
    assert_eq!(Some(single), IpCidr::parse("2001:db8::1/128"));
    assert_eq!(single.single_address(), Some(IpAddr::V6(v6("2001:db8::1"))));
    assert!(single.contains(v6("2001:db8::1")));
    assert!(!single.contains(v6("2001:db8::")) && !single.contains(v6("2001:db8::2")));
    for entry in [
        "2001:db8::/129",
        "2001:db8::/",
        "2001:db8:::1",
        "fe80::1%1",
        "[::1]",
        "::1/x",
    ] {
        assert_eq!(IpCidr::parse(entry), None, "{entry} should be rejected");
    }
}

#[test]
fn ipv4_mapped_blocks_are_ipv4_blocks() {
    assert_eq!(IpCidr::parse("::ffff:10.1.2.3"), IpCidr::parse("10.1.2.3"));
    assert_eq!(IpCidr::parse("::ffff:10.1.2.3/104"), IpCidr::parse("10.0.0.0/8"));
    assert_eq!(IpCidr::parse("::ffff:0.0.0.0/96"), IpCidr::parse("0.0.0.0/0"));
    // A wider block stays an IPv6 one, which covers no IPv4 address, even an IPv4-mapped one.
    let wide: IpCidr = IpCidr::parse("::ffff:0.0.0.0/95").expect("valid block");
    assert!(!wide.is_ipv4() && !wide.contains([10, 0, 0, 1]));
    assert!(!wide.contains(mapped([10, 0, 0, 1])), "an IPv4-mapped address is an IPv4 one");
    assert_eq!(wide.to_string(), "::fffe:0:0/95");
    assert!(IpCidr::parse("10.0.0.0/8").is_some_and(|block| block.contains(mapped([10, 0, 0, 1]))));
}

#[test]
fn ipv6_rule_parses_in_brackets_and_formats() {
    let cases: [(&str, Option<Transport>, Option<u16>); 5] = [
        ("[::1]", None, None),
        ("tcp:[::1]:8080", Some(Transport::Tcp), Some(8080)),
        ("udp:[2001:db8::/32]:53", Some(Transport::Udp), Some(53)),
        ("[fe80::/10]:22", None, Some(22)),
        ("tcp:[::/0]", Some(Transport::Tcp), None),
    ];
    for (entry, transport, port) in cases {
        let rule: HostRule = HostRule::parse(entry).expect(entry);
        assert!(matches!(rule.target(), HostTarget::Cidr(cidr) if !cidr.is_ipv4()), "{entry}");
        assert_eq!(rule.transport(), transport, "transport of {entry}");
        assert_eq!(rule.port().map(NonZeroU16::get), port, "port of {entry}");
        assert_eq!(rule.to_string(), entry, "{entry} should format as it parses");
    }
    // A rule for IPv4-mapped addresses is one for the IPv4 addresses that they map.
    let mapped: HostRule = HostRule::parse("tcp:[::ffff:10.0.0.1]:80").expect("valid rule");
    assert_eq!(Some(mapped), HostRule::parse("tcp:10.0.0.1:80"));
    assert_eq!(mapped.to_string(), "tcp:10.0.0.1:80");
    for entry in "::1 tcp:::1:8080 2001:db8::/32 [::1 [::1]8080 [::1]: [::1]:0 [::1]:+1 [] [host] \
                  [10.0.0.1] [::1/129] [::1]/64 [fe80::1%1] [[::1]] tcp:[::1]:80:90"
        .split_whitespace()
    {
        assert_eq!(HostRule::parse(entry), None, "{entry} should be rejected");
    }
}

#[test]
fn ipv6_destinations_follow_the_same_precedence() {
    let f = policy(HostAction::Deny, &["[2001:db8::/32]"], &["[2001:db8:bad::/48]"], false);
    assert!(f.permits(v6("2001:db8::1")));
    assert!(!f.permits(v6("2001:db8:bad::1")), "a deny rule wins over a broader allow rule");
    assert!(!f.permits(v6("2001:db9::1")), "the default action applies to the rest");
    let f = policy(HostAction::Allow, &["[2001:db8::1]"], &["[2001:db8::/32]"], false);
    assert!(!f.permits(v6("2001:db8::1")), "a narrower allow rule cannot reopen a deny rule");
    assert!(f.permits(v6("2001:db9::1")));
    // Endpoint rules name a transport and a port of IPv6 destinations too.
    let f = policy(HostAction::Deny, &["tcp:[::1]:8080"], &[], true);
    let tcp: Option<Transport> = Some(Transport::Tcp);
    assert!(f.permits_endpoint(tcp, Ipv6Addr::LOCALHOST, 8080));
    assert!(!f.permits_endpoint(tcp, Ipv6Addr::LOCALHOST, 8081));
    assert!(!f.permits_endpoint(Some(Transport::Udp), Ipv6Addr::LOCALHOST, 8080));
    assert!(!f.permits_endpoint(None, Ipv6Addr::LOCALHOST, 8080));
    assert!(!f.permits_endpoint(tcp, LOOPBACK, 8080), "127.0.0.1 is another address");
    // The DNS exception covers IPv6 destinations as well.
    assert!(f.permits_endpoint(Some(Transport::Udp), v6("2001:db8::53"), 53));
}

#[test]
fn ipv4_and_ipv6_rules_coexist() {
    let allow: [&str; 2] = ["10.0.0.0/8", "[2001:db8::/32]"];
    let f = policy(HostAction::Deny, &allow, &["10.0.0.1", "[2001:db8::1]"], false);
    assert!(f.permits([10, 0, 0, 2]) && f.permits(v6("2001:db8::2")));
    assert!(!f.permits([10, 0, 0, 1]) && !f.permits(v6("2001:db8::1")));
    assert!(!f.permits([11, 0, 0, 1]) && !f.permits(v6("2001:db9::1")));
    // A rule for every address of one family covers no address of the other.
    let f = policy(HostAction::Allow, &[], &["0.0.0.0/0"], false);
    assert!(!f.permits([8, 8, 8, 8]) && f.permits(v6("2001:db8::1")));
    let f = policy(HostAction::Allow, &[], &["[::/0]"], false);
    assert!(f.permits([8, 8, 8, 8]) && !f.permits(v6("2001:db8::1")));
}

#[test]
fn ipv4_mapped_destinations_match_ipv4_rules() {
    let tcp: Option<Transport> = Some(Transport::Tcp);
    let blocklist = policy(HostAction::Allow, &[], &["10.0.0.0/8", "tcp:127.0.0.1:8080"], false);
    assert!(!blocklist.permits(mapped([10, 0, 0, 1])));
    assert!(!blocklist.permits_endpoint(tcp, mapped(LOOPBACK), 8080));
    assert!(blocklist.permits_endpoint(tcp, mapped(LOOPBACK), 8081));
    let allowlist = policy(HostAction::Deny, &["tcp:127.0.0.1:8080"], &[], false);
    assert!(allowlist.permits_endpoint(tcp, mapped(LOOPBACK), 8080));
    assert!(!allowlist.permits_endpoint(tcp, mapped([127, 0, 0, 2]), 8080));
    // IPv6 rules cover no IPv4-mapped destination, which is an IPv4 one.
    assert!(policy(HostAction::Allow, &[], &["[::/0]"], false).permits(mapped([8, 8, 8, 8])));
    assert!(!policy(HostAction::Deny, &["[::/0]"], &[], false).permits(mapped([8, 8, 8, 8])));
    // A rule for IPv4-mapped addresses covers the IPv4 ones as well.
    let f = policy(HostAction::Allow, &[], &["[::ffff:10.0.0.0/104]"], false);
    assert!(!f.permits([10, 0, 0, 1]) && !f.permits(mapped([10, 0, 0, 1])));
}

#[test]
fn local_host_rules_cover_ipv6_local_addresses() {
    let tcp: Option<Transport> = Some(Transport::Tcp);
    let interfaces: InterfaceLookup<'_> = &dual_stack_interface;
    let blocklist = policy(HostAction::Allow, &[], &["tcp:host:8080"], false);
    let local: [IpAddr; 4] = [
        Ipv6Addr::LOCALHOST.into(),
        INTERFACE6.into(),
        LINK_LOCAL6.into(),
        mapped(INTERFACE).into(),
    ];
    for addr in local {
        assert!(!permits_with(&blocklist, interfaces, tcp, addr, 8080), "{addr}:8080");
    }
    assert!(permits_with(&blocklist, interfaces, tcp, NEIGHBOR6, 8080));
    assert!(permits_with(&blocklist, interfaces, tcp, INTERFACE6, 8081));
    let allowlist = policy(HostAction::Deny, &["tcp:host:8080"], &[], false);
    assert!(permits_with(&allowlist, interfaces, tcp, Ipv6Addr::LOCALHOST, 8080));
    assert!(permits_with(&allowlist, interfaces, tcp, INTERFACE6, 8080));
    assert!(!permits_with(&allowlist, interfaces, tcp, NEIGHBOR6, 8080));
    // A link-local address of an interface may be one of a host of another link, whose scope the
    // check does not get: a deny rule covers it, but an allow rule does not.
    assert!(!permits_with(&allowlist, interfaces, tcp, LINK_LOCAL6, 8080));
    // Without the list of interfaces, a deny rule fails closed, and an allow rule permits only the
    // loopback addresses, which need no list.
    assert!(!permits_with(&blocklist, &no_interfaces, tcp, NEIGHBOR6, 8080));
    assert!(!permits_with(&blocklist, &no_interfaces, tcp, Ipv6Addr::LOCALHOST, 8080));
    assert!(!permits_with(&allowlist, &no_interfaces, tcp, INTERFACE6, 8080));
    assert!(permits_with(&allowlist, &no_interfaces, tcp, Ipv6Addr::LOCALHOST, 8080));
    // A single-address deny rule for an IPv6 address of the local host gets a startup warning.
    let deny: [&str; 4] = [
        "[::1]",
        "tcp:[2001:db8::10]:22",
        "[2001:db8::11]",
        "[2001:db8::/64]",
    ];
    let f = policy(HostAction::Allow, &[], &deny, false);
    let rules: Vec<String> = f
        .local_address_deny_rules_with(interfaces)
        .iter()
        .map(HostRule::to_string)
        .collect();
    assert_eq!(rules, ["[::1]", "tcp:[2001:db8::10]:22"]);
}

/// Tests that this host lists its IPv6 loopback address, if it has one, which a rule for the local
/// host covers, and no IPv6 documentation address (RFC 3849), unless it has one.
#[test]
fn local_host_rule_covers_the_ipv6_loopback_address_of_this_host() {
    if ::std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("skipping the test: the host has no IPv6 loopback address");
        return;
    }
    let addresses: Vec<IpAddr> = interface_addresses().expect("the host should list its addresses");
    assert!(addresses.contains(&IpAddr::V6(Ipv6Addr::LOCALHOST)), "{addresses:?}");
    let listing = || Some(addresses.clone());
    let f = policy(HostAction::Allow, &[], &["udp:host:5353"], false);
    let documentation: IpAddr = IpAddr::V6(v6("2001:db8::1"));
    if !addresses.contains(&documentation) {
        assert!(permits_with(&f, &listing, Some(Transport::Udp), documentation, 5353));
    }
}
