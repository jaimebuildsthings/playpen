//! The system calls the fence makes on the real repo, behind safe functions.
//!
//! Nothing here follows a symlink found in the repo. A path through
//! `/proc/self/fd` is used where a call needs a path: it names exactly the
//! file a handle refers to.
//!
//! Every function is sound for any argument: a bad handle or name is an error
//! from the kernel, never undefined behaviour.

use fuser::{Errno, TimeOrNow};
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::UNIX_EPOCH;

pub(super) type Res<T> = Result<T, Errno>;

pub(super) fn last_error() -> Errno {
    Errno::from(std::io::Error::last_os_error())
}

pub(super) fn cstring(text: &str) -> Res<CString> {
    CString::new(text).map_err(|_| Errno::EINVAL)
}

fn owned(fd: libc::c_int) -> Res<OwnedFd> {
    if fd < 0 {
        Err(last_error())
    } else {
        // SAFETY: the kernel just returned `fd` as a new handle, so it is
        // open and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn done(result: libc::c_int) -> Res<()> {
    if result < 0 {
        Err(last_error())
    } else {
        Ok(())
    }
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;

/// Open a folder below `root` without following any symlink on the way.
pub(super) fn open_folder(root: RawFd, rel: &str) -> Res<OwnedFd> {
    let path = cstring(if rel.is_empty() { "." } else { rel })?;
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        mode: 0,
        resolve: RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
    };
    // SAFETY: `path` is NUL-terminated, and `how` has the layout of the
    // kernel's `struct open_how` and the size passed with it. Both outlive
    // the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root,
            path.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    owned(fd as libc::c_int)
}

/// Make the folders of `rel` below `root`, those that are missing, never
/// through a symlink.
pub(super) fn make_folders(root: &OwnedFd, rel: &str) -> Res<()> {
    let mut at = open_folder(root.as_raw_fd(), "")?;
    for part in rel.split('/').filter(|part| !part.is_empty()) {
        match make_folder(&at, &cstring(part)?, 0o755) {
            Err(error) if error.code() != libc::EEXIST => return Err(error),
            _ => {}
        }
        at = open_folder(at.as_raw_fd(), part)?;
    }
    Ok(())
}

/// Information about `name` in `folder`, or about `folder` itself for "".
/// A symlink is described, never followed.
pub(super) fn stat_at(folder: RawFd, name: &CStr) -> Res<libc::stat> {
    // SAFETY: `stat` is plain numbers; all zeroes is a valid value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let flags = libc::AT_SYMLINK_NOFOLLOW | if name.is_empty() { libc::AT_EMPTY_PATH } else { 0 };
    // SAFETY: `name` is NUL-terminated and `stat` is writable, for the whole call.
    done(unsafe { libc::fstatat(folder, name.as_ptr(), &mut stat, flags) })?;
    Ok(stat)
}

/// A handle on one exact file or folder, usable only to name it.
pub(super) fn open_exact(folder: RawFd, name: &CStr) -> Res<OwnedFd> {
    // SAFETY: `name` is NUL-terminated and outlives the call.
    owned(unsafe { libc::openat(folder, name.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) })
}

/// A path that names exactly what `fd` refers to.
fn proc_path(fd: &OwnedFd) -> CString {
    CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd())).expect("a path made of a number has no NUL byte")
}

/// Open what `fd` refers to for reading or writing, as `flags` say.
pub(super) fn reopen(fd: &OwnedFd, flags: i32) -> Res<OwnedFd> {
    let path = proc_path(fd);
    // SAFETY: `path` is NUL-terminated and outlives the call.
    owned(unsafe { libc::open(path.as_ptr(), flags) })
}

/// Create `name` in `folder` and open it. `flags` must include `O_CREAT`.
pub(super) fn create_file(folder: RawFd, name: &CStr, flags: i32, mode: u32) -> Res<OwnedFd> {
    // SAFETY: `name` is NUL-terminated and outlives the call.
    owned(unsafe { libc::openat(folder, name.as_ptr(), flags, mode as libc::c_uint) })
}

/// The names in a folder with their types, without `.` and `..`.
pub(super) fn read_folder(folder: RawFd) -> Res<Vec<(Vec<u8>, u8)>> {
    // SAFETY: the path is a NUL-terminated literal.
    let fd = unsafe {
        libc::openat(
            folder,
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(last_error());
    }
    // SAFETY: `fd` was just opened and is owned here. On success the stream
    // owns it.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        let error = last_error();
        // SAFETY: `fdopendir` failed, so `fd` is still owned here; it is
        // closed once.
        unsafe { libc::close(fd) };
        return Err(error);
    }
    let mut names = Vec::new();
    loop {
        // A null entry means the end or a failure; only the error number,
        // cleared first, tells them apart.
        // SAFETY: the error number is this thread's own. `stream` is open
        // and used by this thread only.
        let entry = unsafe {
            *libc::__errno_location() = 0;
            libc::readdir(stream)
        };
        if entry.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error().is_some_and(|code| code != 0) {
                // SAFETY: `stream` is open and not used again.
                unsafe { libc::closedir(stream) };
                return Err(Errno::from(error));
            }
            break;
        }
        // SAFETY: `entry` is not null and stays valid until the next call on
        // `stream`; its name is NUL-terminated and copied before then.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            // SAFETY: as above, `entry` is still valid.
            names.push((name.to_vec(), unsafe { (*entry).d_type }));
        }
    }
    // SAFETY: `stream` is open and not used again; this also closes `fd`.
    unsafe { libc::closedir(stream) };
    Ok(names)
}

/// Set the permission bits of what `fd` refers to.
pub(super) fn chmod(fd: &OwnedFd, mode: u32) -> Res<()> {
    let path = proc_path(fd);
    // SAFETY: `path` is NUL-terminated and outlives the call.
    done(unsafe { libc::chmod(path.as_ptr(), (mode & 0o7777) as libc::mode_t) })
}

/// Set the owner or the group of what `fd` refers to; `None` leaves one as it is.
pub(super) fn chown(fd: &OwnedFd, uid: Option<u32>, gid: Option<u32>) -> Res<()> {
    let flags = libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: the path is a NUL-terminated literal.
    done(unsafe {
        libc::fchownat(
            fd.as_raw_fd(),
            c"".as_ptr(),
            uid.unwrap_or(u32::MAX),
            gid.unwrap_or(u32::MAX),
            flags,
        )
    })
}

/// Set the access and modification times of what `fd` refers to; `None` leaves one as it is.
pub(super) fn set_times(fd: &OwnedFd, atime: Option<TimeOrNow>, mtime: Option<TimeOrNow>) -> Res<()> {
    let spec = |when: Option<TimeOrNow>| {
        // SAFETY: `timespec` is plain numbers; all zeroes is a valid value.
        let mut spec: libc::timespec = unsafe { std::mem::zeroed() };
        match when {
            None => spec.tv_nsec = libc::UTIME_OMIT,
            Some(TimeOrNow::Now) => spec.tv_nsec = libc::UTIME_NOW,
            Some(TimeOrNow::SpecificTime(time)) => {
                let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
                spec.tv_sec = since.as_secs() as _;
                spec.tv_nsec = since.subsec_nanos() as _;
            }
        }
        spec
    };
    let times = [spec(atime), spec(mtime)];
    let path = proc_path(fd);
    // SAFETY: `path` is NUL-terminated and `times` holds the two entries the
    // call reads; both outlive it.
    done(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) })
}

/// Where the symlink `fd` refers to points.
pub(super) fn read_link(fd: &OwnedFd) -> Res<Vec<u8>> {
    let mut target = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: the path is a NUL-terminated literal, and `target` is writable
    // for the length passed with it.
    let length = unsafe { libc::readlinkat(fd.as_raw_fd(), c"".as_ptr(), target.as_mut_ptr().cast(), target.len()) };
    if length < 0 {
        return Err(last_error());
    }
    target.truncate(length as usize);
    Ok(target)
}

/// Remove `name` from `folder`: a folder if `is_folder`, anything else if not.
pub(super) fn remove(folder: &OwnedFd, name: &CStr, is_folder: bool) -> Res<()> {
    let flags = if is_folder { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `name` is NUL-terminated and outlives the call.
    done(unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) })
}

/// Rename with `renameat2`.
pub(super) fn rename(
    from_folder: &OwnedFd,
    from_name: &CStr,
    to_folder: &OwnedFd,
    to_name: &CStr,
    flags: u32,
) -> Res<()> {
    // SAFETY: both names are NUL-terminated and outlive the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from_folder.as_raw_fd(),
            from_name.as_ptr(),
            to_folder.as_raw_fd(),
            to_name.as_ptr(),
            flags,
        )
    };
    done(result as libc::c_int)
}

/// Create a plain file, pipe or socket called `name` in `folder`.
pub(super) fn make_node(folder: &OwnedFd, name: &CStr, mode: libc::mode_t) -> Res<()> {
    // SAFETY: `name` is NUL-terminated and outlives the call.
    done(unsafe { libc::mknodat(folder.as_raw_fd(), name.as_ptr(), mode, 0) })
}

/// Create a folder called `name` in `folder`.
pub(super) fn make_folder(folder: &OwnedFd, name: &CStr, mode: libc::mode_t) -> Res<()> {
    // SAFETY: `name` is NUL-terminated and outlives the call.
    done(unsafe { libc::mkdirat(folder.as_raw_fd(), name.as_ptr(), mode) })
}

/// Create a symlink called `name` in `folder` that points at `target`.
pub(super) fn make_symlink(target: &CStr, folder: &OwnedFd, name: &CStr) -> Res<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    done(unsafe { libc::symlinkat(target.as_ptr(), folder.as_raw_fd(), name.as_ptr()) })
}

/// Size and free space of the disk `fd` is on.
pub(super) fn disk_usage(fd: &OwnedFd) -> Res<libc::statvfs> {
    // SAFETY: `statvfs` is plain numbers; all zeroes is a valid value.
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable for the whole call.
    done(unsafe { libc::fstatvfs(fd.as_raw_fd(), &mut info) })?;
    Ok(info)
}
