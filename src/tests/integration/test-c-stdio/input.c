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

// File that the tests read through streams.
#define INPUT_FILE "stdio-input.tmp"

// Lines of a file that spans several stream buffers, and the padding that sets their lengths.
#define LINES 600
#define LINE_PADDING "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwx"

// Size of a stream buffer that a short line spans.
#define SMALL_BUFFER 8

// Number of seconds after which a read that waits for more data is killed by `SIGALRM`.
#define PIPE_READ_TIMEOUT 10

// Lines of the file that the tests of the descriptor offset read, and its size.
#define THREE_LINES "first\nsecond\nthird\n"
#define THREE_LINES_SIZE 19

//==================================================================================================
// Global Variables
//==================================================================================================

// Content of the file that spans several stream buffers.
static char line_content[LINES * 64];

//==================================================================================================
// Private Functions
//==================================================================================================

// Replaces the content of the file at `path` with the `length` bytes at `data`, through a
// descriptor.
static void write_file(const char *path, const void *data, size_t length)
{
    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, 0600);
    assert(fd >= 0);
    assert(write(fd, data, length) == (ssize_t)length);
    assert(close(fd) == 0);
}

// Builds line `index` of the file that spans several stream buffers: lines of different lengths.
static void make_line(char *line, size_t size, int index)
{
    int length = snprintf(line, size, "line %d %.*s\n", index, index % 50, LINE_PADDING);
    assert((length > 0) && ((size_t)length < size));
}

// Writes the file that spans several stream buffers, and returns its size.
static size_t write_lines(void)
{
    size_t size = 0;
    for (int i = 0; i < LINES; i++) {
        make_line(line_content + size, sizeof(line_content) - size, i);
        size += strlen(line_content + size);
    }
    assert(size > 2 * BUFSIZ);
    write_file(INPUT_FILE, line_content, size);
    return (size);
}

// Waits for the child `pid`, and asserts that it exited successfully.
static void wait_for(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == EXIT_SUCCESS));
}

// Tests that fgets(), getline(), and getc() read a file that spans several stream buffers.
static void test_line_reads(void)
{
    size_t size = write_lines();
    char expected[64];
    char line[64];

    FILE *stream = fopen(INPUT_FILE, "r");
    assert(stream != NULL);
    for (int i = 0; i < LINES; i++) {
        make_line(expected, sizeof(expected), i);
        assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, expected) == 0));
    }
    assert((fgets(line, sizeof(line), stream) == NULL) && feof(stream) && !ferror(stream));

    rewind(stream);
    char *dynamic = NULL;
    size_t capacity = 0;
    for (int i = 0; i < LINES; i++) {
        make_line(expected, sizeof(expected), i);
        ssize_t length = getline(&dynamic, &capacity, stream);
        assert((length == (ssize_t)strlen(expected)) && (strcmp(dynamic, expected) == 0));
    }
    assert((getline(&dynamic, &capacity, stream) == -1) && feof(stream));
    free(dynamic);

    rewind(stream);
    size_t count = 0;
    int c;
    while ((c = getc(stream)) != EOF) {
        assert((count < size) && (c == (unsigned char)line_content[count]));
        count++;
    }
    assert((count == size) && feof(stream) && !ferror(stream));
    assert(fclose(stream) == 0);
}

// Tests that reads span refills of a buffer that is smaller than a line, and that ungetc() works
// at the end of a buffer.
static void test_refills(void)
{
    write_file(INPUT_FILE, "0123456789abcdef\nlast", 21);
    FILE *stream = fopen(INPUT_FILE, "r");
    static char buffer[SMALL_BUFFER];
    assert((stream != NULL) && (setvbuf(stream, buffer, _IOFBF, SMALL_BUFFER) == 0));
    char line[32];
    assert(fgets(line, sizeof(line), stream) == line);
    assert((strcmp(line, "0123456789abcdef\n") == 0) && (ftell(stream) == 17));
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "last") == 0));
    assert(feof(stream));

    // Push a byte back once the buffer runs out, and read past it into the next refill.
    rewind(stream);
    for (int i = 0; i < SMALL_BUFFER; i++) {
        assert(fgetc(stream) == '0' + i);
    }
    assert(ungetc('7', stream) == '7');
    assert(ftell(stream) == SMALL_BUFFER - 1);
    assert((fgetc(stream) == '7') && (fgetc(stream) == '8'));
    assert(ftell(stream) == SMALL_BUFFER + 1);
    assert(fclose(stream) == 0);
}

// Tests that ftell(), fseek(), and rewind() account for the input that a stream read ahead and for
// a pushed-back byte.
static void test_positioning(void)
{
    write_file(INPUT_FILE, "0123456789abcdefghij", 20);
    FILE *stream = fopen(INPUT_FILE, "r");
    assert(stream != NULL);
    assert(fgetc(stream) == '0');
    assert((ftell(stream) == 1) && (lseek(fileno(stream), 0, SEEK_CUR) == 20));
    assert((ungetc('0', stream) == '0') && (ftell(stream) == 0));
    assert((fgetc(stream) == '0') && (fgetc(stream) == '1') && (ftello(stream) == 2));
    assert((fseek(stream, 3, SEEK_CUR) == 0) && (fgetc(stream) == '5'));
    assert((fseeko(stream, -2, SEEK_CUR) == 0) && (fgetc(stream) == '4'));
    // A seek discards a pushed-back byte.
    assert((ungetc('x', stream) == 'x') && (ftell(stream) == 4));
    assert((fseek(stream, 0, SEEK_CUR) == 0) && (fgetc(stream) == '4'));
    assert((fseek(stream, -3, SEEK_END) == 0) && (fgetc(stream) == 'h'));
    rewind(stream);
    assert((fgetc(stream) == '0') && (ftell(stream) == 1));
    assert(fclose(stream) == 0);
}

// Tests that the output to an update stream lands at the position of the stream, after input read
// ahead and before more input, with or without a seek in between.
static void test_update_stream(void)
{
    char content[16];
    write_file(INPUT_FILE, "0123456789", 10);
    FILE *stream = fopen(INPUT_FILE, "r+");
    assert(stream != NULL);
    assert(fgetc(stream) == '0');
    assert((fputs("ab", stream) >= 0) && (ftell(stream) == 3));
    assert(fgetc(stream) == '3');
    assert((fseek(stream, 0, SEEK_CUR) == 0) && (fputs("cd", stream) >= 0));
    assert((fseek(stream, 0, SEEK_CUR) == 0) && (fgetc(stream) == '6'));
    assert(fclose(stream) == 0);

    int fd = open(INPUT_FILE, O_RDONLY);
    assert((fd >= 0) && (read(fd, content, sizeof(content)) == 10) && (close(fd) == 0));
    assert(memcmp(content, "0ab3cd6789", 10) == 0);
}

// Tests that fflush() and fclose() give back the input that a stream read ahead, by moving the
// offset of its descriptor, which another descriptor shares, back to the position of the stream.
static void test_give_back(void)
{
    char line[16];
    write_file(INPUT_FILE, THREE_LINES, THREE_LINES_SIZE);
    FILE *stream = fopen(INPUT_FILE, "r");
    assert(stream != NULL);
    int fd = dup(fileno(stream));
    assert(fd >= 0);
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "first\n") == 0));
    assert((lseek(fd, 0, SEEK_CUR) == THREE_LINES_SIZE) && (ftell(stream) == 6));
    assert((fflush(stream) == 0) && (lseek(fd, 0, SEEK_CUR) == 6));
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "second\n") == 0));
    assert(lseek(fd, 0, SEEK_CUR) == THREE_LINES_SIZE);
    assert(fclose(stream) == 0);
    assert((read(fd, line, sizeof(line)) == 6) && (memcmp(line, "third\n", 6) == 0));
    assert(close(fd) == 0);
}

// Tests that fread() reads a request at least as large as the buffer straight into the memory of
// the caller, after the input that the stream read ahead, without reading ahead.
static void test_large_reads(void)
{
    static unsigned char data[3 * BUFSIZ + 100];
    static unsigned char copy[sizeof(data) + 1];
    for (size_t i = 0; i < sizeof(data); i++) {
        data[i] = (unsigned char)(i % 251);
    }
    write_file(INPUT_FILE, data, sizeof(data));
    FILE *stream = fopen(INPUT_FILE, "r");
    assert(stream != NULL);
    int fd = fileno(stream);
    assert((fread(copy, 1, 10, stream) == 10) && (lseek(fd, 0, SEEK_CUR) == BUFSIZ));
    assert(fread(copy + 10, 1, 2 * BUFSIZ, stream) == 2 * BUFSIZ);
    assert((lseek(fd, 0, SEEK_CUR) == 2 * BUFSIZ + 10) && (ftell(stream) == 2 * BUFSIZ + 10));
    size_t rest = sizeof(data) - (2 * BUFSIZ + 10);
    assert(fread(copy + 2 * BUFSIZ + 10, 1, rest + 1, stream) == rest);
    assert(feof(stream) && !ferror(stream));
    assert(memcmp(copy, data, sizeof(data)) == 0);
    assert(fclose(stream) == 0);
}

// Tests that a stream on a pipe returns the input that is available rather than wait to fill its
// buffer, and keeps the input that it read ahead, which a pipe cannot take back.
static void test_pipe(void)
{
    int fds[2];
    char line[8];
    assert(pipe(fds) == 0);
    FILE *stream = fdopen(fds[0], "r");
    assert(stream != NULL);

    // The writer stays open, so a read that waits for more data is killed, and the test fails
    // instead of hanging.
    alarm(PIPE_READ_TIMEOUT);
    assert((write(fds[1], "a", 1) == 1) && (fgetc(stream) == 'a'));
    assert(write(fds[1], "bc\nde", 5) == 5);
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "bc\n") == 0));
    assert(fflush(stream) == 0);
    assert(setvbuf(stream, NULL, _IONBF, 0) != 0);
    errno = 0;
    assert((ftell(stream) == -1) && (errno == ESPIPE));
    clearerr(stream);
    errno = 0;
    assert((fseek(stream, 0, SEEK_CUR) == -1) && (errno == ESPIPE));
    clearerr(stream);
    assert((fgetc(stream) == 'd') && (fgetc(stream) == 'e'));
    assert(write(fds[1], "fg", 2) == 2);
    assert((fread(line, 1, 2, stream) == 2) && (memcmp(line, "fg", 2) == 0));
    alarm(0);

    assert(close(fds[1]) == 0);
    assert((fgetc(stream) == EOF) && feof(stream));
    assert(fclose(stream) == 0);
}

// Tests that a child of fork() reads its own copy of the input that a stream read ahead, and that
// the child gives back the rest of its copy when it calls exit(), as on glibc, but not _exit().
static void test_fork(void)
{
    char line[16];
    write_file(INPUT_FILE, THREE_LINES, THREE_LINES_SIZE);
    FILE *stream = fopen(INPUT_FILE, "r");
    assert(stream != NULL);
    int fd = fileno(stream);

    // Unread input across fork(): a child that calls _exit() leaves the offset of the descriptor,
    // which it shares with its parent, alone.
    assert(fgets(line, sizeof(line), stream) == line);
    assert(lseek(fd, 0, SEEK_CUR) == THREE_LINES_SIZE);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "second\n") == 0));
        _exit(EXIT_SUCCESS);
    }
    wait_for(pid);
    assert(lseek(fd, 0, SEEK_CUR) == THREE_LINES_SIZE);
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "second\n") == 0));

    // A child that calls exit() gives back the input that it did not read.
    rewind(stream);
    assert(fgets(line, sizeof(line), stream) == line);
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "second\n") == 0));
        exit(EXIT_SUCCESS);
    }
    wait_for(pid);
    assert(lseek(fd, 0, SEEK_CUR) == 13);

    // A parent that gives back its input before fork() reads what the child did not.
    rewind(stream);
    assert((fgets(line, sizeof(line), stream) == line) && (fflush(stream) == 0));
    pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "second\n") == 0));
        exit(EXIT_SUCCESS);
    }
    wait_for(pid);
    assert((fgets(line, sizeof(line), stream) == line) && (strcmp(line, "third\n") == 0));
    assert(fgets(line, sizeof(line), stream) == NULL);
    assert(fclose(stream) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests the read-ahead of stream input.
void test_input(void)
{
    test_line_reads();
    test_refills();
    test_positioning();
    test_update_stream();
    test_give_back();
    test_large_reads();
    test_pipe();
    test_fork();
    assert(remove(INPUT_FILE) == 0);
}
