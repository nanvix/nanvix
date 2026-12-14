/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/**
 * @brief Byte that fills buffers before `getentropy()` overwrites them.
 */
#define FILL_BYTE 0xa5

/**
 * @brief Number of bytes in each sample that successive requests compare.
 */
#define SAMPLE_SIZE 32

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests whether `getentropy()` fills a buffer of `GETENTROPY_MAX` bytes and no more.
 */
static void test_getentropy_max(void)
{
    unsigned char buffer[GETENTROPY_MAX + 1];
    unsigned char untouched[SAMPLE_SIZE];

    fprintf(stderr, "testing getentropy() of GETENTROPY_MAX bytes ... ");

    memset(buffer, FILL_BYTE, sizeof(buffer));
    memset(untouched, FILL_BYTE, sizeof(untouched));
    assert(getentropy(buffer, GETENTROPY_MAX) == 0);

    // The last sample of the request was overwritten, and the byte past its end was not.
    assert(memcmp(&buffer[GETENTROPY_MAX - SAMPLE_SIZE], untouched, SAMPLE_SIZE) != 0);
    assert(buffer[GETENTROPY_MAX] == FILL_BYTE);

    fprintf(stderr, "passed\n");
}

/**
 * @brief Tests whether `getentropy()` rejects requests of more than `GETENTROPY_MAX` bytes.
 */
static void test_getentropy_too_long(void)
{
    unsigned char buffer[GETENTROPY_MAX + 1];

    fprintf(stderr, "testing getentropy() of more than GETENTROPY_MAX bytes ... ");

    memset(buffer, FILL_BYTE, sizeof(buffer));
    errno = 0;
    assert(getentropy(buffer, GETENTROPY_MAX + 1) == -1);
    assert(errno == EINVAL);
    assert(buffer[0] == FILL_BYTE);

    fprintf(stderr, "passed\n");
}

/**
 * @brief Tests whether `getentropy()` accepts an empty request.
 */
static void test_getentropy_empty(void)
{
    unsigned char buffer[SAMPLE_SIZE];

    fprintf(stderr, "testing getentropy() of zero bytes ... ");

    memset(buffer, FILL_BYTE, sizeof(buffer));
    assert(getentropy(buffer, 0) == 0);
    assert(buffer[0] == FILL_BYTE);

    fprintf(stderr, "passed\n");
}

/**
 * @brief Tests whether successive `getentropy()` requests return different bytes.
 */
static void test_getentropy_successive(void)
{
    unsigned char first[SAMPLE_SIZE];
    unsigned char second[SAMPLE_SIZE];

    fprintf(stderr, "testing successive getentropy() requests ... ");

    assert(getentropy(first, sizeof(first)) == 0);
    assert(getentropy(second, sizeof(second)) == 0);
    assert(memcmp(first, second, SAMPLE_SIZE) != 0);

    fprintf(stderr, "passed\n");
}

/**
 * @brief Tests if `getentropy()` works.
 */
void test_getentropy(void)
{
    test_getentropy_max();
    test_getentropy_too_long();
    test_getentropy_empty();
    test_getentropy_successive();
}
