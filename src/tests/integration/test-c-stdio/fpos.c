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
#include <string.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// File whose stream positions the tests save and restore.
#define FPOS_FILE "stdio-fpos.tmp"

// Content of that file, which is shorter than a default stream buffer, and its size.
#define DIGITS "0123456789abcdefghij"
#define DIGITS_SIZE 20

// Size of a stream buffer that the content of the file spans.
#define SMALL_BUFFER 8

//==================================================================================================
// Private Functions
//==================================================================================================

// Replaces the content of the file with `DIGITS`, through a descriptor.
static void write_digits(void)
{
    int fd = open(FPOS_FILE, O_CREAT | O_TRUNC | O_WRONLY, 0600);
    assert(fd >= 0);
    assert(write(fd, DIGITS, DIGITS_SIZE) == DIGITS_SIZE);
    assert(close(fd) == 0);
}

// Asserts that the file holds exactly `expected`, reading it through a descriptor.
static void expect_file(const char *expected)
{
    char content[DIGITS_SIZE + 1];
    int fd = open(FPOS_FILE, O_RDONLY);
    assert(fd >= 0);
    ssize_t length = read(fd, content, sizeof(content) - 1);
    assert((length >= 0) && (close(fd) == 0));
    content[length] = '\0';
    assert(strcmp(content, expected) == 0);
}

// Tests that fsetpos() restores the position that fgetpos() saved around reads, which does not
// count the input that the stream read ahead.
static void test_reads(void)
{
    fpos_t pos;
    write_digits();
    FILE *stream = fopen(FPOS_FILE, "r");
    assert(stream != NULL);
    int fd = fileno(stream);

    // The stream reads the whole file ahead.
    assert((fgetc(stream) == '0') && (fgetc(stream) == '1') && (fgetc(stream) == '2'));
    assert((fgetpos(stream, &pos) == 0) && (lseek(fd, 0, SEEK_CUR) == DIGITS_SIZE));
    assert((fgetc(stream) == '3') && (fgetc(stream) == '4'));

    // Restoring the position discards the input read ahead, and moves the descriptor there.
    assert((fsetpos(stream, &pos) == 0) && (lseek(fd, 0, SEEK_CUR) == 3));
    assert((ftello(stream) == 3) && (fgetc(stream) == '3'));

    // A copy of the position restores it too.
    fpos_t copy = pos;
    assert((fsetpos(stream, &copy) == 0) && (fgetc(stream) == '3'));
    assert(fclose(stream) == 0);
}

// Tests that a position that fgetpos() saved before a stream refilled its buffer survives the
// refill.
static void test_refills(void)
{
    static char buffer[SMALL_BUFFER];
    const int saved = SMALL_BUFFER / 2;
    fpos_t pos;
    write_digits();
    FILE *stream = fopen(FPOS_FILE, "r");
    assert((stream != NULL) && (setvbuf(stream, buffer, _IOFBF, SMALL_BUFFER) == 0));

    // Save the position in the middle of the first refill, and read into the second one.
    for (int i = 0; i < saved; i++) {
        assert(fgetc(stream) == DIGITS[i]);
    }
    assert(fgetpos(stream, &pos) == 0);
    for (int i = saved; i <= SMALL_BUFFER; i++) {
        assert(fgetc(stream) == DIGITS[i]);
    }
    assert(lseek(fileno(stream), 0, SEEK_CUR) == 2 * SMALL_BUFFER);
    assert((fsetpos(stream, &pos) == 0) && (fgetc(stream) == DIGITS[saved]));
    assert(ftello(stream) == saved + 1);
    assert(fclose(stream) == 0);
}

// Tests that fsetpos() restores the position that fgetpos() saved around writes, after it writes
// the pending output of the stream, and that the next output and input happen there.
static void test_writes(void)
{
    fpos_t pos;
    FILE *stream = fopen(FPOS_FILE, "w+");
    assert(stream != NULL);
    assert((fputs("01234", stream) >= 0) && (fgetpos(stream, &pos) == 0));
    assert(fputs("56789", stream) >= 0);
    assert(fsetpos(stream, &pos) == 0);
    expect_file("0123456789");
    assert((fputs("ab", stream) >= 0) && (fflush(stream) == 0));
    expect_file("01234ab789");
    assert((fsetpos(stream, &pos) == 0) && (fgetc(stream) == 'a') && (fgetc(stream) == 'b'));
    assert(fclose(stream) == 0);
}

// Tests that a pushed-back byte does not count as read in the position that fgetpos() saves, and
// that fsetpos() discards it.
static void test_ungetc(void)
{
    fpos_t pos;
    write_digits();
    FILE *stream = fopen(FPOS_FILE, "r");
    assert(stream != NULL);
    assert((fgetc(stream) == '0') && (fgetc(stream) == '1'));

    // Push back a byte that differs from the one that the stream read.
    assert((ungetc('x', stream) == 'x') && (fgetpos(stream, &pos) == 0));
    assert((fgetc(stream) == 'x') && (fgetc(stream) == '2'));
    assert((fsetpos(stream, &pos) == 0) && (ftello(stream) == 1) && (fgetc(stream) == '1'));

    // A byte pushed back after the position was saved is discarded too.
    assert((fgetpos(stream, &pos) == 0) && (ungetc('y', stream) == 'y'));
    assert((fsetpos(stream, &pos) == 0) && (fgetc(stream) == '2'));

    // A byte pushed back at the start of the file would make the position negative.
    rewind(stream);
    assert(ungetc('z', stream) == 'z');
    errno = 0;
    assert((fgetpos(stream, &pos) == -1) && (errno == EINVAL));
    assert(fclose(stream) == 0);
}

// Tests that fgetpos() saves the position at the end of a file, and that fsetpos() clears the
// end-of-file indicator.
static void test_end_of_file(void)
{
    char content[DIGITS_SIZE + 1];
    fpos_t start;
    fpos_t end;
    write_digits();
    FILE *stream = fopen(FPOS_FILE, "r");
    assert((stream != NULL) && (fgetpos(stream, &start) == 0));
    assert((fread(content, 1, sizeof(content), stream) == DIGITS_SIZE) && feof(stream));
    assert((fgetpos(stream, &end) == 0) && feof(stream));

    assert((fsetpos(stream, &start) == 0) && !feof(stream) && (fgetc(stream) == '0'));
    assert((fsetpos(stream, &end) == 0) && !feof(stream) && (ftello(stream) == DIGITS_SIZE));
    assert((fgetc(stream) == EOF) && feof(stream) && !ferror(stream));
    assert(fclose(stream) == 0);
}

// Tests that fgetpos() fails with ESPIPE on a pipe, and does not write the pending output of a
// stream there, which could block.
static void test_pipe(void)
{
    int fds[2];
    fpos_t pos;
    char byte;
    assert(pipe(fds) == 0);
    FILE *reader = fdopen(fds[0], "r");
    FILE *writer = fdopen(fds[1], "w");
    assert((reader != NULL) && (writer != NULL));

    errno = 0;
    assert((fgetpos(reader, &pos) == -1) && (errno == ESPIPE));
    assert(fputc('a', writer) == 'a');
    errno = 0;
    assert((fgetpos(writer, &pos) == -1) && (errno == ESPIPE));

    // The writer still holds its pending output: a read that does not wait finds the pipe empty.
    int flags = fcntl(fds[0], F_GETFL);
    assert((flags != -1) && (fcntl(fds[0], F_SETFL, flags | O_NONBLOCK) == 0));
    errno = 0;
    assert((read(fds[0], &byte, 1) == -1) && (errno == EAGAIN));
    assert(fcntl(fds[0], F_SETFL, flags) == 0);

    // Closing the writer writes the pending output, which the reader then reads.
    assert(fclose(writer) == 0);
    clearerr(reader);
    assert((fgetc(reader) == 'a') && (fgetc(reader) == EOF) && feof(reader));
    assert(fclose(reader) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests fgetpos() and fsetpos().
void test_fpos(void)
{
    test_reads();
    test_refills();
    test_writes();
    test_ungetc();
    test_end_of_file();
    test_pipe();
    assert(remove(FPOS_FILE) == 0);
}
