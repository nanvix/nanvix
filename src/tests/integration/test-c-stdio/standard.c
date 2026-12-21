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
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch file of the tests, and the content from which standard input reads.
#define STANDARD_FILE "stdio-c-standard.tmp"
#define STANDARD_INPUT "abc"

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the standard stream on the standard descriptor @p fd.
static FILE *standard_stream(int fd)
{
    switch (fd) {
        case STDIN_FILENO:
            return (stdin);
        case STDOUT_FILENO:
            return (stdout);
        default:
            return (stderr);
    }
}

// Asserts that the file at @p path holds exactly @p expected, reading it through a descriptor.
static void expect_file(const char *path, const char *expected)
{
    char content[16];
    int fd = open(path, O_RDONLY);
    assert(fd >= 0);
    ssize_t length = read(fd, content, sizeof(content) - 1);
    assert((length >= 0) && (close(fd) == 0));
    content[length] = '\0';
    assert(strcmp(content, expected) == 0);
}

// Asserts that @p stream, the standard stream on @p fd, is closed: @p fd is closed, and every
// operation on the stream fails with EBADF, as on any closed stream.
static void expect_closed(FILE *stream, int fd)
{
    errno = 0;
    assert((fcntl(fd, F_GETFD) == -1) && (errno == EBADF));
    errno = 0;
    assert((fileno(stream) == -1) && (errno == EBADF));
    errno = 0;
    assert((fgetc(stream) == EOF) && ferror(stream) && (errno == EBADF));
    errno = 0;
    assert((fputc('x', stream) == EOF) && (errno == EBADF));
    errno = 0;
    assert((freopen(NULL, "r", stream) == NULL) && (errno == EBADF));
    errno = 0;
    assert((fclose(stream) == EOF) && (errno == EBADF));
}

// Tests that fclose() of the standard stream on @p fd flushes the stream and closes @p fd, that
// freopen() reopens the stream in its static storage, and that a failed freopen() closes it again.
// Runs in a child, whose standard descriptors are its own. Once standard error is closed, a failed
// assertion cannot report itself, but still fails the child.
static void close_standard(int fd)
{
    FILE *stream = standard_stream(fd);
    const char *mode = (fd == STDIN_FILENO) ? "r" : "w";
    int file = open(STANDARD_FILE, O_CREAT | O_TRUNC | O_WRONLY, 0600);
    assert((file >= 0) && (write(file, STANDARD_INPUT, 3) == 3) && (close(file) == 0));

    // A successful freopen() keeps the static storage of the stream and its descriptor.
    assert(freopen(STANDARD_FILE, mode, stream) == stream);
    assert(fileno(stream) == fd);

    // fclose() gives the input that the stream read ahead back to the file, or writes the pending
    // output of the stream to it, before it closes the descriptor, which a duplicate outlives.
    int probe = dup(fd);
    assert(probe >= 0);
    if (fd == STDIN_FILENO) {
        assert(fgetc(stream) == 'a');
    } else {
        assert(setvbuf(stream, NULL, _IOFBF, BUFSIZ) == 0);
        assert(fputs("xyz", stream) >= 0);
        expect_file(STANDARD_FILE, "");
    }
    assert(fclose(stream) == 0);
    if (fd == STDIN_FILENO) {
        assert(lseek(probe, 0, SEEK_CUR) == 1);
    } else {
        expect_file(STANDARD_FILE, "xyz");
    }
    assert(close(probe) == 0);
    expect_closed(stream, fd);

    // freopen() reopens the closed stream on the lowest free descriptor, which is @p fd again.
    assert(freopen(STANDARD_FILE, mode, stream) == stream);
    assert(fileno(stream) == fd);

    // A failed freopen() closes the stream and its descriptor.
    errno = 0;
    assert((freopen(STANDARD_FILE, "wx", stream) == NULL) && (errno == EEXIST));
    expect_closed(stream, fd);
}

// Runs close_standard() on the standard descriptor @p fd in a child, which then exits through
// exit(), whose flush skips the closed standard streams, and asserts that the child succeeded.
static void test_close_standard(int fd)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        close_standard(fd);
        exit(EXIT_SUCCESS);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == EXIT_SUCCESS));
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests that fclose() and freopen() close the standard streams, but keep their static storage.
void test_standard_streams(void)
{
    test_close_standard(STDIN_FILENO);
    test_close_standard(STDOUT_FILENO);
    test_close_standard(STDERR_FILENO);
    assert(remove(STANDARD_FILE) == 0);
}
