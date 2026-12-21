//! The operations of the fence. Each one runs the checks in the parent
//! module first, then does the work on the real repo.

use super::attr::{attr, is_kind, kind_of};
use super::sys::{self, cstring, open_exact, read_folder, stat_at, Res};
use super::tables::Handle;
use super::{file_stamp, join, Fence, Place};
use crate::gitconfig;
use crate::policy::{in_git, valid_name};
use fuser::{Errno, FileAttr, FileHandle, FileType, INodeNo, RenameFlags, TimeOrNow};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// What a `setattr` request asks to change; `None` leaves a value as it is.
pub(super) struct Changes {
    pub(super) mode: Option<u32>,
    pub(super) uid: Option<u32>,
    pub(super) gid: Option<u32>,
    pub(super) size: Option<u64>,
    pub(super) atime: Option<TimeOrNow>,
    pub(super) mtime: Option<TimeOrNow>,
}

/// The flags of an open request that may be passed on. Appending is done by
/// the kernel through offsets, and creation is decided here.
fn plain_flags(flags: i32) -> i32 {
    (flags & !(libc::O_NOFOLLOW | libc::O_CREAT | libc::O_EXCL | libc::O_APPEND | libc::O_NOCTTY)) | libc::O_CLOEXEC
}

impl Fence {
    pub(super) fn do_lookup(&self, parent: INodeNo, name: &OsStr) -> Res<FileAttr> {
        let place = self.place(parent, name, Errno::ENOENT)?;
        self.entry(parent, &place)
    }

    pub(super) fn do_forget(&self, ino: INodeNo, nlookup: u64) {
        self.tables().forget(ino.0, nlookup);
    }

    pub(super) fn do_getattr(&self, ino: INodeNo, fh: Option<FileHandle>) -> Res<FileAttr> {
        if let Some(Ok(handle)) = fh.map(|fh| self.handle(fh)) {
            if let Handle::File(file) = &*handle {
                return Ok(attr(&stat_at(file.as_raw_fd(), c"")?, ino.0));
            }
        }
        Ok(attr(&self.object(ino)?.stat, ino.0))
    }

    pub(super) fn do_setattr(&self, ino: INodeNo, changes: Changes, fh: Option<FileHandle>) -> Res<FileAttr> {
        let object = self.object(ino)?;
        self.writable(&object.rel)?;
        // A hidden folder opened up for a shown file stays as it is.
        if self
            .policy
            .shown_only(&object.rel, is_kind(&object.stat, libc::S_IFDIR))
        {
            return Err(Errno::EROFS);
        }
        if let Some(mode) = changes.mode {
            if is_kind(&object.stat, libc::S_IFLNK) {
                return Err(Errno::ENOTSUP);
            }
            sys::chmod(&object.fd, mode)?;
        }
        if changes.uid.is_some() || changes.gid.is_some() {
            sys::chown(&object.fd, changes.uid, changes.gid)?;
        }
        if let Some(size) = changes.size {
            let open = fh.and_then(|fh| self.file(fh).ok());
            match open.as_deref() {
                Some(Handle::File(file)) => file.set_len(size).map_err(Errno::from)?,
                _ => {
                    let fd = sys::reopen(&object.fd, libc::O_WRONLY | libc::O_CLOEXEC)?;
                    File::from(fd).set_len(size).map_err(Errno::from)?;
                }
            }
        }
        if changes.atime.is_some() || changes.mtime.is_some() {
            sys::set_times(&object.fd, changes.atime, changes.mtime)?;
        }
        Ok(attr(&stat_at(object.fd.as_raw_fd(), c"")?, ino.0))
    }

    pub(super) fn do_readlink(&self, ino: INodeNo) -> Res<Vec<u8>> {
        let object = self.object(ino)?;
        sys::read_link(&object.fd)
    }

    /// Make something new with `make`, then report it like a lookup.
    fn do_make(
        &self,
        parent: INodeNo,
        name: &OsStr,
        is_dir: bool,
        make: impl FnOnce(&Place) -> Res<()>,
    ) -> Res<FileAttr> {
        let place = self.new_place(parent, name)?;
        self.creatable(&place.rel, is_dir)?;
        make(&place)?;
        self.changed(&place.key);
        self.entry(parent, &place)
    }

    pub(super) fn do_mknod(&self, parent: INodeNo, name: &OsStr, mode: u32, umask: u32) -> Res<FileAttr> {
        let kind = mode as libc::mode_t & libc::S_IFMT;
        if ![libc::S_IFREG, libc::S_IFIFO, libc::S_IFSOCK, 0].contains(&kind) {
            return Err(Errno::EPERM);
        }
        let mode = (mode & !umask) as libc::mode_t;
        self.do_make(parent, name, false, |place| {
            sys::make_node(&place.folder, &place.c_name, mode)
        })
    }

    pub(super) fn do_mkdir(&self, parent: INodeNo, name: &OsStr, mode: u32, umask: u32) -> Res<FileAttr> {
        let mode = (mode & !umask) as libc::mode_t;
        self.do_make(parent, name, true, |place| {
            sys::make_folder(&place.folder, &place.c_name, mode)
        })
    }

    pub(super) fn do_symlink(&self, parent: INodeNo, link_name: &OsStr, target: &Path) -> Res<FileAttr> {
        let Ok(target) = CString::new(target.as_os_str().as_bytes()) else {
            return Err(Errno::EINVAL);
        };
        self.do_make(parent, link_name, false, |place| {
            // A link in `.git` could stand in for a folder that holds a config.
            if in_git(&place.rel) {
                return Err(Errno::EPERM);
            }
            sys::make_symlink(&target, &place.folder, &place.c_name)
        })
    }

    pub(super) fn do_remove(&self, parent: INodeNo, name: &OsStr, folder: bool) -> Res<()> {
        let place = self.place(parent, name, Errno::ENOENT)?;
        self.removable(&place)?;
        if folder && self.policy.holds_hidden(&place.rel) {
            return Err(Errno::ENOTEMPTY);
        }
        if folder && self.swap_for(&place.rel).is_none() {
            // A repo folder: what the swap storage keeps for it goes first.
            // If that still holds a swapped folder, this one is not empty.
            if let Some(beside) = self.beside(&place.folder_rel) {
                match sys::remove(&beside, &place.c_name, true) {
                    Err(error) if error.code() != libc::ENOENT => return Err(error),
                    _ => {}
                }
            }
        }
        sys::remove(&place.folder, &place.c_name, folder)?;
        self.tables().retire(parent.0, &place.name);
        self.changed(&place.key);
        Ok(())
    }

    pub(super) fn do_rename(
        &self,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
    ) -> Res<()> {
        if !(flags - RenameFlags::RENAME_NOREPLACE).is_empty() {
            return Err(Errno::EINVAL);
        }
        let from = self.place(parent, name, Errno::ENOENT)?;
        let stat = self.removable(&from)?;
        let is_dir = is_kind(&stat, libc::S_IFDIR);
        if is_dir && self.policy.holds_hidden(&from.rel) {
            return Err(Errno::EBUSY);
        }
        let to = self.new_place(new_parent, new_name)?;
        if self.swap_for(&from.rel).is_some() != self.swap_for(&to.rel).is_some() {
            // Between the repo and the sandbox's own storage: tools copy instead.
            return Err(Errno::EXDEV);
        }
        let plain_file = is_kind(&stat, libc::S_IFREG);
        if flags.is_empty()
            && plain_file
            && self.policy.own_git(&from.folder_rel) == Some(".git")
            && to.rel == format!("{}/config", from.folder_rel)
        {
            // How git saves its config: a finished file renamed onto it.
            self.replace_git_config(&from, &to)?;
            self.tables().renamed(parent.0, &from.name, new_parent.0, &to.name);
            self.changed(&from.key);
            return Ok(());
        }
        if in_git(&to.rel) && !plain_file {
            // A folder or link moved into place could bring a config or hooks
            // with it. git itself only moves folders of refs and their logs.
            let refs = self
                .policy
                .own_git(&to.rel)
                .is_some_and(|inner| inner.starts_with(".git/refs/") || inner.starts_with(".git/logs/"));
            if !(is_dir && refs && in_git(&from.rel)) {
                return Err(Errno::EPERM);
            }
        }
        self.creatable(&to.rel, is_dir)?;
        if self.names(&to.key, &to.folder)?.contains(&to.name) {
            // Replacing that exact name: it must not be a hidden file under a plain name.
            let existing = stat_at(to.folder.as_raw_fd(), &to.c_name)?;
            if self.is_hidden(&to.rel, &existing) {
                return Err(Errno::EACCES);
            }
            sys::rename(&from.folder, &from.c_name, &to.folder, &to.c_name, flags.bits())?;
        } else if from.folder_rel == to.folder_rel && from.name.to_lowercase() == to.name.to_lowercase() {
            // Another spelling of its own name. Linux sees both names as one
            // file and would do nothing, so go through a temporary name.
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos();
            let temporary = cstring(&format!(".file-fence-rename-{}-{nanos}", std::process::id()))?;
            let no_replace = RenameFlags::RENAME_NOREPLACE.bits();
            sys::rename(&from.folder, &from.c_name, &from.folder, &temporary, no_replace)?;
            if let Err(error) = sys::rename(&from.folder, &temporary, &to.folder, &to.c_name, no_replace) {
                // Put it back. If that fails too, the first error is the one to report.
                let _ = sys::rename(&from.folder, &temporary, &from.folder, &from.c_name, no_replace);
                return Err(error);
            }
        } else {
            // A new name. If the Mac has something under it anyway, it is
            // another spelling of an existing file: refuse.
            if stat_at(to.folder.as_raw_fd(), &to.c_name).is_ok() {
                return Err(Errno::EACCES);
            }
            sys::rename(&from.folder, &from.c_name, &to.folder, &to.c_name, flags.bits())?;
        }
        if is_dir && self.swap_for(&from.rel).is_none() {
            // A repo folder moved: what the swap storage keeps for it follows.
            // Best effort: if it cannot, the swapped folders in it start empty.
            if let (Some(swap), Some(beside)) = (&self.swap, self.beside(&from.folder_rel)) {
                if stat_at(beside.as_raw_fd(), &from.c_name).is_ok() && sys::make_folders(swap, &to.folder_rel).is_ok()
                {
                    if let Ok(target) = sys::open_folder(swap.as_raw_fd(), &to.folder_rel) {
                        let _ = sys::rename(&beside, &from.c_name, &target, &to.c_name, 0);
                    }
                }
            }
        }
        self.tables().renamed(parent.0, &from.name, new_parent.0, &to.name);
        Ok(())
    }

    /// Replace `.git/config` (`to`) with the file `from`, if `gitconfig`
    /// accepts the change. What is installed is a copy made here, so the
    /// agent cannot alter it through a handle it kept on its own file.
    fn replace_git_config(&self, from: &Place, to: &Place) -> Res<()> {
        let read = |folder: &OwnedFd, name: &std::ffi::CStr| -> Res<(String, libc::stat)> {
            let exact = open_exact(folder.as_raw_fd(), name)?;
            let stat = stat_at(exact.as_raw_fd(), c"")?;
            if !is_kind(&stat, libc::S_IFREG) || stat.st_size > 1 << 20 {
                return Err(Errno::EACCES);
            }
            let mut text = String::new();
            File::from(sys::reopen(&exact, libc::O_RDONLY | libc::O_CLOEXEC)?)
                .read_to_string(&mut text)
                .map_err(|_| Errno::EACCES)?;
            Ok((text, stat))
        };
        let (new, _) = read(&from.folder, &from.c_name)?;
        let (old, old_stat) = read(&to.folder, &to.c_name)?;
        if !gitconfig::change_allowed(&old, &new) {
            return Err(Errno::EACCES);
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        let temporary = cstring(&format!(".file-fence-config-{}-{nanos}", std::process::id()))?;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mode = (old_stat.st_mode & 0o777) as u32;
        let copy = sys::create_file(to.folder.as_raw_fd(), &temporary, flags, mode)?;
        let installed = File::from(copy)
            .write_all(new.as_bytes())
            .map_err(Errno::from)
            .and_then(|()| sys::rename(&to.folder, &temporary, &to.folder, &to.c_name, 0));
        if let Err(error) = installed {
            let _ = sys::remove(&to.folder, &temporary, false);
            return Err(error);
        }
        // The agent's file has served its purpose; to git this was a rename.
        sys::remove(&from.folder, &from.c_name, false)
    }

    pub(super) fn do_open(&self, ino: INodeNo, flags: i32) -> Res<FileHandle> {
        let object = self.object(ino)?;
        if is_kind(&object.stat, libc::S_IFDIR) {
            return Err(Errno::EISDIR);
        }
        if flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0 {
            self.writable(&object.rel)?;
        }
        let fd = sys::reopen(&object.fd, plain_flags(flags))?;
        let handle = self.tables().add_handle(Handle::File(File::from(fd)));
        if self.policy.shown_only(&object.rel, false) {
            // Every read through this handle is checked against the file as it is now.
            self.guarded().insert(handle.0, file_stamp(&object.stat));
        }
        Ok(handle)
    }

    pub(super) fn do_create(
        &self,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        flags: i32,
    ) -> Res<(FileAttr, FileHandle)> {
        let place = self.new_place(parent, name)?;
        self.creatable(&place.rel, false)?;
        let fd = if self.names(&place.key, &place.folder)?.contains(&place.name) {
            // It exists under exactly this name: open that file.
            if flags & libc::O_EXCL != 0 {
                return Err(Errno::EEXIST);
            }
            let exact = open_exact(place.folder.as_raw_fd(), &place.c_name)?;
            let stat = stat_at(exact.as_raw_fd(), c"")?;
            if self.is_hidden(&place.rel, &stat) {
                return Err(Errno::EACCES);
            }
            if !is_kind(&stat, libc::S_IFREG) {
                return Err(Errno::EISDIR);
            }
            sys::reopen(&exact, plain_flags(flags))?
        } else {
            // It must be new. If the Mac says it exists after all, the name is
            // another spelling of an existing file: refuse.
            let flags = plain_flags(flags) | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
            let fd = sys::create_file(place.folder.as_raw_fd(), &place.c_name, flags, mode).map_err(|error| {
                if error.code() == libc::EEXIST {
                    Errno::EACCES
                } else {
                    error
                }
            })?;
            self.changed(&place.key);
            fd
        };
        let stat = stat_at(fd.as_raw_fd(), c"")?;
        let ino = self.tables().intern(parent.0, &place.name);
        let handle = self.tables().add_handle(Handle::File(File::from(fd)));
        Ok((attr(&stat, ino), handle))
    }

    pub(super) fn do_opendir(&self, ino: INodeNo) -> Res<FileHandle> {
        let object = self.object(ino)?;
        let mut entries = vec![
            (".".to_string(), FileType::Directory),
            ("..".to_string(), FileType::Directory),
        ];
        let in_swap = self.swap_for(&object.rel).is_some();
        if !in_swap {
            // The swapped names that exist for this repo folder.
            if let Some(beside) = self.beside(&object.rel) {
                for (name, _) in read_folder(beside.as_raw_fd())? {
                    let Ok(name) = String::from_utf8(name) else {
                        continue;
                    };
                    if !valid_name(&name) || self.swap_for(&join(&object.rel, &name)).is_none() {
                        continue;
                    }
                    if let Ok(stat) = stat_at(beside.as_raw_fd(), &cstring(&name)?) {
                        entries.push((name, kind_of(stat.st_mode)));
                    }
                }
            }
        }
        for (name, kind) in read_folder(object.fd.as_raw_fd())? {
            let Ok(name) = String::from_utf8(name) else {
                continue;
            };
            if !valid_name(&name) {
                continue;
            }
            let mode = match kind {
                libc::DT_DIR => libc::S_IFDIR,
                libc::DT_LNK => libc::S_IFLNK,
                libc::DT_REG => libc::S_IFREG,
                libc::DT_FIFO => libc::S_IFIFO,
                libc::DT_SOCK => libc::S_IFSOCK,
                _ => match stat_at(object.fd.as_raw_fd(), &cstring(&name)?) {
                    Ok(stat) => stat.st_mode & libc::S_IFMT,
                    Err(_) => continue,
                },
            };
            let rel = join(&object.rel, &name);
            let is_dir = mode == libc::S_IFDIR;
            if self.policy.is_hidden(&rel, is_dir) {
                continue;
            }
            if !in_swap && self.swap_for(&rel).is_some() {
                // The Mac's copy of a swapped folder is never shown.
                continue;
            }
            if self.policy.shown_only(&rel, is_dir) {
                // Listed only while it is what was checked at the start.
                match stat_at(object.fd.as_raw_fd(), &cstring(&name)?) {
                    Ok(stat) if !self.is_hidden(&rel, &stat) => {}
                    _ => continue,
                }
            }
            entries.push((name, kind_of(mode)));
        }
        Ok(self.tables().add_handle(Handle::Folder(entries)))
    }

    /// The open folder behind a handle. Its entries are in `Handle::Folder`.
    pub(super) fn do_readdir(&self, fh: FileHandle) -> Res<Arc<Handle>> {
        let handle = self.handle(fh)?;
        match *handle {
            Handle::Folder(_) => Ok(handle),
            Handle::File(_) => Err(Errno::ENOTDIR),
        }
    }

    pub(super) fn do_read(&self, fh: FileHandle, offset: u64, size: u32) -> Res<Vec<u8>> {
        let handle = self.file(fh)?;
        let Handle::File(file) = &*handle else {
            return Err(Errno::EBADF);
        };
        let mut data = vec![0u8; size as usize];
        let mut filled = 0;
        while filled < data.len() {
            match file.read_at(&mut data[filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(Errno::from(error)),
            }
        }
        data.truncate(filled);
        // A shown file that changed on the Mac since it was checked may hold
        // a secret by now. Checked after the read, so a change during it counts.
        let expected = self.guarded().get(&fh.0).copied();
        if let Some(expected) = expected {
            if file_stamp(&stat_at(file.as_raw_fd(), c"")?) != expected {
                return Err(Errno::EACCES);
            }
        }
        Ok(data)
    }

    pub(super) fn do_write(&self, fh: FileHandle, offset: u64, data: &[u8]) -> Res<()> {
        self.file(fh).and_then(|handle| match &*handle {
            Handle::File(file) => file.write_all_at(data, offset).map_err(Errno::from),
            Handle::Folder(_) => Err(Errno::EBADF),
        })
    }

    pub(super) fn do_fsync(&self, fh: FileHandle, datasync: bool) -> Res<()> {
        self.file(fh).and_then(|handle| match &*handle {
            Handle::File(file) if datasync => file.sync_data().map_err(Errno::from),
            Handle::File(file) => file.sync_all().map_err(Errno::from),
            Handle::Folder(_) => Err(Errno::EBADF),
        })
    }

    /// Close an open file or folder.
    pub(super) fn do_release(&self, fh: FileHandle) {
        self.guarded().remove(&fh.0);
        self.tables().release(fh);
    }

    pub(super) fn do_statfs(&self) -> Res<libc::statvfs> {
        sys::disk_usage(&self.root)
    }

    /// The kernel checks permissions itself (default_permissions); this only
    /// says whether the node is there.
    pub(super) fn do_access(&self, ino: INodeNo) -> Res<()> {
        self.object(ino).map(|_| ())
    }
}
