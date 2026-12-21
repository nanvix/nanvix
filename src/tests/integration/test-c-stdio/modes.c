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
#include <stddef.h>
#include <stdio.h>
#include <string.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch files of the tests.
#define MODES_FILE "stdio-c-modes-a.tmp"
#define MODES_OTHER_FILE "stdio-c-modes-b.tmp"

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the descriptor flags of the descriptor of @p stream.
static int stream_fd_flags(FILE *stream)
{
    const int flags = fcntl(fileno(stream), F_GETFD);
    assert(flags >= 0);
    return (flags);
}

// Tests that fopen() honors 'e' anywhere after the first mode character, together with 'b' and '+'.
static void test_fopen_cloexec(void)
{
    static const struct {
        const char *mode;
        int fd_flags;
    } cases[] = {
        {"w", 0},
        {"we", FD_CLOEXEC},
        {"r", 0},
        {"re", FD_CLOEXEC},
        {"rbe", FD_CLOEXEC},
        {"reb", FD_CLOEXEC},
        {"r+e", FD_CLOEXEC},
        {"re+", FD_CLOEXEC},
        {"rbe+", FD_CLOEXEC},
        {"ae", FD_CLOEXEC},
        {"a+be", FD_CLOEXEC},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        FILE *stream = fopen(MODES_FILE, cases[i].mode);
        assert(stream != NULL);
        assert(stream_fd_flags(stream) == cases[i].fd_flags);
        assert(fclose(stream) == 0);
    }

    // A '+' after 'b' and 'e' opens the stream for update.
    FILE *stream = fopen(MODES_FILE, "rbe+");
    assert(stream != NULL);
    assert(fputs("update", stream) >= 0);
    assert(fflush(stream) == 0);
    assert(fclose(stream) == 0);
    assert(remove(MODES_FILE) == 0);
}

// Tests that fopen() honors 'x' with 'w' and 'a': it creates a file that does not exist, and fails
// with EEXIST on a file that exists, which it leaves untouched.
static void test_fopen_exclusive(void)
{
    FILE *stream = fopen(MODES_FILE, "wx");
    assert(stream != NULL);
    assert(fputs("data", stream) >= 0);
    assert(fclose(stream) == 0);

    const char *modes[] = {"wx", "wbx", "w+x", "wxe", "ax", "a+bx"};
    for (size_t i = 0; i < sizeof(modes) / sizeof(modes[0]); i++) {
        errno = 0;
        assert(fopen(MODES_FILE, modes[i]) == NULL);
        assert(errno == EEXIST);
    }
    char buffer[8] = {0};
    stream = fopen(MODES_FILE, "r");
    assert(stream != NULL);
    assert(fgets(buffer, sizeof(buffer), stream) == buffer);
    assert(strcmp(buffer, "data") == 0);
    assert(fclose(stream) == 0);

    assert(remove(MODES_FILE) == 0);
    stream = fopen(MODES_FILE, "axe");
    assert(stream != NULL);
    assert(stream_fd_flags(stream) == FD_CLOEXEC);
    assert(fclose(stream) == 0);
    assert(remove(MODES_FILE) == 0);
}

// Tests that freopen() honors 'e' and 'x' as fopen() does.
static void test_freopen_modes(void)
{
    // The descriptor of the reopened stream has FD_CLOEXEC if, and only if, the mode has 'e'.
    FILE *stream = fopen(MODES_FILE, "w");
    assert(stream != NULL);
    assert(freopen(MODES_OTHER_FILE, "we", stream) == stream);
    assert(stream_fd_flags(stream) == FD_CLOEXEC);
    assert(freopen(MODES_FILE, "r", stream) == stream);
    assert(stream_fd_flags(stream) == 0);

    // With no pathname, 'e' sets FD_CLOEXEC on the descriptor of the stream.
    assert(freopen(NULL, "re", stream) == stream);
    assert(stream_fd_flags(stream) == FD_CLOEXEC);
    assert(fclose(stream) == 0);

    // A failed freopen() closes the original stream, and so its descriptor.
    stream = fopen("/dev/null", "r");
    assert(stream != NULL);
    const int fd = fileno(stream);
    errno = 0;
    assert(freopen(MODES_OTHER_FILE, "wx", stream) == NULL);
    assert(errno == EEXIST);
    errno = 0;
    assert(fcntl(fd, F_GETFD) == -1);
    assert(errno == EBADF);

    assert(remove(MODES_OTHER_FILE) == 0);
    assert(remove(MODES_FILE) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests the 'e' and 'x' mode characters of fopen() and freopen().
void test_open_modes(void)
{
    test_fopen_cloexec();
    test_fopen_exclusive();
    test_freopen_modes();
}
