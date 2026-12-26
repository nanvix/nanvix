/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <arpa/inet.h>
#include <assert.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the number of entries in an addrinfo linked list.
static size_t ai_count(const struct addrinfo *list)
{
    size_t count = 0;
    for (const struct addrinfo *node = list; node != NULL; node = node->ai_next) {
        count++;
    }
    return count;
}

// Asserts that an addrinfo node carries an IPv4 socket address with the expected network-order
// address and (host-order) port.
static void check_ipv4(const struct addrinfo *ai, in_addr_t expect_net_addr, uint16_t expect_port)
{
    assert(ai->ai_family == AF_INET);
    assert(ai->ai_addr != NULL);
    assert(ai->ai_addrlen == sizeof(struct sockaddr_in));

    const struct sockaddr_in *sin = (const struct sockaddr_in *)(const void *)ai->ai_addr;
    assert(sin->sin_family == AF_INET);
    assert(sin->sin_addr.s_addr == expect_net_addr);
    assert(sin->sin_port == htons(expect_port));
}

// IPv6 loopback address (::1).
static const uint8_t LOOPBACK6[16] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1};

// IPv6 wildcard address (::).
static const uint8_t WILDCARD6[16] = {0};

// Asserts that an addrinfo node carries a complete IPv6 socket address with the expected address,
// scope identifier, and (host-order) port.
static void check_ipv6(const struct addrinfo *ai,
                       const uint8_t expect_addr[16],
                       uint32_t expect_scope_id,
                       uint16_t expect_port)
{
    assert(ai->ai_family == AF_INET6);
    assert(ai->ai_addr != NULL);
    assert(ai->ai_addrlen == sizeof(struct sockaddr_in6));

    const struct sockaddr_in6 *sin6 = (const struct sockaddr_in6 *)(const void *)ai->ai_addr;
    assert(sin6->sin6_len == sizeof(*sin6));
    assert(sin6->sin6_family == AF_INET6);
    assert(sin6->sin6_port == htons(expect_port));
    assert(sin6->sin6_flowinfo == 0);
    assert(memcmp(sin6->sin6_addr.s6_addr, expect_addr, 16) == 0);
    assert(sin6->sin6_scope_id == expect_scope_id);
}

// Returns the result of getaddrinfo() for `node`, `service`, the family `family`, the socket type
// `socktype`, and the flags `flags`, which must succeed.
static struct addrinfo *lookup(
    const char *node, const char *service, int family, int socktype, int flags)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = family;
    hints.ai_socktype = socktype;
    hints.ai_flags = flags;

    struct addrinfo *res = NULL;
    assert(getaddrinfo(node, service, &hints, &res) == 0);
    assert(res != NULL);
    return res;
}

// Returns the error of getaddrinfo() for `node`, the family `family`, and the flags `flags`, which
// must fail and leave the result list empty.
static int lookup_error(const char *node, int family, int flags)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = family;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = flags;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo(node, "80", &hints, &res);
    assert(ret != 0);
    assert(res == NULL);
    return ret;
}

//==================================================================================================
// getaddrinfo(): numeric host resolution (#458)
//==================================================================================================

// Tests that a numeric host with a pinned stream socket type yields a single TCP entry.
static void test_numeric_host_stream(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "8080", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);

    // A pinned socket type produces exactly one entry.
    assert(ai_count(res) == 1);
    assert(res->ai_next == NULL);
    assert(res->ai_socktype == SOCK_STREAM);
    assert(res->ai_protocol == IPPROTO_TCP);
    check_ipv4(res, htonl(0x7f000001), 8080);

    freeaddrinfo(res);
}

// Tests that a numeric host with a pinned datagram socket type yields a single UDP entry.
static void test_numeric_host_dgram(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_DGRAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("192.168.1.1", "53", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);

    assert(ai_count(res) == 1);
    assert(res->ai_socktype == SOCK_DGRAM);
    assert(res->ai_protocol == IPPROTO_UDP);
    check_ipv4(res, inet_addr("192.168.1.1"), 53);

    freeaddrinfo(res);
}

// Tests that an unspecified socket type produces one stream and one datagram entry, in that order.
static void test_unspecified_socktype(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("10.0.0.1", "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    assert(ai_count(res) == 2);

    const struct addrinfo *first = res;
    const struct addrinfo *second = res->ai_next;
    assert(first->ai_socktype == SOCK_STREAM);
    assert(first->ai_protocol == IPPROTO_TCP);
    assert(second->ai_socktype == SOCK_DGRAM);
    assert(second->ai_protocol == IPPROTO_UDP);
    assert(second->ai_next == NULL);

    check_ipv4(first, inet_addr("10.0.0.1"), 80);
    check_ipv4(second, inet_addr("10.0.0.1"), 80);

    freeaddrinfo(res);
}

// Tests that null hints behave like an unconstrained IPv4 lookup.
static void test_null_hints(void)
{
    struct addrinfo *res = NULL;
    int ret = getaddrinfo("8.8.8.8", "443", NULL, &res);
    assert(ret == 0);
    assert(res != NULL);

    // Every entry must describe the same IPv4 endpoint.
    for (const struct addrinfo *node = res; node != NULL; node = node->ai_next) {
        check_ipv4(node, inet_addr("8.8.8.8"), 443);
    }

    freeaddrinfo(res);
}

// Tests that AI_NUMERICHOST accepts a numeric host.
static void test_numeric_host_flag(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_NUMERICHOST;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    check_ipv4(res, htonl(0x7f000001), 80);

    freeaddrinfo(res);
}

// Tests that a protocol hint alone selects the matching socket type.
static void test_protocol_selects_socktype(void)
{
    struct addrinfo hints;
    struct addrinfo *res;

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_protocol = IPPROTO_TCP;
    res = NULL;
    assert(getaddrinfo("127.0.0.1", "80", &hints, &res) == 0);
    assert(ai_count(res) == 1);
    assert(res->ai_socktype == SOCK_STREAM);
    assert(res->ai_protocol == IPPROTO_TCP);
    freeaddrinfo(res);

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_protocol = IPPROTO_UDP;
    res = NULL;
    assert(getaddrinfo("127.0.0.1", "80", &hints, &res) == 0);
    assert(ai_count(res) == 1);
    assert(res->ai_socktype == SOCK_DGRAM);
    assert(res->ai_protocol == IPPROTO_UDP);
    freeaddrinfo(res);
}

// Tests that contradictory protocol and socket-type hints are rejected.
static void test_protocol_rejects_incompatible_socktype(void)
{
    struct addrinfo hints;
    struct addrinfo *res;

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_UDP;
    res = NULL;
    assert(getaddrinfo("127.0.0.1", "80", &hints, &res) == EAI_SOCKTYPE);
    assert(res == NULL);

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_DGRAM;
    hints.ai_protocol = IPPROTO_TCP;
    res = NULL;
    assert(getaddrinfo("127.0.0.1", "80", &hints, &res) == EAI_SOCKTYPE);
    assert(res == NULL);
}

// Tests that an unspecified socket type cannot be inferred from an unsupported protocol.
static void test_protocol_rejects_unknown_socktype(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_protocol = IPPROTO_RAW;

    struct addrinfo *res = NULL;
    assert(getaddrinfo("127.0.0.1", "80", &hints, &res) == EAI_SERVICE);
    assert(res == NULL);
}

// Tests that a raw socket type is accepted and passed through with the requested protocol.
static void test_raw_socktype(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_RAW;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "0", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    assert(ai_count(res) == 1);
    assert(res->ai_socktype == SOCK_RAW);

    freeaddrinfo(res);
}

//==================================================================================================
// getaddrinfo(): passive and loopback defaults
//==================================================================================================

// Tests that a null host with AI_PASSIVE resolves to the wildcard address.
static void test_passive_wildcard(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_PASSIVE;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo(NULL, "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    check_ipv4(res, htonl(INADDR_ANY), 80);

    freeaddrinfo(res);
}

// Tests that a null host without AI_PASSIVE resolves to the loopback address.
static void test_null_host_loopback(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo(NULL, "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 80);

    freeaddrinfo(res);
}

//==================================================================================================
// getaddrinfo(): service handling
//==================================================================================================

// Tests that a null service resolves to port zero.
static void test_service_null(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", NULL, &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 0);

    freeaddrinfo(res);
}

// Tests that the boundary numeric ports are accepted.
static void test_service_port_bounds(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    assert(getaddrinfo("127.0.0.1", "0", &hints, &res) == 0);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 0);
    freeaddrinfo(res);

    res = NULL;
    assert(getaddrinfo("127.0.0.1", "65535", &hints, &res) == 0);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 65535);
    freeaddrinfo(res);
}

//==================================================================================================
// getaddrinfo(): canonical name
//==================================================================================================

// Tests that AI_CANONNAME reports the numeric host string.
static void test_canonname_numeric(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_CANONNAME;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "127.0.0.1") == 0);

    freeaddrinfo(res);
}

// Tests that AI_CANONNAME attaches the canonical name to the first entry only.
static void test_canonname_first_only(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_flags = AI_CANONNAME;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
    assert(ret == 0);
    assert(res != NULL);
    assert(ai_count(res) == 2);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "127.0.0.1") == 0);
    assert(res->ai_next->ai_canonname == NULL);

    freeaddrinfo(res);
}

// Tests that AI_CANONNAME reports the synthesized address string for a null host.
static void test_canonname_null_host(void)
{
    struct addrinfo hints;
    struct addrinfo *res;

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_CANONNAME | AI_PASSIVE;
    res = NULL;
    assert(getaddrinfo(NULL, "80", &hints, &res) == 0);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "0.0.0.0") == 0);
    freeaddrinfo(res);

    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_CANONNAME;
    res = NULL;
    assert(getaddrinfo(NULL, "80", &hints, &res) == 0);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "127.0.0.1") == 0);
    freeaddrinfo(res);
}

//==================================================================================================
// getaddrinfo(): error handling
//==================================================================================================

// Tests that supplying neither a host nor a service fails with EAI_NONAME.
static void test_both_null(void)
{
    struct addrinfo *res = NULL;
    int ret = getaddrinfo(NULL, NULL, NULL, &res);
    assert(ret == EAI_NONAME);
}

// Tests that a non-numeric host fails with EAI_NONAME, as no resolver is available.
static void test_nonnumeric_host(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("example.com", "80", &hints, &res);
    assert(ret == EAI_NONAME);
    // On error the result list must be left empty.
    assert(res == NULL);

    // AI_NUMERICHOST rejects a non-numeric host the same way.
    hints.ai_flags = AI_NUMERICHOST;
    ret = getaddrinfo("example.com", "80", &hints, &res);
    assert(ret == EAI_NONAME);
}

// Tests that a named service is not resolvable without a services database.
static void test_named_service(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;

    // Without AI_NUMERICSERV a named service is reported as unavailable.
    assert(getaddrinfo("127.0.0.1", "http", &hints, &res) == EAI_SERVICE);

    // With AI_NUMERICSERV a non-numeric service is reported as an unresolvable name.
    hints.ai_flags = AI_NUMERICSERV;
    assert(getaddrinfo("127.0.0.1", "http", &hints, &res) == EAI_NONAME);
}

// Tests that out-of-range and malformed numeric services are rejected.
static void test_service_out_of_range(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    assert(getaddrinfo("127.0.0.1", "65536", &hints, &res) == EAI_SERVICE);
    assert(getaddrinfo("127.0.0.1", "99999", &hints, &res) == EAI_SERVICE);
    assert(getaddrinfo("127.0.0.1", "80x", &hints, &res) == EAI_SERVICE);
    assert(getaddrinfo("127.0.0.1", "-1", &hints, &res) == EAI_SERVICE);
}

// Tests that unknown flags fail with EAI_BADFLAGS.
static void test_bad_flags(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = 0x8000; // Not a recognized AI_* flag.

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
    assert(ret == EAI_BADFLAGS);
}

// Tests that an unsupported address family fails with EAI_FAMILY.
static void test_unsupported_family(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNIX; // Only IPv4 and IPv6 are supported.
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("::1", "80", &hints, &res);
    assert(ret == EAI_FAMILY);
}

// Tests that an unsupported socket type fails with EAI_SOCKTYPE.
static void test_unsupported_socktype(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = 999; // Not a recognized SOCK_* type.

    struct addrinfo *res = NULL;
    int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
    assert(ret == EAI_SOCKTYPE);
}

//==================================================================================================
// getaddrinfo(): IPv6
//==================================================================================================

// Tests that a numeric IPv6 host resolves with AF_INET6 and AF_UNSPEC, but not with AF_INET.
static void test_numeric_ipv6_host(void)
{
    struct addrinfo *res = lookup("::1", "8080", AF_INET6, SOCK_STREAM, AI_NUMERICHOST);
    assert(ai_count(res) == 1);
    assert(res->ai_socktype == SOCK_STREAM);
    assert(res->ai_protocol == IPPROTO_TCP);
    check_ipv6(res, LOOPBACK6, 0, 8080);
    freeaddrinfo(res);

    // An unspecified family takes the family of the address, with one entry per socket type.
    const uint8_t documentation[16] = {0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1};
    res = lookup("2001:db8::1", "53", AF_UNSPEC, 0, 0);
    assert(ai_count(res) == 2);
    assert(res->ai_socktype == SOCK_STREAM);
    assert(res->ai_next->ai_socktype == SOCK_DGRAM);
    check_ipv6(res, documentation, 0, 53);
    check_ipv6(res->ai_next, documentation, 0, 53);
    freeaddrinfo(res);

    assert(lookup_error("::1", AF_INET, 0) == EAI_NONAME);
    assert(lookup_error("::1::2", AF_INET6, 0) == EAI_NONAME);
}

// Tests that a numeric IPv6 host takes the decimal identifier of its scope, and that a scope that
// is not one, such as the name of an interface, which no resolver translates, is rejected.
static void test_ipv6_scope(void)
{
    const uint8_t link_local[16] = {0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1};
    struct addrinfo *res = lookup("fe80::1%2", "80", AF_INET6, SOCK_STREAM, 0);
    check_ipv6(res, link_local, 2, 80);
    freeaddrinfo(res);
    res = lookup("fe80::1%4294967295", "80", AF_UNSPEC, SOCK_STREAM, 0);
    check_ipv6(res, link_local, 4294967295u, 80);
    freeaddrinfo(res);

    const char *const invalid[] = {"fe80::1%", "fe80::1%eth0", "fe80::1%4294967296", "%1"};
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        assert(lookup_error(invalid[i], AF_INET6, 0) == EAI_NONAME);
    }
}

// Tests that a numeric IPv4 host resolves with AF_INET6 only with AI_V4MAPPED, to its IPv4-mapped
// address, which AI_V4MAPPED does not produce with another family.
static void test_ipv4_mapped(void)
{
    assert(lookup_error("127.0.0.1", AF_INET6, 0) == EAI_NONAME);

    const uint8_t mapped[16] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1};
    struct addrinfo *res = lookup("127.0.0.1", "80", AF_INET6, SOCK_STREAM, AI_V4MAPPED);
    assert(ai_count(res) == 1);
    check_ipv6(res, mapped, 0, 80);
    freeaddrinfo(res);
    res = lookup("127.0.0.1", "80", AF_INET6, SOCK_STREAM, AI_V4MAPPED | AI_ALL);
    assert(ai_count(res) == 1);
    check_ipv6(res, mapped, 0, 80);
    freeaddrinfo(res);

    res = lookup("127.0.0.1", "80", AF_UNSPEC, SOCK_STREAM, AI_V4MAPPED);
    assert(ai_count(res) == 1);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 80);
    freeaddrinfo(res);
}

// Tests that a null host resolves to the loopback address, or to the wildcard address with
// AI_PASSIVE, of IPv6 with AF_INET6, and of both families with AF_UNSPEC, IPv4 first, each with
// one entry per socket type.
static void test_null_host_ipv6(void)
{
    struct addrinfo *res = lookup(NULL, "80", AF_INET6, SOCK_STREAM, 0);
    assert(ai_count(res) == 1);
    check_ipv6(res, LOOPBACK6, 0, 80);
    freeaddrinfo(res);
    res = lookup(NULL, "80", AF_INET6, SOCK_STREAM, AI_PASSIVE);
    assert(ai_count(res) == 1);
    check_ipv6(res, WILDCARD6, 0, 80);
    freeaddrinfo(res);

    res = lookup(NULL, "80", AF_UNSPEC, SOCK_STREAM, AI_CANONNAME);
    assert(ai_count(res) == 2);
    check_ipv4(res, htonl(INADDR_LOOPBACK), 80);
    check_ipv6(res->ai_next, LOOPBACK6, 0, 80);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "127.0.0.1") == 0);
    assert(res->ai_next->ai_canonname == NULL);
    freeaddrinfo(res);

    res = lookup(NULL, "80", AF_UNSPEC, 0, AI_PASSIVE);
    assert(ai_count(res) == 4);
    const struct addrinfo *node = res;
    const int socktypes[] = {SOCK_STREAM, SOCK_DGRAM, SOCK_STREAM, SOCK_DGRAM};
    for (size_t i = 0; i < 4; i++, node = node->ai_next) {
        assert(node->ai_socktype == socktypes[i]);
        if (i < 2) {
            check_ipv4(node, htonl(INADDR_ANY), 80);
        } else {
            check_ipv6(node, WILDCARD6, 0, 80);
        }
    }
    freeaddrinfo(res);

    res = lookup(NULL, "80", AF_INET6, SOCK_STREAM, AI_CANONNAME);
    assert(res->ai_canonname != NULL);
    assert(strcmp(res->ai_canonname, "::1") == 0);
    freeaddrinfo(res);
}

//==================================================================================================
// getnameinfo()
//==================================================================================================

// Returns an IPv6 socket address with the address `text`, the scope identifier `scope_id`, and the
// (host-order) port `port`.
static struct sockaddr_in6 ipv6_address(const char *text, uint32_t scope_id, uint16_t port)
{
    struct sockaddr_in6 sin6;
    memset(&sin6, 0, sizeof(sin6));
    sin6.sin6_len = sizeof(sin6);
    sin6.sin6_family = AF_INET6;
    sin6.sin6_port = htons(port);
    sin6.sin6_scope_id = scope_id;
    assert(inet_pton(AF_INET6, text, &sin6.sin6_addr) == 1);
    return sin6;
}

// Asserts that getnameinfo() converts the socket address `sa` of `salen` bytes to the host
// `expect_host` and the service `expect_serv`, with the flags `flags`.
static void check_name(const struct sockaddr *sa,
                       socklen_t salen,
                       int flags,
                       const char *expect_host,
                       const char *expect_serv)
{
    char host[NI_MAXHOST];
    char serv[NI_MAXSERV];
    memset(host, 'x', sizeof(host));
    memset(serv, 'x', sizeof(serv));
    assert(getnameinfo(sa, salen, host, sizeof(host), serv, sizeof(serv), flags) == 0);
    assert(strcmp(host, expect_host) == 0);
    assert(strcmp(serv, expect_serv) == 0);
}

// Tests that getnameinfo() returns the numeric host and service of IPv4 and IPv6 addresses, with
// the scope of an IPv6 address, and the host or the service alone.
static void test_getnameinfo_numeric(void)
{
    struct sockaddr_in sin;
    memset(&sin, 0, sizeof(sin));
    sin.sin_len = sizeof(sin);
    sin.sin_family = AF_INET;
    sin.sin_port = htons(8080);
    sin.sin_addr.s_addr = inet_addr("192.168.1.1");
    check_name((const struct sockaddr *)&sin, sizeof(sin), 0, "192.168.1.1", "8080");
    struct sockaddr_storage storage;
    memset(&storage, 0, sizeof(storage));
    memcpy(&storage, &sin, sizeof(sin));
    check_name((const struct sockaddr *)&storage,
               sizeof(storage),
               NI_NUMERICHOST | NI_NUMERICSERV | NI_DGRAM | NI_NOFQDN,
               "192.168.1.1",
               "8080");

    const struct {
        const char *text;
        uint32_t scope_id;
        const char *host;
    } cases[] = {
        {"2001:db8::1", 0, "2001:db8::1"},
        {"::1", 0, "::1"},
        {"fe80::1", 3, "fe80::1%3"},
        {"::ffff:10.0.0.1", 0, "::ffff:10.0.0.1"},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        struct sockaddr_in6 sin6 = ipv6_address(cases[i].text, cases[i].scope_id, 53);
        check_name((const struct sockaddr *)&sin6, sizeof(sin6), 0, cases[i].host, "53");
    }

    // The host or the service alone is returned, and the other buffer is left unchanged.
    struct sockaddr_in6 sin6 = ipv6_address("::1", 0, 65535);
    const struct sockaddr *sa = (const struct sockaddr *)&sin6;
    char host[NI_MAXHOST];
    char serv[NI_MAXSERV] = "unchanged";
    assert(getnameinfo(sa, sizeof(sin6), host, sizeof(host), NULL, 0, 0) == 0);
    assert(strcmp(host, "::1") == 0);
    strcpy(host, "unchanged");
    assert(getnameinfo(sa, sizeof(sin6), host, 0, serv, sizeof(serv), 0) == 0);
    assert(strcmp(host, "unchanged") == 0);
    assert(strcmp(serv, "65535") == 0);
}

// Tests that getnameinfo() fails with EAI_BADFLAGS on an unknown flag, with EAI_NONAME without
// buffers or when a name is required, with EAI_FAMILY on an address of another family or one too
// short for its family, and with EAI_OVERFLOW on a buffer too small for its result.
static void test_getnameinfo_errors(void)
{
    struct sockaddr_in6 sin6 = ipv6_address("2001:db8::1", 0, 8080);
    const struct sockaddr *sa = (const struct sockaddr *)&sin6;
    char host[NI_MAXHOST];
    char serv[NI_MAXSERV];

    assert(getnameinfo(sa, sizeof(sin6), host, sizeof(host), serv, sizeof(serv), 0x8000) ==
           EAI_BADFLAGS);
    assert(getnameinfo(sa, sizeof(sin6), NULL, 0, NULL, 0, 0) == EAI_NONAME);
    assert(getnameinfo(sa, sizeof(sin6), host, sizeof(host), NULL, 0, NI_NAMEREQD) == EAI_NONAME);
    assert(getnameinfo(NULL, sizeof(sin6), host, sizeof(host), NULL, 0, 0) == EAI_FAMILY);
    assert(getnameinfo(sa, sizeof(sin6) - 1, host, sizeof(host), NULL, 0, 0) == EAI_FAMILY);
    struct sockaddr_in sin;
    memset(&sin, 0, sizeof(sin));
    sin.sin_family = AF_INET;
    const struct sockaddr *sa4 = (const struct sockaddr *)&sin;
    assert(getnameinfo(sa4, sizeof(sin) - 1, host, sizeof(host), NULL, 0, 0) == EAI_FAMILY);
    sin6.sin6_family = AF_UNIX;
    assert(getnameinfo(sa, sizeof(sin6), host, sizeof(host), NULL, 0, 0) == EAI_FAMILY);
    sin6.sin6_family = AF_INET6;

    // The result must fit in its buffer with its null byte.
    const socklen_t host_len = sizeof("2001:db8::1");
    assert(getnameinfo(sa, sizeof(sin6), host, host_len - 1, NULL, 0, 0) == EAI_OVERFLOW);
    assert(getnameinfo(sa, sizeof(sin6), host, host_len, NULL, 0, 0) == 0);
    assert(strcmp(host, "2001:db8::1") == 0);
    assert(getnameinfo(sa, sizeof(sin6), NULL, 0, serv, sizeof("8080") - 1, 0) == EAI_OVERFLOW);
    assert(getnameinfo(sa, sizeof(sin6), NULL, 0, serv, sizeof("8080"), 0) == 0);
    assert(strcmp(serv, "8080") == 0);
}

// Tests that getnameinfo() converts back the addresses that getaddrinfo() resolves numeric hosts
// to.
static void test_numeric_round_trip(void)
{
    const char *const hosts[] = {
        "127.0.0.1", "::1", "2001:db8::abcd", "fe80::1%7", "::ffff:192.0.2.1"};
    for (size_t i = 0; i < sizeof(hosts) / sizeof(hosts[0]); i++) {
        struct addrinfo *res = lookup(hosts[i], "443", AF_UNSPEC, SOCK_STREAM, AI_NUMERICHOST);
        check_name(res->ai_addr, res->ai_addrlen, NI_NUMERICHOST | NI_NUMERICSERV, hosts[i], "443");
        freeaddrinfo(res);
    }
}

//==================================================================================================
// freeaddrinfo()  (#457)
//==================================================================================================

// Tests that freeaddrinfo() releases a multi-entry list without error and tolerates a null list.
static void test_freeaddrinfo(void)
{
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_flags = AI_CANONNAME; // Force a canonical-name allocation on the first entry.

    // Repeatedly allocate and free a multi-entry list; a leak or double-free would surface as an
    // allocation failure or a crash across iterations.
    for (int i = 0; i < 64; i++) {
        struct addrinfo *res = NULL;
        int ret = getaddrinfo("127.0.0.1", "80", &hints, &res);
        assert(ret == 0);
        assert(res != NULL);
        assert(ai_count(res) == 2);
        freeaddrinfo(res);
    }

    // Freeing a null list is a well-defined no-op.
    freeaddrinfo(NULL);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests the POSIX network database calls exposed by <netdb.h>.
 *
 * @param argc Number of command-line arguments (unused).
 * @param argv List of command-line arguments (unused).
 *
 * @returns Always returns zero. If a test fails, the program will abort.
 */
int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    test_numeric_host_stream();
    test_numeric_host_dgram();
    test_unspecified_socktype();
    test_null_hints();
    test_numeric_host_flag();
    test_protocol_selects_socktype();
    test_protocol_rejects_incompatible_socktype();
    test_protocol_rejects_unknown_socktype();
    test_raw_socktype();
    test_passive_wildcard();
    test_null_host_loopback();
    test_service_null();
    test_service_port_bounds();
    test_canonname_numeric();
    test_canonname_first_only();
    test_canonname_null_host();
    test_both_null();
    test_nonnumeric_host();
    test_named_service();
    test_service_out_of_range();
    test_bad_flags();
    test_unsupported_family();
    test_unsupported_socktype();
    test_numeric_ipv6_host();
    test_ipv6_scope();
    test_ipv4_mapped();
    test_null_host_ipv6();
    test_getnameinfo_numeric();
    test_getnameinfo_errors();
    test_numeric_round_trip();
    test_freeaddrinfo();

    // Write magic string to signal that the test passed.
    {
        const char *magic_string = "ok";
        write(STDOUT_FILENO, magic_string, 2);
    }

    return (0);
}
