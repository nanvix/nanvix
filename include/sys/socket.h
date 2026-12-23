/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_SYS_SOCKET_H
#define _NANVIX_SYS_SOCKET_H

/**
 * @file sys/socket.h
 * @brief Main sockets header.
 *
 * Declares the socket address structures, the address-family and socket-type
 * constants, and the core socket interfaces. The constants and layouts mirror the
 * Rust definitions in the sysapi crate (sys_socket.rs).
 */

#include <sys/types.h>
#include <sys/uio.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Constants
 *==================================================================================================*/

#define AF_UNSPEC 0 /**< Unspecified address family. */
#define AF_UNIX 1 /**< UNIX domain sockets. */
#define AF_INET 2 /**< Internet domain sockets (IPv4). */
#define AF_INET6 10 /**< Internet domain sockets (IPv6). */
#define AF_LOCAL AF_UNIX /**< Synonym for AF_UNIX. */
#define PF_UNSPEC AF_UNSPEC /**< Unspecified protocol family. */
#define PF_UNIX AF_UNIX /**< UNIX domain protocol family. */
#define PF_LOCAL AF_LOCAL /**< Synonym for PF_UNIX. */
#define PF_INET AF_INET /**< Internet protocol family (IPv4). */
#define PF_INET6 AF_INET6 /**< Internet protocol family (IPv6). */
#define SOCK_STREAM 1 /**< Sequenced, reliable, connection-mode byte streams. */
#define SOCK_DGRAM 2 /**< Connectionless, unreliable datagrams. */
#define SOCK_RAW 3 /**< Raw protocol interface. */
#define SOCK_RDM 4 /**< Reliably-delivered messages. */
#define SOCK_SEQPACKET 5 /**< Sequenced, reliable, connection-mode records. */
#define SOCK_CLOEXEC 0x10000000 /**< Set FD_CLOEXEC on the new socket descriptor. */
#define SOCK_NONBLOCK 0x20000000 /**< Set O_NONBLOCK on the new socket. */
#define SOCK_CLOFORK 0x40000000 /**< Set FD_CLOFORK on the new socket descriptor. */
#define SOL_SOCKET 0xffff /**< Options at the socket level. */
#define SO_REUSEADDR 0x0004 /**< Reuse of local addresses is supported. */
#define SO_KEEPALIVE 0x0008 /**< Connections are kept alive. */
#define SO_BROADCAST 0x0020 /**< Broadcast messages are supported. */
#define SO_LINGER 0x0080 /**< Socket lingers on close. */
#define SO_SNDBUF 0x1001 /**< Send buffer size. */
#define SO_RCVBUF 0x1002 /**< Receive buffer size. */
#define SO_SNDTIMEO 0x1005 /**< Send timeout. */
#define SO_RCVTIMEO 0x1006 /**< Receive timeout. */
#define SO_ERROR 0x1007 /**< Socket error status. */
#define SO_TYPE 0x1008 /**< Socket type. */
#define SHUT_RD 0 /**< Disable further receives. */
#define SHUT_WR 1 /**< Disable further sends. */
#define MSG_OOB 0x0001 /**< Out-of-band data. */
#define MSG_PEEK 0x0002 /**< Leave received data in queue. */
#define MSG_DONTROUTE 0x0004 /**< Send without using routing tables. */
#define MSG_TRUNC 0x0020 /**< Normal data truncated. */
#define MSG_DONTWAIT 0x0040 /**< Nonblocking I/O. */
#define MSG_WAITALL 0x0100 /**< Wait for full request or error. */
#define MSG_NOSIGNAL 0x4000 /**< Do not generate SIGPIPE. */
#define SHUT_RDWR 2 /**< Disable further sends and receives. */
#define SOMAXCONN 128 /**< Maximum listen backlog. */
#define _SS_MAXSIZE 128 /**< Size of sockaddr_storage. */
#define _SS_ALIGNSIZE 8 /**< Size of the alignment field of sockaddr_storage. */
#define _SS_PAD1SIZE 6 /**< Size of the padding before the alignment field of sockaddr_storage. */
#define _SS_PAD2SIZE 112 /**< Size of the padding after the alignment field of sockaddr_storage. */

/*==================================================================================================
 * Types
 *==================================================================================================*/

/** @brief Socket address family type. */
typedef unsigned char sa_family_t;

/** @brief Socket address length type. */
typedef unsigned int socklen_t;

/** @brief Generic socket address. */
struct sockaddr {
    unsigned char sa_len;    /**< Total length.   */
    sa_family_t sa_family;   /**< Address family. */
    char sa_data[14];        /**< Address data.   */
};

/** @brief Socket address storage, large enough and aligned for any address family. */
struct sockaddr_storage {
    unsigned char ss_len;         /**< Total length.         */
    sa_family_t ss_family;        /**< Address family.       */
    char __ss_pad1[_SS_PAD1SIZE]; /**< Padding.              */
    int64_t __ss_align;           /**< Forces the alignment. */
    char __ss_pad2[_SS_PAD2SIZE]; /**< Padding.              */
};

/** @brief Linger option for SO_LINGER. */
struct linger {
    int l_onoff;  /**< Whether linger is enabled. */
    int l_linger; /**< Linger time, in seconds.   */
};

/** @brief Message header for scatter/gather I/O with sendmsg() and recvmsg(). */
struct msghdr {
    void *msg_name;           /**< Optional address.             */
    socklen_t msg_namelen;    /**< Size of the address.          */
    struct iovec *msg_iov;    /**< Scatter/gather array.         */
    int msg_iovlen;           /**< Number of elements in msg_iov. */
    void *msg_control;        /**< Ancillary data.               */
    socklen_t msg_controllen; /**< Ancillary data buffer length. */
    int msg_flags;            /**< Flags on the received message. */
};

/*==================================================================================================
 * Sockets
 *==================================================================================================*/

extern int socket(int domain, int typ, int protocol);
extern int socketpair(int domain, int typ, int protocol, int *socket_fds);
extern int bind(int sockfd, const struct sockaddr *sockaddr, socklen_t len);
extern int listen(int sockfd, int backlog);
extern int accept(int sockfd, struct sockaddr *sockaddr, socklen_t *len);
extern int accept4(int sockfd, struct sockaddr *sockaddr, socklen_t *len, int flags);
extern int connect(int sockfd, const struct sockaddr *sockaddr, socklen_t len);
extern int getsockname(int sockfd, struct sockaddr *sockaddr, socklen_t *len);
extern int getpeername(int sockfd, struct sockaddr *sockaddr, socklen_t *len);
extern ssize_t send(int sockfd, const void *buf, size_t len, int flags);
extern ssize_t recv(int sockfd, void *buf, size_t len, int flags);
extern ssize_t sendto(int sockfd, const void *buf, size_t len, int flags, const struct sockaddr *sockaddr, socklen_t addrlen);
extern ssize_t recvfrom(int sockfd, void *buf, size_t len, int flags, struct sockaddr *sockaddr, socklen_t *addrlen);
extern ssize_t sendmsg(int sockfd, const struct msghdr *msg, int flags);
extern ssize_t recvmsg(int sockfd, struct msghdr *msg, int flags);
extern int setsockopt(int sockfd, int level, int optname, const void *optval, socklen_t optlen);
extern int getsockopt(int sockfd, int level, int optname, void *optval, socklen_t *optlen);
extern int shutdown(int sockfd, int how);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_SYS_SOCKET_H */
