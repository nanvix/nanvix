/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests named terminal devices independently of the standard descriptor slots.
void test_terminal_devices(void)
{
    fprintf(stderr, "testing terminal open flags ... ");
    int dev = open("/dev/", O_RDONLY | O_DIRECTORY);
    assert(dev >= 0);
    const int modes[] = {O_RDONLY, O_WRONLY, O_RDWR, O_WRONLY | O_CREAT | O_TRUNC};
    for (unsigned int i = 0; i < sizeof(modes) / sizeof(modes[0]); i++) {
        errno = 0;
        assert(open("/dev/console/", modes[i], 0) == -1);
        assert(errno == ENOTDIR);
        errno = 0;
        assert(openat(dev, "console/", modes[i], 0) == -1);
        assert(errno == ENOTDIR);
    }
    assert(close(dev) == 0);

    int saved[3] = {dup(STDIN_FILENO), dup(STDOUT_FILENO), dup(STDERR_FILENO)};
    assert(saved[0] >= 0);
    assert(saved[1] >= 0);
    assert(saved[2] >= 0);

    int redirected = open("terminal-redirection.tmp", O_CREAT | O_RDWR, 0600);
    assert(redirected >= 0);
    assert(dup2(redirected, STDIN_FILENO) == STDIN_FILENO);
    assert(dup2(redirected, STDOUT_FILENO) == STDOUT_FILENO);
    assert(dup2(redirected, STDERR_FILENO) == STDERR_FILENO);

    int tty = open("/dev/tty", O_RDWR);
    int console = open("/dev/console", O_WRONLY | O_CREAT | O_TRUNC, 0);
    assert(tty >= 0);
    assert(console >= 0);
    assert(isatty(tty) == 1);
    assert(isatty(console) == 1);

    struct termios attrs;
    assert(tcgetattr(tty, &attrs) == 0);

    struct pollfd output = {
        .fd = console,
        .events = POLLOUT,
        .revents = 0,
    };
    assert(poll(&output, 1, 0) == 1);
    assert(output.revents & POLLOUT);
    assert(write(console, ".", 1) == 1);

    assert(dup2(saved[0], STDIN_FILENO) == STDIN_FILENO);
    assert(dup2(saved[1], STDOUT_FILENO) == STDOUT_FILENO);
    assert(dup2(saved[2], STDERR_FILENO) == STDERR_FILENO);
    assert(close(saved[0]) == 0);
    assert(close(saved[1]) == 0);
    assert(close(saved[2]) == 0);
    assert(close(redirected) == 0);
    assert(unlink("terminal-redirection.tmp") == 0);

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        assert(setsid() >= 0);
        errno = 0;
        assert(open("/dev/tty", O_RDONLY) == -1);
        assert(errno == ENXIO);
        errno = 0;
        assert(tcgetpgrp(tty) == -1);
        assert(errno == ENOTTY);
        errno = 0;
        assert(tcsetpgrp(tty, getpgrp()) == -1);
        assert(errno == ENOTTY);
        int detached_console = open("/dev/console", O_RDWR | O_NOCTTY | O_TTY_INIT | O_NONBLOCK);
        assert(detached_console >= 0);
        struct winsize size;
        assert(tcgetattr(detached_console, &attrs) == 0);
        assert(ioctl(detached_console, TIOCGWINSZ, &size) == 0);
        assert(size.ws_row > 0 && size.ws_col > 0);
        assert(fcntl(detached_console, F_GETFL) & O_NONBLOCK);
        assert(tcgetpgrp(detached_console) == -1);
        assert(errno == ENOTTY);
        assert(open("/dev/tty", O_RDONLY | O_TTY_INIT) == -1);
        assert(errno == ENXIO);
        assert(close(detached_console) == 0);
        _exit(0);
    }

    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == 0);
    assert(close(tty) == 0);
    assert(close(console) == 0);
    fprintf(stderr, "passed\n");
}
