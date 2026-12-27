/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch directory that the directory-stream tests list.
#define STREAM_DIRNAME "testdir_dirent"

// Files that the scratch directory holds. Each one is named after a lowercase letter, so that a set
// of them is a bit mask (see stream_file_bit()).
static const char *const STREAM_FILES[] = {"a", "b", "c"};

// Number of files that the scratch directory holds.
#define STREAM_FILES_COUNT (sizeof(STREAM_FILES) / sizeof(STREAM_FILES[0]))

// Bit mask of the files that the scratch directory holds.
#define STREAM_FILES_MASK ((1u << STREAM_FILES_COUNT) - 1)

// Bit of the file "a" (the first one) in a bit mask.
#define STREAM_FILE_A 0x1u

// Bit of the file "d", which the tests create and remove, in a bit mask.
#define STREAM_FILE_D 0x8u

// Directory that the rename test opens and renames, and the name that it renames it to, which is too
// long for a single hostfs message, so that fchdir() gets the path of the directory in parts.
#define RENAME_DIRNAME "testdir_dirent_rename"
#define RENAMED_DIRNAME "testdir_dirent_renamed_to_a_name_longer_than_a_message"

// Modification times that the rename test gives the directory that it opens, and the directory
// that then takes its old name.
#define OPENED_MTIME 1000000000
#define REPLACEMENT_MTIME 1100000000

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests if we can open/close a directory stream.
static void test_opendir_closedir(const char *dirname)
{
    DIR *dirp = NULL;

    dirp = opendir(dirname);
    assert(dirp != NULL);

    assert(closedir(dirp) == 0);
}

// Tests if we can read a directory stream.
static void test_readdir(const char *dirname)
{
    fprintf(stderr, "testing readdir() ... ");

    DIR *dirp = NULL;
    struct dirent *entry = NULL;

    dirp = opendir(dirname);
    assert(dirp != NULL);

    assert(errno == 0);
    while ((entry = readdir(dirp)) != NULL) {
        assert(strlen(entry->d_name) > 0);
        assert(entry->d_ino != 0);
    }
    assert(errno == 0);

    assert(closedir(dirp) == 0);

    fprintf(stderr, "passed\n");
}

// Returns the bit of the scratch file named @p name in a bit mask, or zero for "." and "..".
static unsigned stream_file_bit(const char *name)
{
    if ((strcmp(name, ".") == 0) || (strcmp(name, "..") == 0)) {
        return (0);
    }

    // Every other entry of the scratch directory is a file named after a lowercase letter.
    assert((name[0] >= 'a') && (name[0] <= 'z') && (name[1] == '\0'));

    return (1u << (name[0] - 'a'));
}

// Reads a stream of the scratch directory to its end, and returns the bit mask of its files.
static unsigned read_stream_files(DIR *dirp)
{
    unsigned files = 0;
    struct dirent *entry = NULL;

    errno = 0;
    while ((entry = readdir(dirp)) != NULL) {
        const unsigned bit = stream_file_bit(entry->d_name);

        // No file is listed twice.
        assert((files & bit) == 0);
        files |= bit;
    }
    assert(errno == 0);

    return (files);
}

// Creates the file @p name in the scratch directory, which @p dir refers to.
static void create_stream_file(int dir, const char *name)
{
    const int fd = openat(dir, name, O_CREAT | O_EXCL | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd >= 0);
    assert(close(fd) == 0);
}

// Tests if fdopendir() opens a directory stream that takes over a directory descriptor.
static void test_fdopendir(void)
{
    fprintf(stderr, "testing fdopendir() ... ");

    const int fd = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);

    DIR *dirp = fdopendir(fd);
    assert(dirp != NULL);
    assert(dirfd(dirp) == fd);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);

    // Closing the stream closes its descriptor.
    assert(closedir(dirp) == 0);
    errno = 0;
    assert(fcntl(fd, F_GETFD) == -1);
    assert(errno == EBADF);

    fprintf(stderr, "passed\n");
}

// Tests if the descriptor of a directory stream is close-on-exec, whether opendir() opened it or
// fdopendir() took it over, and if fdopendir() keeps its other flags, or all of them if it fails.
static void test_dirent_cloexec(void)
{
    fprintf(stderr, "testing directory stream descriptor flags ... ");

    DIR *dirp = opendir(STREAM_DIRNAME);
    assert(dirp != NULL);
    assert(fcntl(dirfd(dirp), F_GETFD) == FD_CLOEXEC);
    assert(closedir(dirp) == 0);

    const int flags[] = {0, O_CLOFORK};
    const int fd_flags[] = {FD_CLOEXEC, FD_CLOEXEC | FD_CLOFORK};
    for (size_t i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        const int fd = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY | flags[i]);
        assert(fd >= 0);
        dirp = fdopendir(fd);
        assert(dirp != NULL);
        assert(fcntl(fd, F_GETFD) == fd_flags[i]);
        assert(closedir(dirp) == 0);
    }

    const int file = open(STREAM_DIRNAME "/a", O_RDONLY);
    assert(file >= 0);
    errno = 0;
    assert(fdopendir(file) == NULL);
    assert(errno == ENOTDIR);
    assert(fcntl(file, F_GETFD) == 0);
    assert(close(file) == 0);

    fprintf(stderr, "passed\n");
}

// Tests if fdopendir() rejects descriptors that are not directories open for reading.
static void test_fdopendir_errors(void)
{
    fprintf(stderr, "testing fdopendir() errors ... ");

    // An invalid descriptor.
    errno = 0;
    assert(fdopendir(-1) == NULL);
    assert(errno == EBADF);

    // A closed descriptor.
    int fd = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);
    assert(close(fd) == 0);
    errno = 0;
    assert(fdopendir(fd) == NULL);
    assert(errno == EBADF);

    // A directory descriptor that is open for searching only.
    fd = open(STREAM_DIRNAME, O_SEARCH | O_DIRECTORY);
    assert(fd >= 0);
    errno = 0;
    assert(fdopendir(fd) == NULL);
    assert(errno == EBADF);
    assert(close(fd) == 0);

    // A directory descriptor that is open for writing only, if the file system opens one.
    fd = open(STREAM_DIRNAME, O_WRONLY);
    if (fd >= 0) {
        errno = 0;
        assert(fdopendir(fd) == NULL);
        assert(errno == EBADF);
        assert(close(fd) == 0);
    }

    // A descriptor of a regular file, which stays open.
    fd = open(STREAM_DIRNAME "/a", O_RDONLY);
    assert(fd >= 0);
    errno = 0;
    assert(fdopendir(fd) == NULL);
    assert(errno == ENOTDIR);
    assert(close(fd) == 0);

    fprintf(stderr, "passed\n");
}

// Tests if a stream that fdopendir() opens reads from the position of its open file description,
// which duplicates share and which rewinddir() resets, as CPython's os.listdir(fd) expects.
static void test_fdopendir_position(void)
{
    fprintf(stderr, "testing fdopendir() position ... ");

    const int fd = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);

    // A stream that reads the directory to its end leaves the shared position there.
    DIR *dirp = fdopendir(dup(fd));
    assert(dirp != NULL);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);
    assert(closedir(dirp) == 0);
    dirp = fdopendir(dup(fd));
    assert(dirp != NULL);
    assert(read_stream_files(dirp) == 0);

    // Rewinding a stream rewinds the shared position.
    rewinddir(dirp);
    assert(closedir(dirp) == 0);
    dirp = fdopendir(dup(fd));
    assert(dirp != NULL);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);
    assert(closedir(dirp) == 0);

    // Seeking the descriptor to its start rewinds the directory too.
    assert(lseek(fd, 0, SEEK_SET) == 0);
    dirp = fdopendir(dup(fd));
    assert(dirp != NULL);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);
    assert(closedir(dirp) == 0);

    assert(close(fd) == 0);

    fprintf(stderr, "passed\n");
}

// Tests if rewinddir() restarts a directory stream from the current contents of its directory.
static void test_rewinddir(void)
{
    fprintf(stderr, "testing rewinddir() ... ");

    const int dir = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(dir >= 0);
    DIR *dirp = opendir(STREAM_DIRNAME);
    assert(dirp != NULL);

    // A stream that is rewound at its end lists the same files again.
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);
    rewinddir(dirp);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);

    // A stream that is rewound midway lists every file again.
    rewinddir(dirp);
    errno = 0;
    assert(readdir(dirp) != NULL);
    rewinddir(dirp);
    assert(read_stream_files(dirp) == STREAM_FILES_MASK);

    // A rewound stream lists the files that were created and removed before it was rewound.
    create_stream_file(dir, "d");
    rewinddir(dirp);
    assert(read_stream_files(dirp) == (STREAM_FILES_MASK | STREAM_FILE_D));
    assert(unlinkat(dir, "a", 0) == 0);
    rewinddir(dirp);
    assert(read_stream_files(dirp) == ((STREAM_FILES_MASK | STREAM_FILE_D) & ~STREAM_FILE_A));

    // Restore the files of the scratch directory.
    create_stream_file(dir, "a");
    assert(unlinkat(dir, "d", 0) == 0);

    assert(closedir(dirp) == 0);
    assert(close(dir) == 0);

    fprintf(stderr, "passed\n");
}

// Tests if a SEEK_CUR seek that overflows the offset of a directory fails with EOVERFLOW.
static void test_directory_seek_overflow(void)
{
    fprintf(stderr, "testing directory lseek() overflow ... ");

    const int fd = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(fd >= 0);
    assert(lseek(fd, INT64_MAX, SEEK_SET) == INT64_MAX);
    errno = 0;
    assert(lseek(fd, 1, SEEK_CUR) == -1);
    assert(errno == EOVERFLOW);
    assert(close(fd) == 0);

    fprintf(stderr, "passed\n");
}

// Sets the modification time of the directory that @p fd refers to, and leaves its access time.
static void set_mtime(int fd, time_t mtime)
{
    const struct timespec times[2] = {
        {.tv_sec = 0, .tv_nsec = UTIME_OMIT},
        {.tv_sec = mtime, .tv_nsec = 0},
    };
    assert(futimens(fd, times) == 0);
}

// Tests system calls on directory entries.
void test_dirent(void)
{
    const char *dirname = ".";

    test_opendir_closedir(dirname);
    test_readdir(dirname);
}

// Tests fdopendir(), dirfd(), rewinddir(), closedir(), and directory seeks on a scratch directory
// that it creates in the working directory.
void test_dirent_streams(void)
{
    assert(mkdir(STREAM_DIRNAME, S_IRWXU) == 0);
    const int dir = open(STREAM_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(dir >= 0);
    for (size_t i = 0; i < STREAM_FILES_COUNT; i++) {
        create_stream_file(dir, STREAM_FILES[i]);
    }

    test_fdopendir();
    test_dirent_cloexec();
    test_fdopendir_errors();
    test_fdopendir_position();
    test_rewinddir();
    test_directory_seek_overflow();

    // Remove the scratch directory.
    for (size_t i = 0; i < STREAM_FILES_COUNT; i++) {
        assert(unlinkat(dir, STREAM_FILES[i], 0) == 0);
    }
    assert(close(dir) == 0);
    assert(unlinkat(AT_FDCWD, STREAM_DIRNAME, AT_REMOVEDIR) == 0);
}

// Tests if a directory descriptor keeps acting on the directory that it was opened on after that
// directory is renamed and another one takes its old name: a rewound stream lists the renamed
// directory, fstat() reports it, *at() calls resolve their paths in it, and fchdir() changes to it.
// Once the directory is removed, *at() calls and fchdir() fail with ENOENT.
void test_dirent_rename(void)
{
    fprintf(stderr, "testing directory descriptors across renames ... ");

    assert(mkdir(RENAME_DIRNAME, S_IRWXU) == 0);
    const int dir = open(RENAME_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(dir >= 0);
    const int search = open(RENAME_DIRNAME, O_SEARCH | O_DIRECTORY);
    assert(search >= 0);
    create_stream_file(dir, "a");
    set_mtime(dir, OPENED_MTIME);
    DIR *dirp = fdopendir(dup(dir));
    assert(dirp != NULL);
    assert(read_stream_files(dirp) == STREAM_FILE_A);

    // Rename the directory, and create another one, which holds a file "b", at its old path.
    assert(rename(RENAME_DIRNAME, RENAMED_DIRNAME) == 0);
    assert(mkdir(RENAME_DIRNAME, S_IRWXU) == 0);
    const int replacement = open(RENAME_DIRNAME, O_RDONLY | O_DIRECTORY);
    assert(replacement >= 0);
    create_stream_file(replacement, "b");
    set_mtime(replacement, REPLACEMENT_MTIME);

    // A rewound stream lists the renamed directory, not the one at its old path.
    rewinddir(dirp);
    assert(read_stream_files(dirp) == STREAM_FILE_A);

    // fstat() reports the renamed directory, and stat() of the old path the other one.
    struct stat st = {0};
    assert(fstat(dir, &st) == 0);
    assert(S_ISDIR(st.st_mode));
    assert(st.st_mtim.tv_sec == OPENED_MTIME);
    assert(stat(RENAME_DIRNAME, &st) == 0);
    assert(st.st_mtim.tv_sec == REPLACEMENT_MTIME);

    // *at() calls resolve their paths in the renamed directory.
    create_stream_file(dir, "c");
    assert(faccessat(dir, "a", F_OK, 0) == 0);
    errno = 0;
    assert(faccessat(dir, "b", F_OK, 0) == -1);
    assert(errno == ENOENT);
    assert(mkdirat(dir, "d", S_IRWXU) == 0);
    assert(renameat(dir, "d", dir, "e") == 0);
    assert(unlinkat(dir, "e", AT_REMOVEDIR) == 0);
    rewinddir(dirp);
    assert(read_stream_files(dirp) == (stream_file_bit("a") | stream_file_bit("c")));

    // fchdir() changes to the renamed directory.
    const int saved_cwd = open(".", O_SEARCH | O_DIRECTORY);
    assert(saved_cwd >= 0);
    assert(fchdir(search) == 0);
    char cwd[PATH_MAX];
    assert(getcwd(cwd, sizeof(cwd)) != NULL);
    assert(strcmp(strrchr(cwd, '/') + 1, RENAMED_DIRNAME) == 0);
    assert(access("c", F_OK) == 0);
    assert(fchdir(saved_cwd) == 0);
    assert(close(saved_cwd) == 0);

    // Clean up through the descriptors, and remove the renamed directory, which they then no
    // longer reach.
    assert(closedir(dirp) == 0);
    assert(unlinkat(dir, "a", 0) == 0);
    assert(unlinkat(dir, "c", 0) == 0);
    assert(unlinkat(replacement, "b", 0) == 0);
    assert(close(replacement) == 0);
    assert(rmdir(RENAMED_DIRNAME) == 0);
    errno = 0;
    assert(openat(dir, "a", O_CREAT | O_WRONLY, S_IRUSR | S_IWUSR) == -1);
    assert(errno == ENOENT);
    errno = 0;
    assert(fchdir(search) == -1);
    assert(errno == ENOENT);
    assert(close(search) == 0);
    assert(close(dir) == 0);
    assert(rmdir(RENAME_DIRNAME) == 0);

    fprintf(stderr, "passed\n");
}
