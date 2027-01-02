/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Macros
//==================================================================================================

/**
 * @brief Performs a static assertion.
 *
 * @param a Expression to assert.
 * @param b Expected value.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT(a, b) ((void)sizeof(char[(((a) == (b)) ? 1 : -1)]))

/**
 * @brief Performs a static assertion on the size of a type.
 *
 * @param a Type to assert.
 * @param b Expected size.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_SIZE(a, b) STATIC_ASSERT(sizeof(a), b)

/**
 * @brief Performs a static assertion on the alignment of a type.
 *
 * @param a Type to assert.
 * @param b Expected alignment.
 *
 * @returns Nothing. If the assertion fails, compilation will fail.
 */
#define STATIC_ASSERT_ALIGNMENT(a, b) STATIC_ASSERT(_Alignof(a), b)

//==================================================================================================
// Standalone Functions
//==================================================================================================

/**
 * @brief Tests file system system calls.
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

    // Assert types in <sys/stat.h>.
    //
    // The exact byte size is an i386-ABI layout lock: on x86_64 the 64-bit
    // members carry 8-byte alignment, so `struct stat` gains padding the member
    // sum below does not model. Gate the lock to i386; the functional tests run
    // on every target.
#if defined(__i386__)
    STATIC_ASSERT_SIZE(struct stat,
                       sizeof(dev_t) +               // st_dev
                           sizeof(ino_t) +           // st_ino
                           sizeof(mode_t) +          // st_mode
                           sizeof(nlink_t) +         // st_nlink
                           sizeof(uid_t) +           // st_uid
                           sizeof(gid_t) +           // st_gid
                           sizeof(dev_t) +           // st_rdev
                           sizeof(off_t) +           // st_size
                           sizeof(struct timespec) + // st_atim
                           sizeof(struct timespec) + // st_mtim
                           sizeof(struct timespec) + // st_ctim
                           sizeof(blksize_t) +       // st_blksize
                           sizeof(blkcnt_t)          // st_blocks
    );
#endif /* __i386__ */

    // Assert types in <dirent.h>.
    STATIC_ASSERT_SIZE(struct dirent,
                       sizeof(ino_t) +                     // d_ino
                           (NAME_MAX + 1) * (sizeof(char)) // d_name
    );
    // i386-ABI layout lock (see the note on `struct stat` above): `struct
    // posix_dent`'s `d_reclen`/`d_type`/`d_pad` members push the trailing
    // `d_name` off the 8-byte boundary `d_ino` forces on x86_64, so the struct
    // gains padding the member sum does not model. (`struct dirent` above stays
    // exact on every ABI: its `d_name` already lands on an 8-byte boundary.)
#if defined(__i386__)
    STATIC_ASSERT_SIZE(struct posix_dent,
                       sizeof(ino_t) +                       // d_ino
                           sizeof(reclen_t) +                // d_reclen
                           sizeof(unsigned char) +           // d_type
                           (NAME_MAX + 1) * (sizeof(char)) + // d_name
                           1 * sizeof(char)                  // d_pad
    );
#endif /* __i386__ */

    // Assert that <dirent.h> and <sys/stat.h> agree on the special file types: the d_type value
    // of each one is its file-type code, which is in the S_IFMT bits (bits 12 to 15).
    STATIC_ASSERT(DT_MQ, S_IFMQ >> 12);
    STATIC_ASSERT(DT_SEM, S_IFSEM >> 12);
    STATIC_ASSERT(DT_SHM, S_IFSHM >> 12);
    STATIC_ASSERT(DT_TMO, S_IFTMO >> 12);

    // Run tests.
    test_open_close();
    test_open_nofollow(false);
    test_open_access_modes(false);
    test_open_sync_flags();
    test_open_descriptor_flags(); // requires mkdir(), fcntl(), fork(), unlink() and rmdir().
    test_pipe2();                 // requires fcntl(), fork(), read(), write() and close().
    test_dup3();                  // requires open(), fcntl(), fork(), lseek() and unlink().
    test_pipe_displaced();        // requires pipe(), dup(), dup2(), dup3(), fork() and alarm().
    test_create_unlink(); // tests open() and unlink().
    test_write_read();    // tests open(), close() and unlink.
    test_write_visibility(); // requires open(), write(), read(), stat(), ftruncate() and unlink().
    test_poll();          // tests open(), close(), write(), read(), poll() and unlink().
    test_select(); // tests open(), close(), write(), read(), select() and unlink().
    test_posix_fadvise();   // requires open(), close() and unlink().
    test_lseek();           // requires open(), close(), read(), write() and unlink().
    test_lseek_overflow();  // requires open(), close(), write() and unlink().
    test_posix_fallocate(); // requires open(), close(), lseek and unlink().
    test_readv();           // requires open(), close(), write() and unlink().
    test_read_multipage();  // requires open(), close(), write(), lseek(), mmap() and unlink().
    test_read_pipe_pages(); // requires pipe(), fcntl(), write(), alarm() and close().
    test_write_partial();   // requires pipe(), fcntl(), read() and close().
    test_writev_partial();  // requires pipe(), fcntl(), write(), read() and close().
    test_readv_partial();   // requires pipe(), fcntl(), write(), alarm() and close().
    test_preadv();          // requires open(), close(), read() and unlink().
    test_writev();          // requires open(), close(), read() and unlink().
    test_pwritev();         // requires open(), close(), read(), lseek() and unlink().
    test_pread();           // requires open(), close(), read() and unlink().
    test_pwrite();          // requires open(), close(), read(), lseek() and unlink().
    test_pwrite_padding();  // requires open(), close(), pread(), pwritev() and unlink().
    test_append();          // requires open(), dup(), fcntl(), fork(), lseek() and pread().
    test_io_access_modes(); // requires open(), dup(), lseek(), fstat() and unlink().
    test_fdatasync();       // requires open(), close(), read(), write(), and unlink().
    test_flock(false);      // requires open(), dup(), rename(), fork(), and alarm().
    test_record_locks();    // requires open(), write(), lseek(), fork(), and alarm().
    test_mmap_private();    // requires open(), close(), write(), read(), pipe() and unlink().
    test_mmap_shared();     // requires open(), close(), write(), read(), fork() and unlink().
    test_stat();
    test_statvfs(); // requires open(), write(), fsync(), close() and unlink().
    test_special_file_types();
    test_device_namespace();
    test_terminal_devices();
    test_stdio_aliases();
    test_stdio_alias_redirection(); // requires open(), dup2(), stat() and unlink().
    test_ftruncate(); // requires open(), close(), fstat() and unlink().
    test_ftruncate_invalid_length(); // requires open(), write(), fstat() and unlinkat().
    test_truncate();  // requires open(), close(), stat() and unlinkat().
    test_truncate_invalid_length(); // requires open(), write(), stat() and unlinkat().
    test_renameat();  // requires open(), close() and unlink().
    test_renameat_subdir(); // subdir rename + replace-existing.
    test_non_ascii_names(); // requires open(), readdir(), rename(), mkdir(), unlink() and rmdir().
    test_rejected_names();  // requires open(), statvfs(), rename(), mkdir(), unlink() and rmdir().
    test_unlinkat();   // requires open() and close().
    test_mkdirat();    // requires stat() and unlinkat().
    test_mkdir();      // requires stat() and unlinkat().
    test_path_errno(); // path edge case errno values.
    test_path_errno_trailing_slash(); // requires open(), mkdir(), stat() and rmdir().
    test_realpath();
    test_mkfifo();     // mkfifo() is unsupported; verifies it fails with ENOTSUP.
    test_mknod();      // mknod() is unsupported; verifies it fails with ENOTSUP.
    test_umask_ramfs(); // tests umask(), open(), close(), stat(), and unlink() on RAMFS.
    test_umask();      // tests umask(), open(), stat(), mkdir(), and unlinkat().

    if (getenv("NANVIX_TEST_HOSTFS") != NULL) {
        int cwd = open(".", O_RDONLY | O_DIRECTORY);
        assert(cwd != -1);
        assert(chdir("/mnt") == 0);
        test_open_nofollow(true);
        test_open_access_modes(true);
        test_open_sync_flags();
        test_open_descriptor_flags(); // requires mkdir(), fcntl(), fork(), unlink() and rmdir().
        test_hostfs_stat_identity(); // requires open(), stat(), lstat(), fstat(), and unlink().
        test_statvfs_hostfs(); // requires open(), close() and unlink().
        test_stdio_alias_redirection(); // requires open(), dup2(), stat() and unlink().
        test_select();     // requires open(), close(), write(), read(), and unlink().
        test_read_multipage_hostfs(); // requires open(), close(), write(), lseek() and unlink().
        test_pwrite_padding(); // requires open(), close(), pread(), pwritev() and unlink().
        test_flock(true);  // requires open(), dup(), rename(), link(), fork(), and alarm().
        test_record_locks(); // requires open(), write(), lseek(), fork(), and alarm().
        test_linkat();     // requires open(), stat() and unlinkat().
        test_link();       // requires open(), stat() and unlinkat().
        test_symlinkat();  // requires open(), stat() and unlinkat().
        test_readlinkat(); // requires symlinkat() and unlinkat().
        test_readlink();   // requires symlinkat() and unlink().
        test_realpath_hostfs();
        test_fchownat();
        test_chown();
        test_fchown();
        test_lchown();
        test_chmod();    // requires open(), close(), stat() and unlinkat().
        test_fchmodat(); // requires open(), close(), stat() and unlinkat().
        test_fchmod();   // requires open(), close(), fstat() and unlink().
        test_lchmod();   // requires open(), close(), stat(), link() and unlinkat().
        test_faccessat(); // requires open(), close() and unlinkat().
        test_access();    // requires open(), close() and unlink().
        test_path_errno_trailing_slash(); // requires open(), mkdir(), stat() and rmdir().
        test_dirent_streams(); // requires mkdir(), open(), openat(), dup() and unlinkat().
        test_dirent_rename();  // requires mkdir(), rename(), futimens(), getcwd() and rmdir().
        assert(fchdir(cwd) == 0);
        assert(close(cwd) == 0);
        errno = 0;
    }

    test_poll_hostfs(); // requires test_umask() to mount hostfs.
    test_dirent();
    test_dirent_streams(); // requires mkdir(), open(), openat(), dup() and unlinkat().
    test_getcwd();
    test_chdir(); // requires getcwd().
    test_fchdir();
    test_utimensat(false);
    test_utimensat_now();
    test_utime_preserve_imported_timestamps();
    if (getenv("NANVIX_TEST_HOSTFS") != NULL) {
        char cwd[PATH_MAX];
        assert(getcwd(cwd, sizeof(cwd)) != NULL);
        assert(chdir("/mnt") == 0);
        test_utimensat(true);
        test_utimensat_now();
        test_utimes();
        test_utime();
        test_futimens();
        assert(chdir(cwd) == 0);
    }
    // Write magic string to signal that the test passed.
    {
        const char *magic_string = "ok";
        write(STDOUT_FILENO, magic_string, 2);
    }

    return (0);
}
