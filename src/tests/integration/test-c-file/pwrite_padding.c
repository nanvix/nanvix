/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _BSD_SOURCE // pwritev()

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/uio.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of records in the array that each test writes, which spans several requests.
#define RECORDS_COUNT 16

// Offset of the records in the file.
#define DATA_OFFSET 10

//==================================================================================================
// Structures
//==================================================================================================

// A record whose members leave padding bytes inside and at the end of it.
struct record {
    char tag;  // Followed by padding that aligns `value`.
    int value; // Aligned member.
    char flag; // Followed by padding that aligns the next record in an array.
};

//==================================================================================================
// Private Functions
//==================================================================================================

// Assigns the members of `record` one by one, leaving its padding as it was.
static void fill_record(struct record *record, int index)
{
    record->tag = (char)('a' + index);
    record->value = (index * 1000) + 7;
    record->flag = (char)(index % 2);
}

// Checks that `record` holds the members that fill_record() assigns for `index`.
static void check_record(const struct record *record, int index)
{
    assert(record->tag == (char)('a' + index));
    assert(record->value == (index * 1000) + 7);
    assert(record->flag == (char)(index % 2));
}

// Reads back a record at DATA_OFFSET, followed by RECORDS_COUNT records, and checks their members.
static void check_file(int fd)
{
    struct record single;
    assert(pread(fd, &single, sizeof(single), DATA_OFFSET) == (ssize_t)sizeof(single));
    check_record(&single, RECORDS_COUNT);

    const size_t size = RECORDS_COUNT * sizeof(struct record);
    struct record *records = malloc(size);
    assert(records != NULL);
    assert(pread(fd, records, size, DATA_OFFSET + sizeof(single)) == (ssize_t)size);
    for (int i = 0; i < RECORDS_COUNT; i++) {
        check_record(&records[i], i);
    }
    free(records);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether pwrite() and pwritev() write structures whose padding is uninitialized.
void test_pwrite_padding(void)
{
    fprintf(stderr, "testing pwrite() and pwritev() with uninitialized padding ... ");

    const char *filename = "testfile.tmp";

    // A record on the stack and an array of records in fresh heap memory. Their members are
    // assigned one by one, so their padding bytes keep indeterminate values.
    struct record single;
    fill_record(&single, RECORDS_COUNT);
    const size_t size = RECORDS_COUNT * sizeof(struct record);
    struct record *records = malloc(size);
    assert(records != NULL);
    for (int i = 0; i < RECORDS_COUNT; i++) {
        fill_record(&records[i], i);
    }

    // Write the records with pwrite(), and read them back.
    int fd = open(filename, O_CREAT | O_RDWR | O_TRUNC, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(pwrite(fd, &single, sizeof(single), DATA_OFFSET) == (ssize_t)sizeof(single));
    assert(pwrite(fd, records, size, DATA_OFFSET + sizeof(single)) == (ssize_t)size);
    check_file(fd);
    assert(close(fd) == 0);
    assert(unlink(filename) == 0);

    // Write the records with pwritev(), and read them back.
    fd = open(filename, O_CREAT | O_RDWR | O_TRUNC, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    struct iovec iov[2];
    iov[0].iov_base = &single;
    iov[0].iov_len = sizeof(single);
    iov[1].iov_base = records;
    iov[1].iov_len = size;
    assert(pwritev(fd, iov, 2, DATA_OFFSET) == (ssize_t)(sizeof(single) + size));
    check_file(fd);
    assert(close(fd) == 0);
    assert(unlink(filename) == 0);

    free(records);

    fprintf(stderr, "passed\n");
}
