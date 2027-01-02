/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _NANVIX_PTY_H
#define _NANVIX_PTY_H

/**
 * @file pty.h
 * @brief Pseudo-terminal utilities.
 *
 * Declares `openpty()`, which allocates a pseudo-terminal pair through
 * `/dev/ptmx` and opens both of its ends. A slave is never a controlling
 * terminal, so `forkpty()` and `login_tty()` are not provided.
 */

#include <termios.h>
#include <sys/ioctl.h>

#ifdef __cplusplus
extern "C" {
#endif

/*==================================================================================================
 * Functions
 *==================================================================================================*/

extern int openpty(int *amaster, int *aslave, char *name, const struct termios *termp, const struct winsize *winp);

#ifdef __cplusplus
}
#endif

#endif /* _NANVIX_PTY_H */
