/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

/*
 * Tests POSIX shared-memory objects (shm_open() and shm_unlink()), which the VFS daemon keeps, and
 * ftruncate(), fstat(), mmap(), mprotect(), and close() on their descriptors: sharing an object
 * between processes by name and across fork(), private copy-on-write mappings, resizing, unlinking
 * an object that is mapped, the flags and the errors of shm_open(), and the limits of objects.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

/* Number of mappings of a page that its frame can hold, besides the reference of its object. */
#define MAPPINGS_MAX 254

//==================================================================================================
// Helpers
//==================================================================================================

/* Size of a page. */
static size_t page_size = 0;

/* Creates the object `name` of `pages` pages, opened for reading and writing. */
static int create(const char *name, size_t pages)
{
    int fd = shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(fd >= 0);
    assert(ftruncate(fd, (off_t)(pages * page_size)) == 0);
    return (fd);
}

/* Maps `pages` pages of the object of `fd`, from its start. */
static unsigned char *map(int fd, size_t pages, int prot, int flags)
{
    void *addr = mmap(NULL, pages * page_size, prot, flags, fd, 0);
    assert(addr != MAP_FAILED);
    return ((unsigned char *)addr);
}

/* Asserts that a call failed with `error`. */
static void assert_fails(long result, int error)
{
    assert(result == -1);
    assert(errno == error);
}

/* Asserts that a mapping failed with `error`. */
static void assert_map_fails(int fd, size_t pages, int prot, int flags, int error)
{
    assert(mmap(NULL, pages * page_size, prot, flags, fd, 0) == MAP_FAILED);
    assert(errno == error);
}

/* Waits for child `pid`, which must exit with status 0. */
static void join_child(pid_t pid)
{
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

//==================================================================================================
// Tests
//==================================================================================================

/* Tests that shm_open() creates, reopens, and rejects objects as POSIX specifies. */
static void test_open(void)
{
    fprintf(stderr, "testing shm_open() and shm_unlink() ... ");

    // A new object is empty, has the permission bits of its mode that the umask does not clear,
    // and its descriptor is closed by exec().
    mode_t mask = umask(022);
    int fd = shm_open("/shm-open", O_RDWR | O_CREAT | O_EXCL, 0666);
    assert(fd >= 0);
    struct stat status;
    assert(fstat(fd, &status) == 0);
    assert(S_TYPEISSHM(&status) && ((status.st_mode & 0777) == 0644));
    assert((status.st_size == 0) && (status.st_nlink == 1));
    assert(fcntl(fd, F_GETFD) == FD_CLOEXEC);
    umask(mask);

    // Names that differ in their leading slashes name the same object, which O_EXCL rejects.
    int again = shm_open("//shm-open", O_RDONLY | O_CREAT, 0600);
    assert(again >= 0);
    struct stat other;
    assert((fstat(again, &other) == 0) && (other.st_ino == status.st_ino));
    assert_fails(shm_open("shm-open", O_RDWR | O_CREAT | O_EXCL, 0600), EEXIST);
    assert_fails(shm_open("/shm-missing", O_RDWR, 0), ENOENT);

    // The object is mapped rather than read or written.
    char byte = 0;
    assert_fails(read(fd, &byte, 1), ENOTSUP);
    assert_fails(write(fd, &byte, 1), ENOTSUP);

    assert((close(again) == 0) && (close(fd) == 0));
    assert(shm_unlink("/shm-open") == 0);
    assert_fails(shm_unlink("/shm-open"), ENOENT);
    assert_fails(shm_open("/shm-open", O_RDWR, 0), ENOENT);

    fprintf(stderr, "passed\n");
}

/* Tests the arguments that shm_open() and the calls on its descriptors reject. */
static void test_invalid_arguments(void)
{
    fprintf(stderr, "testing invalid arguments ... ");

    char name[NAME_MAX + 3];
    memset(name, 'n', sizeof(name) - 1);
    name[0] = '/';
    name[sizeof(name) - 1] = '\0';
    assert_fails(shm_open(name, O_RDWR | O_CREAT, 0600), ENAMETOOLONG);
    assert_fails(shm_open("/shm/invalid", O_RDWR | O_CREAT, 0600), EINVAL);
    assert_fails(shm_open("/", O_RDWR | O_CREAT, 0600), EINVAL);
    assert_fails(shm_open("/shm-invalid", O_WRONLY | O_CREAT, 0600), EINVAL);

    // A name of NAME_MAX bytes past its leading slash names an object.
    name[NAME_MAX + 1] = '\0';
    int longest = shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
    assert(longest >= 0);
    assert((close(longest) == 0) && (shm_unlink(name) == 0));

    // A descriptor open for reading only neither resizes nor writes the object, also once the
    // process may write the object through another descriptor.
    int fd = create("/shm-invalid", 1);
    int reader = shm_open("/shm-invalid", O_RDONLY, 0);
    assert(reader >= 0);
    assert_fails(ftruncate(reader, 0), EINVAL);
    assert_fails(ftruncate(fd, -1), EINVAL);
    assert_map_fails(reader, 1, PROT_READ | PROT_WRITE, MAP_SHARED, EACCES);
    unsigned char *writer = map(fd, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
    assert_map_fails(reader, 1, PROT_READ | PROT_WRITE, MAP_SHARED, EACCES);
    unsigned char *shared = map(reader, 1, PROT_READ, MAP_SHARED);
    assert_fails(mprotect(shared, page_size, PROT_READ | PROT_WRITE), EACCES);

    // A private mapping of the object may be written, as it copies its pages.
    unsigned char *private = map(reader, 1, PROT_READ | PROT_WRITE, MAP_PRIVATE);
    private[0] = 0x5a;
    assert(shared[0] == 0);

    // A mapping cannot extend past the last page of the object, nor start past it, also at an
    // offset that 32 bits cannot hold.
    assert_map_fails(fd, 2, PROT_READ, MAP_SHARED, ENXIO);
    assert(mmap(NULL, page_size, PROT_READ, MAP_SHARED, fd, (off_t)1 << 32) == MAP_FAILED);
    assert(errno == ENXIO);

    assert((munmap(private, page_size) == 0) && (munmap(shared, page_size) == 0));
    assert(munmap(writer, page_size) == 0);
    assert((close(reader) == 0) && (close(fd) == 0));
    assert(shm_unlink("/shm-invalid") == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that shared mappings share the memory of an object, and that private ones copy it. */
static void test_mappings(void)
{
    fprintf(stderr, "testing shared and private mappings ... ");

    int fd = create("/shm-mappings", 2);
    unsigned char *first = map(fd, 2, PROT_READ | PROT_WRITE, MAP_SHARED);
    unsigned char *second = map(fd, 2, PROT_READ | PROT_WRITE, MAP_SHARED);
    assert((first[0] == 0) && (first[page_size] == 0));
    first[1] = 0x5a;
    second[page_size + 1] = 0xa5;
    assert((second[1] == 0x5a) && (first[page_size + 1] == 0xa5));

    // A private mapping gets copies of the pages that it writes, also after mprotect().
    unsigned char *private = map(fd, 2, PROT_READ, MAP_PRIVATE);
    assert(mprotect(private, 2 * page_size, PROT_READ | PROT_WRITE) == 0);
    private[1] = 0x3c;
    assert((first[1] == 0x5a) && (private[1] == 0x3c));

    assert(munmap(private, 2 * page_size) == 0);
    assert((munmap(second, 2 * page_size) == 0) && (munmap(first, 2 * page_size) == 0));
    assert(close(fd) == 0);
    assert(shm_unlink("/shm-mappings") == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that processes share an object by name, and through the mappings that fork() copies. */
static void test_processes(void)
{
    fprintf(stderr, "testing processes that share an object ... ");

    int fd = create("/shm-processes", 1);
    unsigned char *shared = map(fd, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
    shared[0] = 0x5a;
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        // The child maps the object anew by name, and writes through its inherited mapping too.
        int child = shm_open("/shm-processes", O_RDWR, 0);
        assert(child >= 0);
        unsigned char *mapping = map(child, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
        assert(mapping[0] == 0x5a);
        mapping[1] = 0xa5;
        shared[2] = 0x3c;
        _exit(0);
    }
    join_child(pid);
    assert((shared[1] == 0xa5) && (shared[2] == 0x3c));

    assert(munmap(shared, page_size) == 0);
    assert(close(fd) == 0);
    assert(shm_unlink("/shm-processes") == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that ftruncate() and O_TRUNC resize objects, which read as zeros past their old size. */
static void test_resize(void)
{
    fprintf(stderr, "testing ftruncate() and O_TRUNC ... ");

    int fd = create("/shm-resize", 2);
    unsigned char *mapping = map(fd, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
    memset(mapping, 0x5a, page_size);
    assert(ftruncate(fd, 100) == 0);
    struct stat status;
    assert((fstat(fd, &status) == 0) && (status.st_size == 100));
    assert((mapping[99] == 0x5a) && (mapping[100] == 0));

    // Growing reads as zeros, also in the pages that the object gets.
    assert(ftruncate(fd, (off_t)(2 * page_size)) == 0);
    unsigned char *grown = map(fd, 2, PROT_READ, MAP_SHARED);
    assert((grown[99] == 0x5a) && (grown[100] == 0) && (grown[page_size] == 0));
    assert((munmap(grown, 2 * page_size) == 0) && (munmap(mapping, page_size) == 0));

    // An object cannot grow past the region where processes map memory, as to a size that 32 bits
    // cannot hold, and it keeps its size then.
    assert_fails(ftruncate(fd, (off_t)1 << 32), EFBIG);
    assert((fstat(fd, &status) == 0) && (status.st_size == (off_t)(2 * page_size)));

    // O_TRUNC empties an object opened for reading and writing.
    int truncated = shm_open("/shm-resize", O_RDWR | O_TRUNC, 0);
    assert(truncated >= 0);
    assert((fstat(fd, &status) == 0) && (status.st_size == 0));
    assert(ftruncate(truncated, (off_t)page_size) == 0);
    mapping = map(truncated, 1, PROT_READ, MAP_SHARED);
    assert(mapping[99] == 0);

    assert(munmap(mapping, page_size) == 0);
    assert((close(truncated) == 0) && (close(fd) == 0));
    assert(shm_unlink("/shm-resize") == 0);

    fprintf(stderr, "passed\n");
}

/* Tests that an object lives on while it is open or mapped after its name is unlinked. */
static void test_unlink_mapped(void)
{
    fprintf(stderr, "testing unlinked objects ... ");

    int fd = create("/shm-unlinked", 1);
    unsigned char *mapping = map(fd, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
    mapping[0] = 0x5a;
    assert(shm_unlink("/shm-unlinked") == 0);
    struct stat status;
    assert((fstat(fd, &status) == 0) && (status.st_nlink == 0));

    // The name is free for another object, which does not share the memory of the first one.
    int other = create("/shm-unlinked", 1);
    unsigned char *fresh = map(other, 1, PROT_READ, MAP_SHARED);
    assert(fresh[0] == 0);

    // The mappings outlive the descriptor.
    unsigned char *again = map(fd, 1, PROT_READ, MAP_SHARED);
    assert(close(fd) == 0);
    mapping[1] = 0xa5;
    assert((again[0] == 0x5a) && (again[1] == 0xa5));

    assert((munmap(again, page_size) == 0) && (munmap(mapping, page_size) == 0));
    assert((munmap(fresh, page_size) == 0) && (close(other) == 0));
    assert(shm_unlink("/shm-unlinked") == 0);

    fprintf(stderr, "passed\n");
}

/* Tests the limits of objects: descriptors, mappings of a page, and objects. */
static void test_limits(void)
{
    fprintf(stderr, "testing limits ... ");

    // A process without a free descriptor neither opens nor creates an object.
    int first = dup(STDERR_FILENO);
    assert(first >= 0);
    int highest = first;
    for (int fd = first; fd >= 0; fd = dup(first)) {
        highest = fd;
    }
    assert(errno == EMFILE);
    assert_fails(shm_open("/shm-limits", O_RDWR | O_CREAT, 0600), EMFILE);
    for (int fd = first; fd <= highest; fd++) {
        assert(close(fd) == 0);
    }
    assert_fails(shm_open("/shm-limits", O_RDWR, 0), ENOENT);

    // The frame of a page takes a reference for each mapping of the page, up to its limit.
    int fd = create("/shm-limits", 1);
    static unsigned char *mappings[MAPPINGS_MAX];
    for (int i = 0; i < MAPPINGS_MAX; i++) {
        mappings[i] = map(fd, 1, PROT_READ, MAP_SHARED);
    }
    assert_map_fails(fd, 1, PROT_READ, MAP_SHARED, ENOMEM);
    for (int i = 0; i < MAPPINGS_MAX; i++) {
        assert(munmap(mappings[i], page_size) == 0);
    }
    assert(close(fd) == 0);
    assert(shm_unlink("/shm-limits") == 0);

    // Each child creates objects until there are too many, unlinks them, and exits with them open:
    // unless exit destroys them, the second child creates fewer. Closing the last descriptor of an
    // unlinked object that the child keeps mapped then lets it create one more, as the mapping
    // keeps only the memory of the object.
    int created = -1;
    for (int round = 0; round < 2; round++) {
        int fds[2];
        assert(pipe(fds) == 0);
        pid_t pid = fork();
        assert(pid >= 0);
        if (pid == 0) {
            int mapped = create("/shm-fill-mapped", 1);
            unsigned char *mapping = map(mapped, 1, PROT_READ | PROT_WRITE, MAP_SHARED);
            assert(shm_unlink("/shm-fill-mapped") == 0);
            mapping[0] = 0x5a;
            int count = 0;
            char object[32];
            for (;; count++) {
                snprintf(object, sizeof(object), "/shm-fill-%d", count);
                if ((shm_open(object, O_RDWR | O_CREAT | O_EXCL, 0600) < 0) ||
                    (shm_unlink(object) != 0)) {
                    break;
                }
            }
            int status = (errno == ENFILE) ? count : -errno;
            if ((close(mapped) != 0) ||
                (shm_open("/shm-fill-spare", O_RDWR | O_CREAT, 0600) < 0) ||
                (shm_unlink("/shm-fill-spare") != 0) || (mapping[0] != 0x5a)) {
                status = -errno;
            }
            _exit((write(fds[1], &status, sizeof(status)) == (ssize_t)sizeof(status)) ? 0 : 1);
        }
        // The parent closes its write end first, so that the read returns, rather than blocks, if
        // the child exits before it writes.
        int status = 0;
        assert(close(fds[1]) == 0);
        assert(read(fds[0], &status, sizeof(status)) == (ssize_t)sizeof(status));
        assert(close(fds[0]) == 0);
        join_child(pid);
        assert((status > 0) && ((created == -1) || (status == created)));
        created = status;
    }

    fprintf(stderr, "passed\n");
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests POSIX shared-memory objects.
 *
 * @param argc Number of command-line arguments (unused).
 * @param argv List of command-line arguments (unused).
 *
 * @returns Always returns zero. If a test fails, the program will abort.
 */
int main(int argc, const char *argv[])
{
    (void)argc;
    (void)argv;

    long size = sysconf(_SC_PAGE_SIZE);
    assert(size > 0);
    page_size = (size_t)size;

    test_open();
    test_invalid_arguments();
    test_mappings();
    test_processes();
    test_resize();
    test_unlink_mapped();
    test_limits();

    return (0);
}
