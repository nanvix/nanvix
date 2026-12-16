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
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Files that the tests write through streams and read back through descriptors.
#define FIRST_FILE "stdio-buffered-a.tmp"
#define SECOND_FILE "stdio-buffered-b.tmp"

//==================================================================================================
// Global Variables
//==================================================================================================

// Stream that a child writes to from an atexit() handler.
static FILE *exit_stream;

//==================================================================================================
// Private Functions
//==================================================================================================

// Asserts that the file at `path` holds exactly `expected`, reading it through a descriptor.
static void expect_file(const char *path, const char *expected)
{
    char content[64];
    int fd = open(path, O_RDONLY);
    assert(fd >= 0);
    ssize_t length = read(fd, content, sizeof(content) - 1);
    assert((length >= 0) && (close(fd) == 0));
    content[length] = '\0';
    assert(strcmp(content, expected) == 0);
}

// Tests that a fully buffered stream keeps its output until its buffer fills up or it is flushed,
// and that fflush(NULL) flushes every stream.
static void test_full_buffering(void)
{
    FILE *first = fopen(FIRST_FILE, "w");
    FILE *second = fopen(SECOND_FILE, "w");
    assert((first != NULL) && (second != NULL));
    assert(setvbuf(first, NULL, _IOFBF, 4) == 0);
    assert((fputs("ab\n", first) >= 0) && (fputs("two", second) >= 0));
    expect_file(FIRST_FILE, "");
    expect_file(SECOND_FILE, "");
    assert(fputs("cd", first) >= 0);
    expect_file(FIRST_FILE, "ab\n");
    assert(fflush(NULL) == 0);
    expect_file(FIRST_FILE, "ab\ncd");
    expect_file(SECOND_FILE, "two");
    assert((fclose(first) == 0) && (fclose(second) == 0));
    assert(remove(SECOND_FILE) == 0);
}

// Tests that a line-buffered stream writes its output once a line ends, and an unbuffered one at
// once, and that setvbuf() rejects an unknown mode.
static void test_line_buffering(void)
{
    FILE *stream = fopen(FIRST_FILE, "w");
    assert(stream != NULL);
    assert(setvbuf(stream, NULL, _IOLBF, BUFSIZ) == 0);
    assert((setvbuf(stream, NULL, 3, BUFSIZ) != 0) && (errno == EINVAL));
    assert(fputs("ab", stream) >= 0);
    expect_file(FIRST_FILE, "");
    assert(fprintf(stream, "c\n%s", "d") == 3);
    expect_file(FIRST_FILE, "abc\n");
    assert(fclose(stream) == 0);
    expect_file(FIRST_FILE, "abc\nd");

    stream = fopen(FIRST_FILE, "w");
    assert(stream != NULL);
    setbuf(stream, NULL);
    assert(fputc('e', stream) == 'e');
    expect_file(FIRST_FILE, "e");
    assert(fclose(stream) == 0);
}

// Tests that a stream opened for reading only, and standard input, fail a write at once, rather
// than buffer it.
static void test_read_only(void)
{
    FILE *stream = fopen(FIRST_FILE, "r");
    assert(stream != NULL);
    errno = 0;
    assert((fputc('x', stream) == EOF) && ferror(stream) && (errno == EBADF));
    assert(fclose(stream) == 0);
    errno = 0;
    assert((fputc('x', stdin) == EOF) && ferror(stdin) && (errno == EBADF));
    clearerr(stdin);
}

// Tests that a stream keeps the output that a flush fails to write, for a later flush to write it,
// and that ftell() on a pipe fails without writing that output.
static void test_failed_flush(void)
{
    static char sink[4096];
    int fds[2];
    assert((pipe(fds) == 0) && (fcntl(fds[0], F_SETFL, O_NONBLOCK) == 0));
    assert(fcntl(fds[1], F_SETFL, O_NONBLOCK) == 0);
    FILE *stream = fdopen(fds[1], "w");
    assert((stream != NULL) && (fputs("kept", stream) >= 0));
    while (write(fds[1], sink, sizeof(sink)) > 0) {
    }
    assert((ftell(stream) == -1) && (errno == ESPIPE));
    clearerr(stream);
    errno = 0;
    assert((fflush(stream) == EOF) && ferror(stream) && (errno == EAGAIN));
    while (read(fds[0], sink, sizeof(sink)) > 0) {
    }
    clearerr(stream);
    assert((fflush(stream) == 0) && (read(fds[0], sink, sizeof(sink)) == 4));
    assert((memcmp(sink, "kept", 4) == 0) && (fclose(stream) == 0) && (close(fds[0]) == 0));
}

// Tests that the descriptor of an update stream follows the stream across output, input, seeks,
// and fflush().
static void test_update_stream(void)
{
    FILE *stream = fopen(FIRST_FILE, "w+");
    assert(stream != NULL);
    assert(fputs("0123456789", stream) >= 0);
    assert(ftell(stream) == 10);
    rewind(stream);
    assert(fgetc(stream) == '0');
    assert(ungetc('x', stream) == 'x');
    assert(ftell(stream) == 0);
    assert(fflush(stream) == 0);
    assert(lseek(fileno(stream), 0, SEEK_CUR) == 0);
    assert(fgetc(stream) == '0');
    assert(fseek(stream, 0, SEEK_CUR) == 0);
    assert(fputs("ab", stream) >= 0);
    expect_file(FIRST_FILE, "0123456789");
    assert(fseek(stream, 0, SEEK_CUR) == 0);
    expect_file(FIRST_FILE, "0ab3456789");
    assert(fgetc(stream) == '3');
    assert(fclose(stream) == 0);
}

// Tests that reading standard input, unlike another stream, first writes the output of
// line-buffered standard output, so that a prompt shows up before the program waits for its answer.
static void test_prompt(void)
{
    int fds[2];
    assert((pipe(fds) == 0) && (write(fds[1], "y\n", 2) == 2));
    int saved_input = dup(STDIN_FILENO);
    int saved = dup(STDOUT_FILENO);
    int output = open(FIRST_FILE, O_CREAT | O_TRUNC | O_WRONLY, 0600);
    assert((saved_input >= 0) && (saved >= 0) && (output >= 0));
    assert(dup2(fds[0], STDIN_FILENO) == STDIN_FILENO);
    assert(dup2(output, STDOUT_FILENO) == STDOUT_FILENO);
    assert(setvbuf(stdout, NULL, _IOLBF, 0) == 0);
    assert(printf("prompt? ") == 8);
    expect_file(FIRST_FILE, "");
    FILE *other = fopen(SECOND_FILE, "w+");
    assert((other != NULL) && (fgetc(other) == EOF) && (fclose(other) == 0));
    assert(remove(SECOND_FILE) == 0);
    expect_file(FIRST_FILE, "");
    assert(fgetc(stdin) == 'y');
    expect_file(FIRST_FILE, "prompt? ");

    assert(dup2(saved, STDOUT_FILENO) == STDOUT_FILENO);
    assert(dup2(saved_input, STDIN_FILENO) == STDIN_FILENO);
    assert((close(saved) == 0) && (close(saved_input) == 0) && (close(output) == 0));
    assert((close(fds[0]) == 0) && (close(fds[1]) == 0));
}

// Writes to the stream of a child from an atexit() handler.
static void write_at_exit(void)
{
    assert(fputs(" handler", exit_stream) >= 0);
}

// Terminates a child with `terminate` while its stream holds output, and checks what reached the
// file of the stream.
static void check_termination(void (*terminate)(int), const char *expected)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        exit_stream = fopen(FIRST_FILE, "w");
        assert(exit_stream != NULL);
        assert(fputs("pending", exit_stream) >= 0);
        assert(atexit(write_at_exit) == 0);
        terminate(EXIT_SUCCESS);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == EXIT_SUCCESS));
    expect_file(FIRST_FILE, expected);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests stream buffering, fflush(), and the flush of exit().
void test_buffering(void)
{
    test_full_buffering();
    test_line_buffering();
    test_read_only();
    test_failed_flush();
    test_update_stream();
    test_prompt();

    // exit() flushes the streams once the atexit() handlers ran, and _exit() and _Exit() do not.
    check_termination(exit, "pending handler");
    check_termination(_exit, "");
    check_termination(_Exit, "");
}

// Forks a child that returns from main() while a stream holds output. Returns true in the child,
// which must return from main() at once, and false in the parent, once the output was checked.
bool test_return_from_main(void)
{
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        FILE *stream = fopen(FIRST_FILE, "w");
        assert((stream != NULL) && (fputs("returned", stream) >= 0));
        return (true);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
    expect_file(FIRST_FILE, "returned");
    assert(remove(FIRST_FILE) == 0);
    return (false);
}
