/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef COMMON_H_
#define COMMON_H_

#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>

// Creates a pair of connected sockets.
extern void new_socket_pair(int domain, int type, int protocol, int sockfds[2]);

// Tests if we succeed to create a socket.
extern void test_create_socket(int domain, int type, int protocol);

// Tests if we succeed to bind a socket.
extern void test_bind_socket(int domain,
                             int type,
                             int protocol,
                             const struct sockaddr *addr,
                             socklen_t addrlen);

// Tests if we succeed to create a listening socket.
extern void test_listen_socket(int domain,
                               int type,
                               int protocol,
                               const struct sockaddr *addr,
                               socklen_t addrlen);

// Tests if we succeed to get the name of a bound socket.
extern void test_getsockname_bound_socket(int domain,
                                          int type,
                                          int protocol,
                                          const struct sockaddr *addr,
                                          socklen_t addrlen);

// Tests if we succeed to get the name of a listening socket.
extern void test_getsockname_listening_socket(int domain,
                                              int type,
                                              int protocol,
                                              const struct sockaddr *addr,
                                              socklen_t addrlen);

// Tests if we succeed to get the name of a socket.
extern void test_get_sockname(int domain,
                              int type,
                              int protocol,
                              const struct sockaddr *sockaddr,
                              socklen_t addrlen);

// Tests host pathname sockets, with cleanup through the guest filesystem.
extern void test_unix_pathname_sockets(const char sun_path[], const char unlink_path[]);

// Tests unnamed Unix socket pairs without requiring hostfs.
extern void test_unix_socket_pairs(void);
extern void test_inet_sockets(in_port_t sin_port, struct in_addr sin_addr);

// Tests IPv6 sockets over the IPv6 loopback address, unless the host has none.
extern void test_inet6_sockets(void);

// Tests the default of IPV6_V6ONLY, and how dual-stack and IPv6-only sockets meet IPv4 peers.
extern void test_ipv6_dual_stack(struct in_addr sin_addr);

// Tests poll() routing through hostfsd, networkd, VFSD, and all three services together.
extern void test_poll_services(struct in_addr sin_addr);

// Tests fstat() on sockets.
extern void test_socket_stat(void);

// Tests socket creation flags in socket(), socketpair(), and accept4().
extern void test_socket_flags(struct in_addr sin_addr);

// Tests /dev/stdin when standard input is redirected to a socket.
extern void test_socket_stdio_alias(struct in_addr sin_addr);

// Tests getsockopt() and setsockopt().
extern void test_socket_options(struct in_addr sin_addr);

// Tests the descriptors of sockets: their duplication and descriptor flags, read(), write(), and
// lseek() on them, and asynchronous I/O on them.
extern void test_socket_descriptors(struct in_addr sin_addr);

#endif
