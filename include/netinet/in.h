/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_NETINET_IN_H
#define _NANVIX_NETINET_IN_H

/**
 * @file netinet/in.h
 * @brief Internet address family.
 *
 * Declares the IPv4 and IPv6 address types and structures, the IPv6 wildcard and loopback
 * addresses, the IPv6 address-test macros, and the IP protocol constants.
 * The types and layouts mirror the Rust definitions in the sysapi crate
 * (netinet_in.rs).
 */

#include <sys/socket.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Constants
 *==================================================================================================*/

#define IPPROTO_IP 0 /**< Internet protocol. */
#define IPPROTO_ICMP 1 /**< Control message protocol. */
#define IPPROTO_TCP 6 /**< Transmission control protocol. */
#define IPPROTO_UDP 17 /**< User datagram protocol. */
#define IPPROTO_IPV6 41 /**< Internet protocol version 6. */
#define IPPROTO_RAW 255 /**< Raw IP packets protocol. */
#define IPV6_V6ONLY 27 /**< Restricts an IPv6 socket to IPv6 communications. */
#define INADDR_ANY ((in_addr_t)0x00000000) /**< Address to accept any incoming messages. */
#define INADDR_LOOPBACK ((in_addr_t)0x7f000001) /**< Loopback address (127.0.0.1). */
#define INADDR_BROADCAST ((in_addr_t)0xffffffff) /**< Address to send to all hosts. */
#define INADDR_NONE ((in_addr_t)0xffffffff) /**< Invalid address. */

#define INET_ADDRSTRLEN 16 /**< Max length of an IPv4 address string. */
#define INET6_ADDRSTRLEN 46 /**< Max length of an IPv6 address string. */

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Internet address (IPv4). */
typedef uint32_t in_addr_t;

/** @brief Internet port. */
typedef uint16_t in_port_t;

/** @brief Internet address structure. */
struct in_addr {
    in_addr_t s_addr; /**< IPv4 address. */
};

/** @brief Internet socket address (IPv4). */
struct sockaddr_in {
    unsigned char sin_len;   /**< Total length.   */
    sa_family_t sin_family;  /**< Address family. */
    in_port_t sin_port;      /**< Port number.    */
    struct in_addr sin_addr; /**< IPv4 address.   */
    unsigned char sin_zero[8]; /**< Padding.      */
};

/** @brief IPv6 address. */
struct in6_addr {
    union {
        uint8_t __u6_addr8[16];
        uint16_t __u6_addr16[8];
        uint32_t __u6_addr32[4];
    } __in6_union;
};
#define s6_addr __in6_union.__u6_addr8
#define s6_addr16 __in6_union.__u6_addr16
#define s6_addr32 __in6_union.__u6_addr32

/** @brief Internet socket address (IPv6). */
struct sockaddr_in6 {
    unsigned char sin6_len;     /**< Total length.        */
    sa_family_t sin6_family;    /**< Address family.      */
    in_port_t sin6_port;        /**< Port number.         */
    uint32_t sin6_flowinfo;     /**< Traffic class/flow.  */
    struct in6_addr sin6_addr;  /**< IPv6 address.        */
    uint32_t sin6_scope_id;     /**< Scope ID.            */
};

#define IN6ADDR_ANY_INIT                                                                           \
    {                                                                                              \
        {                                                                                          \
            {                                                                                      \
                0                                                                                  \
            }                                                                                      \
        }                                                                                          \
    }
#define IN6ADDR_LOOPBACK_INIT                                                                      \
    {                                                                                              \
        {                                                                                          \
            {                                                                                      \
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1                                     \
            }                                                                                      \
        }                                                                                          \
    }

/** @brief IPv6 wildcard address (::). */
extern const struct in6_addr in6addr_any;

/** @brief IPv6 loopback address (::1). */
extern const struct in6_addr in6addr_loopback;

/** @brief Tests whether the IPv6 address at `a` is the wildcard address (::). */
#define IN6_IS_ADDR_UNSPECIFIED(a)                                                                 \
    ((a)->s6_addr32[0] == 0 && (a)->s6_addr32[1] == 0 && (a)->s6_addr32[2] == 0 &&                 \
     (a)->s6_addr32[3] == 0)

/** @brief Tests whether the IPv6 address at `a` is the loopback address (::1). */
#define IN6_IS_ADDR_LOOPBACK(a)                                                                    \
    ((a)->s6_addr32[0] == 0 && (a)->s6_addr32[1] == 0 && (a)->s6_addr32[2] == 0 &&                 \
     (a)->s6_addr[12] == 0 && (a)->s6_addr[13] == 0 && (a)->s6_addr[14] == 0 &&                    \
     (a)->s6_addr[15] == 1)

/** @brief Tests whether the IPv6 address at `a` is an IPv4-mapped address (::ffff:a.b.c.d). */
#define IN6_IS_ADDR_V4MAPPED(a)                                                                    \
    ((a)->s6_addr32[0] == 0 && (a)->s6_addr32[1] == 0 && (a)->s6_addr[8] == 0 &&                   \
     (a)->s6_addr[9] == 0 && (a)->s6_addr[10] == 0xff && (a)->s6_addr[11] == 0xff)

/** @brief Tests whether the IPv6 address at `a` is an IPv4-compatible address (::a.b.c.d). */
#define IN6_IS_ADDR_V4COMPAT(a)                                                                    \
    ((a)->s6_addr32[0] == 0 && (a)->s6_addr32[1] == 0 && (a)->s6_addr32[2] == 0 &&                 \
     !IN6_IS_ADDR_UNSPECIFIED(a) && !IN6_IS_ADDR_LOOPBACK(a))

/** @brief Tests whether the IPv6 address at `a` is a link-local unicast address (fe80::/10). */
#define IN6_IS_ADDR_LINKLOCAL(a) ((a)->s6_addr[0] == 0xfe && ((a)->s6_addr[1] & 0xc0) == 0x80)

/** @brief Tests whether the IPv6 address at `a` is a site-local unicast address (fec0::/10). */
#define IN6_IS_ADDR_SITELOCAL(a) ((a)->s6_addr[0] == 0xfe && ((a)->s6_addr[1] & 0xc0) == 0xc0)

/** @brief Tests whether the IPv6 address at `a` is a multicast address (ff00::/8). */
#define IN6_IS_ADDR_MULTICAST(a) ((a)->s6_addr[0] == 0xff)

/** @brief Tests whether the IPv6 address at `a` is a multicast address of the scope `s`. */
#define __IN6_IS_ADDR_MC_SCOPE(a, s) (IN6_IS_ADDR_MULTICAST(a) && ((a)->s6_addr[1] & 0x0f) == (s))

/** @brief Tests whether the IPv6 address at `a` is a node-local multicast address. */
#define IN6_IS_ADDR_MC_NODELOCAL(a) __IN6_IS_ADDR_MC_SCOPE(a, 0x1)

/** @brief Tests whether the IPv6 address at `a` is a link-local multicast address. */
#define IN6_IS_ADDR_MC_LINKLOCAL(a) __IN6_IS_ADDR_MC_SCOPE(a, 0x2)

/** @brief Tests whether the IPv6 address at `a` is a site-local multicast address. */
#define IN6_IS_ADDR_MC_SITELOCAL(a) __IN6_IS_ADDR_MC_SCOPE(a, 0x5)

/** @brief Tests whether the IPv6 address at `a` is an organization-local multicast address. */
#define IN6_IS_ADDR_MC_ORGLOCAL(a) __IN6_IS_ADDR_MC_SCOPE(a, 0x8)

/** @brief Tests whether the IPv6 address at `a` is a global multicast address. */
#define IN6_IS_ADDR_MC_GLOBAL(a) __IN6_IS_ADDR_MC_SCOPE(a, 0xe)

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_NETINET_IN_H */
