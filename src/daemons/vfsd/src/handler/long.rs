// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::error::{
    build_error,
    fat32_to_error_code,
};
use ::sys::{
    error::ErrorCode,
    ipc::{
        Message,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::sysapi::{
    sys_stat::stat,
    sys_statvfs::FileSystemStatistics,
};
use ::syscall::{
    SystemCallMessage,
    dirent::message::{
        GetDirectoryEntriesRequest,
        GetDirectoryEntriesResponse,
    },
    fcntl::message::{
        OpenAtResponse,
        RenameAtResponse,
        UnlinkAtResponse,
    },
    message::MessagePartitioner,
    sys::{
        stat::message::{
            FileChmodAtRequest,
            FileChmodAtResponse,
            FileStatAtResponse,
            FileStatRequest,
            MakeDirectoryAtResponse,
            UpdateFileAccessTimeAtRequest,
            UpdateFileAccessTimeAtResponse,
        },
        statvfs::message::{
            FileSystemStatRequest,
            FileSystemStatResponse,
        },
    },
    unistd::message::{
        ChangeDirectoryRequest,
        ChangeDirectoryResponse,
        FileAccessAtRequest,
        FileAccessAtResponse,
        FileChownAtRequest,
        FileChownAtResponse,
        GetCurrentWorkingDirectoryResponse,
        LinkAtRequest,
        ReadLinkAtRequest,
        SymbolicLinkAtRequest,
    },
};
use ::vfs::path::ResolvedPath;
use alloc::{
    vec,
    vec::Vec,
};

//==================================================================================================
// Long Response Handlers (single request, multi-part response)
//==================================================================================================

pub(crate) fn handle_fstat(source: ThreadIdentifier, msg: SystemCallMessage) -> Vec<Message> {
    let req: FileStatRequest = FileStatRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;

    let mut st = stat::default();
    match ::vfs::fd::vfs_fstat(fd, &mut st) {
        Ok(()) => {
            let response: FileStatAtResponse = FileStatAtResponse::new(st);
            match response.into_parts(source, ProcessIdentifier::VFSD, MessageType::Ipc) {
                Ok(parts) => parts,
                Err(e) => {
                    ::syslog::error!("handle_fstat(): into_parts failed (error={:?})", e);
                    vec![build_error(source, ErrorCode::IoErr)]
                },
            }
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_fstatvfs(source: ThreadIdentifier, msg: SystemCallMessage) -> Vec<Message> {
    let req: FileSystemStatRequest = FileSystemStatRequest::from_bytes(msg.payload);
    match ::vfs::fd::vfs_fstatvfs(req.fd) {
        Ok(stats) => build_statvfs_response(source, stats),
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

/// Builds the response parts that carry the statistics of a file system.
pub(crate) fn build_statvfs_response(
    source: ThreadIdentifier,
    stats: FileSystemStatistics,
) -> Vec<Message> {
    let response: FileSystemStatResponse = FileSystemStatResponse::new(stats);
    match response.into_parts(source, ProcessIdentifier::VFSD, MessageType::Ipc) {
        Ok(parts) => parts,
        Err(e) => {
            ::syslog::error!("build_statvfs_response(): into_parts failed (error={:?})", e);
            vec![build_error(source, ErrorCode::IoErr)]
        },
    }
}

pub(crate) fn handle_getcwd(source: ThreadIdentifier) -> Vec<Message> {
    match ::vfs::fd::vfs_getcwd() {
        Ok(cwd) => match GetCurrentWorkingDirectoryResponse::new(&cwd) {
            Ok(response) => {
                match response.into_parts(source, ProcessIdentifier::VFSD, MessageType::Ipc) {
                    Ok(parts) => parts,
                    Err(e) => {
                        ::syslog::error!("handle_getcwd(): into_parts failed (error={:?})", e);
                        vec![build_error(source, ErrorCode::IoErr)]
                    },
                }
            },
            Err(e) => {
                ::syslog::error!("handle_getcwd(): response creation failed (error={:?})", e);
                vec![build_error(source, ErrorCode::IoErr)]
            },
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_getdents(source: ThreadIdentifier, msg: SystemCallMessage) -> Vec<Message> {
    let req: GetDirectoryEntriesRequest = GetDirectoryEntriesRequest::from_bytes(msg.payload);
    let fd: i32 = req.fd;
    let count: usize = req.count as usize;

    match ::vfs::fd::vfs_getdents(fd, count) {
        Ok(entries) => {
            let response: GetDirectoryEntriesResponse = GetDirectoryEntriesResponse::new(entries);
            match response.into_parts(source, ProcessIdentifier::VFSD, MessageType::Ipc) {
                Ok(parts) => parts,
                Err(e) => {
                    ::syslog::error!("handle_getdents(): into_parts failed (error={:?})", e);
                    vec![build_error(source, ErrorCode::IoErr)]
                },
            }
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

//==================================================================================================
// Long Request Handlers (multi-part request, single or multi-part response)
//==================================================================================================

pub(crate) fn handle_openat(
    source: ThreadIdentifier,
    path: ResolvedPath,
    flags: i32,
) -> Vec<Message> {
    match ::vfs::fd::vfs_open_resolved(path, flags) {
        Ok(fd) => {
            let epoch: u64 = ::vfs::fd::vfs_current_generation();
            let (route, backend_fd): (u32, i32) = match ::vfs::fd::vfs_resolve(fd) {
                Some((::vfs::fd::VfsRoute::Console, backend_fd)) => {
                    (OpenAtResponse::ROUTE_CONSOLE, backend_fd)
                },
                Some((::vfs::fd::VfsRoute::Terminal, backend_fd)) => {
                    (OpenAtResponse::ROUTE_TERMINAL, backend_fd)
                },
                Some((::vfs::fd::VfsRoute::Pty, backend_fd)) => {
                    (OpenAtResponse::ROUTE_PTY, backend_fd)
                },
                Some((::vfs::fd::VfsRoute::Socket, backend_fd)) => {
                    (OpenAtResponse::ROUTE_SOCKET, backend_fd)
                },
                Some((::vfs::fd::VfsRoute::Vfs, backend_fd)) => {
                    (OpenAtResponse::ROUTE_VFS, backend_fd)
                },
                None => (OpenAtResponse::ROUTE_VFS, fd),
            };
            vec![OpenAtResponse::build(
                source,
                fd,
                route,
                epoch,
                backend_fd,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_renameat(
    source: ThreadIdentifier,
    old_path: ResolvedPath,
    new_path: ResolvedPath,
) -> Vec<Message> {
    match ::vfs::fd::vfs_rename_resolved(old_path, new_path) {
        Ok(()) => {
            vec![RenameAtResponse::build(
                source,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_unlinkat(
    source: ThreadIdentifier,
    path: ResolvedPath,
    flags: i32,
) -> Vec<Message> {
    match ::vfs::fd::vfs_unlink_resolved(path, flags) {
        Ok(()) => {
            vec![UnlinkAtResponse::build(
                source,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_mkdirat(source: ThreadIdentifier, path: ResolvedPath) -> Vec<Message> {
    match ::vfs::fd::vfs_mkdir_resolved(path) {
        Ok(()) => {
            vec![MakeDirectoryAtResponse::build(
                source,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_fstatat(source: ThreadIdentifier, path: ResolvedPath) -> Vec<Message> {
    let mut st = stat::default();
    match ::vfs::fd::vfs_stat_resolved(path, &mut st) {
        Ok(()) => {
            let response: FileStatAtResponse = FileStatAtResponse::new(st);
            match response.into_parts(source, ProcessIdentifier::VFSD, MessageType::Ipc) {
                Ok(parts) => parts,
                Err(e) => {
                    ::syslog::error!("handle_fstatat(): into_parts failed (error={:?})", e);
                    vec![build_error(source, ErrorCode::IoErr)]
                },
            }
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_statvfs(source: ThreadIdentifier, path: ResolvedPath) -> Vec<Message> {
    match ::vfs::fd::vfs_statvfs_resolved(path) {
        Ok(stats) => build_statvfs_response(source, stats),
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_chdir(
    source: ThreadIdentifier,
    request: ChangeDirectoryRequest,
) -> Vec<Message> {
    match ::vfs::fd::vfs_chdir(&request.path) {
        Ok(()) => {
            vec![ChangeDirectoryResponse::build(
                source,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_faccessat(
    source: ThreadIdentifier,
    request: FileAccessAtRequest,
) -> Vec<Message> {
    match ::vfs::fd::vfs_accessat(request.dirfd, &request.path) {
        Ok(()) => {
            vec![FileAccessAtResponse::build(
                source,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_symlinkat(
    source: ThreadIdentifier,
    request: SymbolicLinkAtRequest,
) -> Vec<Message> {
    // Symbolic links are not supported by our VFS.
    ::syslog::trace!(
        "handle_symlinkat(): not supported (target={:?}, dirfd={}, linkpath={:?})",
        request.target,
        request.dirfd,
        request.linkpath
    );
    vec![build_error(source, ErrorCode::OperationNotSupported)]
}

pub(crate) fn handle_linkat(source: ThreadIdentifier, request: LinkAtRequest) -> Vec<Message> {
    // Hard links are not supported by our VFS.
    ::syslog::trace!(
        "handle_linkat(): not supported (olddirfd={}, oldpath={:?}, newdirfd={}, newpath={:?})",
        request.olddirfd,
        request.oldpath,
        request.newdirfd,
        request.newpath
    );
    vec![build_error(source, ErrorCode::OperationNotSupported)]
}

pub(crate) fn handle_readlinkat(
    source: ThreadIdentifier,
    request: ReadLinkAtRequest,
) -> Vec<Message> {
    // readlink is not supported by our VFS.
    ::syslog::trace!(
        "handle_readlinkat(): not supported (dirfd={}, path={:?})",
        request.dirfd,
        request.path
    );
    vec![build_error(source, ErrorCode::OperationNotSupported)]
}

pub(crate) fn handle_utimensat(
    source: ThreadIdentifier,
    request: UpdateFileAccessTimeAtRequest,
) -> Vec<Message> {
    match ::vfs::fd::vfs_utimensat(request.dirfd, &request.path, &request.times, request.flag) {
        Ok(()) => {
            vec![UpdateFileAccessTimeAtResponse::build(
                source,
                0,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_fchownat(
    source: ThreadIdentifier,
    request: FileChownAtRequest,
) -> Vec<Message> {
    match ::vfs::fd::vfs_fchownat(
        request.dirfd,
        &request.path,
        request.owner,
        request.group,
        request.flag,
    ) {
        Ok(()) => {
            vec![FileChownAtResponse::build(
                source,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}

pub(crate) fn handle_fchmodat(
    source: ThreadIdentifier,
    request: FileChmodAtRequest,
) -> Vec<Message> {
    match ::vfs::fd::vfs_fchmodat(request.dirfd, &request.path, request.mode, request.flag) {
        Ok(()) => {
            vec![FileChmodAtResponse::build(
                source,
                ProcessIdentifier::VFSD,
                MessageType::Ipc,
            )]
        },
        Err(e) => vec![build_error(source, fat32_to_error_code(&e))],
    }
}
