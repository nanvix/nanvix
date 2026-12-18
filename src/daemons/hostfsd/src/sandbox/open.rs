// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Opens of looked-up entries relative to the handle of their directory.

use super::{
    Lookup,
    sys,
};
#[cfg(windows)]
use ::fs_core::path::EntryKind;
use ::std::{
    fs::File,
    io::{
        self,
        ErrorKind,
    },
};
#[cfg(windows)]
use ::std::{
    fs::Metadata,
    os::windows::fs::MetadataExt,
};
#[cfg(windows)]
use ::windows_sys::{
    Wdk::Storage::FileSystem::{
        FILE_CREATE,
        FILE_NON_DIRECTORY_FILE,
        FILE_OPEN,
        FILE_OPEN_REPARSE_POINT,
    },
    Win32::{
        Foundation::{
            ERROR_INVALID_PARAMETER,
            ERROR_INVALID_REPARSE_DATA,
            ERROR_REPARSE_POINT_ENCOUNTERED,
            GENERIC_READ,
            GENERIC_WRITE,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_GENERIC_WRITE,
            FILE_WRITE_DATA,
        },
    },
};

/// Options for opening a looked-up entry, with the rules and errors of `std::fs::OpenOptions`.
///
/// The host never follows the final component: the lookup already expanded a final link.
#[derive(Clone, Default)]
pub(crate) struct OpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create_new: bool,
    /// Native open flags; `O_NOFOLLOW` and `FILE_FLAG_OPEN_REPARSE_POINT` keep a final link.
    #[cfg(target_os = "linux")]
    custom_flags: libc::c_int,
    #[cfg(windows)]
    custom_flags: u32,
    /// Permissions of a created file, before the umask.
    #[cfg(target_os = "linux")]
    mode: libc::mode_t,
    /// Access rights that replace those derived from the other options.
    #[cfg(windows)]
    access_mode: Option<u32>,
}

impl OpenOptions {
    /// Creates options that open nothing until an access mode is set.
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            mode: 0o666,
            ..Self::default()
        }
    }

    /// Requests read access.
    pub(crate) fn read(&mut self, read: bool) -> &mut Self {
        self.read = read;
        self
    }

    /// Requests write access.
    pub(crate) fn write(&mut self, write: bool) -> &mut Self {
        self.write = write;
        self
    }

    /// Requests appending writes.
    pub(crate) fn append(&mut self, append: bool) -> &mut Self {
        self.append = append;
        self
    }

    /// Truncates an existing file.
    pub(crate) fn truncate(&mut self, truncate: bool) -> &mut Self {
        self.truncate = truncate;
        self
    }

    /// Creates the entry, which must not exist yet, not even as a link.
    pub(crate) fn create_new(&mut self, create_new: bool) -> &mut Self {
        self.create_new = create_new;
        self
    }

    /// Adds native open flags.
    #[cfg(target_os = "linux")]
    pub(crate) fn custom_flags(&mut self, flags: libc::c_int) -> &mut Self {
        self.custom_flags = flags;
        self
    }

    /// Adds native open flags.
    #[cfg(windows)]
    pub(crate) fn custom_flags(&mut self, flags: u32) -> &mut Self {
        self.custom_flags = flags;
        self
    }

    /// Sets the permissions of a created file, before the umask.
    #[cfg(target_os = "linux")]
    pub(crate) fn mode(&mut self, mode: u32) -> &mut Self {
        self.mode = mode;
        self
    }

    /// Replaces the access rights derived from the other options.
    #[cfg(windows)]
    pub(crate) fn access_mode(&mut self, access: u32) -> &mut Self {
        self.access_mode = Some(access);
        self
    }

    /// Rejects the combinations that `std::fs::OpenOptions` rejects, except a read-only creation,
    /// which keeps a read-only handle and ignores truncation like any creation.
    fn check(&self) -> io::Result<()> {
        let invalid: bool = (!self.read && !self.write && !self.append)
            || (!self.write && !self.append && self.truncate && !self.create_new)
            || (self.append && self.truncate && !self.create_new);
        if invalid {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(())
    }

    /// Returns the flags for `openat()`, as `std::fs::OpenOptions` derives them.
    #[cfg(target_os = "linux")]
    fn flags(&self) -> io::Result<libc::c_int> {
        self.check()?;
        // Keep `O_PATH`, which musl's `O_ACCMODE` includes, but not the access bits.
        let mut flags: libc::c_int = match (self.read, self.write || self.append) {
            (true, false) => libc::O_RDONLY,
            (false, _) => libc::O_WRONLY,
            (true, true) => libc::O_RDWR,
        } | (self.custom_flags & !(libc::O_WRONLY | libc::O_RDWR));
        if self.append {
            flags |= libc::O_APPEND;
        }
        if self.create_new {
            flags |= libc::O_CREAT | libc::O_EXCL;
        } else if self.truncate {
            flags |= libc::O_TRUNC;
        }
        Ok(flags)
    }

    /// Returns the access rights, as `std::fs::OpenOptions` derives them.
    #[cfg(windows)]
    fn access(&self) -> io::Result<u32> {
        let access: u32 = match self.access_mode {
            Some(access) => access,
            None => {
                self.check()?;
                let append: u32 = FILE_GENERIC_WRITE & !FILE_WRITE_DATA;
                match (self.read, self.write, self.append) {
                    (true, false, false) => GENERIC_READ,
                    (false, _, false) => GENERIC_WRITE,
                    (true, _, false) => GENERIC_READ | GENERIC_WRITE,
                    (false, _, true) => append,
                    (true, _, true) => GENERIC_READ | append,
                }
            },
        };
        // As `CreateFileW()`, refuse to truncate without write access instead of truncating.
        if self.truncate && !self.create_new && access & GENERIC_WRITE == 0 {
            return Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32));
        }
        Ok(access)
    }
}

impl Lookup<'_> {
    /// Opens or creates the final entry with `options`.
    ///
    /// The entry is opened relative to the handle of its directory, and the host does not follow
    /// it if it is a link, so the open cannot leave the directory that the lookup reached.
    #[cfg(target_os = "linux")]
    pub(crate) fn open(&mut self, options: &OpenOptions) -> io::Result<File> {
        let dir: &File = if options.create_new {
            self.creating_dir()?
        } else {
            self.existing_dir()?
        };
        sys::open_at(dir, self.name(), options.flags()?, options.mode)
    }

    /// Opens or creates the final entry with `options`.
    ///
    /// The entry is opened relative to the handle of its directory, without following a reparse
    /// point, except a reparse point that is not a link, such as a cloud file placeholder: its
    /// file system filter must see a regular open to provide its data, so the object that the
    /// lookup found, or that the open found in its place, is opened again through its own handle.
    #[cfg(windows)]
    pub(crate) fn open(&mut self, options: &OpenOptions) -> io::Result<File> {
        let access: u32 = options.access()?;
        let kind: u32 = if options.custom_flags & FILE_FLAG_BACKUP_SEMANTICS == 0 {
            FILE_NON_DIRECTORY_FILE
        } else {
            0
        };
        let keep: u32 = kind | FILE_OPEN_REPARSE_POINT;
        if options.create_new {
            return sys::create(self.creating_dir()?, self.name(), access, FILE_CREATE, keep);
        }
        let filter: bool = options.custom_flags & FILE_FLAG_OPEN_REPARSE_POINT == 0;
        let file: File = if filter && self.is_filtered()? {
            Self::open_filtered(self.handle()?.ok_or(ErrorKind::NotFound)?, access, kind)?
        } else {
            let file: File =
                sys::create(self.existing_dir()?, self.name(), access, FILE_OPEN, keep)?;
            // A host process may have put such a reparse point there since the lookup.
            if filter && filtered(&file.metadata()?) {
                Self::open_filtered(&file, access, kind)?
            } else {
                file
            }
        };
        // Truncate the data after the open, as `CreateFileW()` does: overwriting a reparse point
        // on open would turn a kept link into a regular file instead of leaving it to be rejected.
        if options.truncate && !file.metadata()?.file_type().is_symlink() {
            file.set_len(0)?;
        }
        Ok(file)
    }

    /// Returns whether the final entry is a reparse point that is not a link.
    #[cfg(windows)]
    fn is_filtered(&mut self) -> io::Result<bool> {
        if self.name().is_none() || matches!(self.inspect()?, None | Some(EntryKind::Symlink)) {
            return Ok(false);
        }
        let metadata: Metadata = self.metadata()?;
        Ok(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }

    /// Opens a reparse point that is not a link through its filter.
    ///
    /// The open is relative to `entry`, a handle of that object, without a name, so a host process
    /// that replaces the entry, even with a link, cannot redirect it. Nor can it by making a link
    /// or junction of that object in place: the system does not follow it on such an open, which
    /// fails the same way whatever the target and is reported as a link without inspecting the
    /// entry again. The result must still be that object, in case a filter redirects the open.
    #[cfg(windows)]
    fn open_filtered(entry: &File, access: u32, kind: u32) -> io::Result<File> {
        match sys::create(entry, None, access, FILE_OPEN, kind) {
            Ok(file) if sys::file_id(&file)? != sys::file_id(entry)? => {
                Err(super::too_many_links())
            },
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_INVALID_REPARSE_DATA | ERROR_REPARSE_POINT_ENCOUNTERED)
                ) =>
            {
                Err(super::too_many_links())
            },
            result => result,
        }
    }
}

/// Whether `metadata` describes a reparse point that is not a link, which its filter must open.
#[cfg(windows)]
fn filtered(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && !metadata.file_type().is_symlink()
}
