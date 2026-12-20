//! The filesystem served at /workspace. Every request is checked against the
//! policy and then carried out on the real repo, which only this process can
//! reach.
//!
//! Three rules hold for every path:
//!   - a name must be spelled exactly as the real folder lists it, so another
//!     capitalisation of a name does not exist here even if the Mac accepts it;
//!   - no part of a path is ever followed through a symlink by this process;
//!   - a hidden file is refused by name and by identity (device and inode);
//!   - a file shown by exception is read-only, and shown only while it is
//!     the file checked at the start, unchanged.
//!
//! This file holds the fence and the checks. The rest is split by job:
//!   - `ops`: the operations, each one checked and then carried out;
//!   - `fuse`: turns kernel requests into those operations and replies;
//!   - `tables`: what is remembered between requests;
//!   - `sys`: the system calls on the real repo;
//!   - `attr`: file information in the form the kernel wants.

mod attr;
mod fuse;
mod ops;
mod sys;
mod tables;
#[cfg(test)]
mod tests;

use crate::policy::{valid_name, Policy};
use attr::{attr, identity, is_kind};
use fuser::{Errno, FileAttr, FileHandle, INodeNo};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};
use sys::{cstring, open_exact, open_folder, read_folder, stat_at, Res};
use tables::{Handle, Stamp, Tables};

pub(crate) struct Fence {
    root: OwnedFd,
    /// The sandbox's own storage, for the folders the policy swaps: a path
    /// in one of them is the same path below this folder.
    swap: Option<OwnedFd>,
    policy: Policy,
    /// Files and folders hidden when the run started, by device and inode,
    /// so that no other name for them works either.
    hidden_ids: HashSet<(u64, u64)>,
    /// The files shown by exception, by path in lower case, as they were
    /// when their content was checked at the start.
    shown_files: HashMap<String, FileStamp>,
    /// The hidden folders opened up for them, by path in lower case.
    shown_dirs: HashMap<String, (u64, u64)>,
    /// The open handles on shown files: each read is checked against the stamp.
    guarded: Mutex<HashMap<u64, FileStamp>>,
    tables: Mutex<Tables>,
}

/// What tells a file from every other, and from itself once anything about
/// it changed: device, inode, size, and the times of the last change to its
/// content and to anything else.
type FileStamp = (u64, u64, i64, i64, i64, i64, i64);

fn file_stamp(stat: &libc::stat) -> FileStamp {
    (
        stat.st_dev as u64,
        stat.st_ino as u64,
        stat.st_size as i64,
        stat.st_mtime as i64,
        stat.st_mtime_nsec as i64,
        stat.st_ctime as i64,
        stat.st_ctime_nsec as i64,
    )
}

/// A stamp and an identity no file has: for a path named twice with different files.
const NO_FILE: FileStamp = (u64::MAX, u64::MAX, -1, -1, -1, -1, -1);
const NO_FOLDER: (u64, u64) = (u64::MAX, u64::MAX);

/// A larger file is not shown: it is read whole to be checked.
const SHOWN_LIMIT: u64 = 4 << 20;

/// The stamp of the regular file at `rel`, if it holds what `sha256` says
/// and did not change while it was read.
fn checked(root: &OwnedFd, rel: &str, sha256: &str) -> Option<FileStamp> {
    let (folder, name) = split(rel);
    let folder = open_folder(root.as_raw_fd(), folder).ok()?;
    let exact = open_exact(folder.as_raw_fd(), &cstring(name).ok()?).ok()?;
    let before = stat_at(exact.as_raw_fd(), c"").ok()?;
    if !is_kind(&before, libc::S_IFREG) || before.st_size as u64 > SHOWN_LIMIT {
        return None;
    }
    let mut content = Vec::new();
    File::from(sys::reopen(&exact, libc::O_RDONLY | libc::O_CLOEXEC).ok()?)
        .take(SHOWN_LIMIT + 1)
        .read_to_end(&mut content)
        .ok()?;
    let after = stat_at(exact.as_raw_fd(), c"").ok()?;
    let digest: String = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    (file_stamp(&before) == file_stamp(&after) && digest.eq_ignore_ascii_case(sha256)).then(|| file_stamp(&after))
}

/// An existing file or folder that passed every check.
struct Object {
    fd: OwnedFd,
    stat: libc::stat,
    rel: String,
}

/// A name in a folder, for creating, looking up or removing.
struct Place {
    folder: OwnedFd,
    folder_rel: String,
    /// What the folder's listing is remembered under: the repo and the
    /// swap storage both have a folder for one path.
    key: String,
    name: String,
    c_name: CString,
    rel: String,
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

fn split(rel: &str) -> (&str, &str) {
    rel.rsplit_once('/').unwrap_or(("", rel))
}

impl Fence {
    /// `root`: the real repo. `hidden`: paths hidden when the run started.
    /// `shown`: files to show by exception, each with the SHA-256 of what it
    /// must hold. One that holds something else by now stays hidden.
    /// `swap`: where the folders the policy swaps are kept.
    pub(crate) fn new(
        root: OwnedFd,
        swap: Option<OwnedFd>,
        policy: Policy,
        hidden: &[String],
        shown: &[(String, String)],
    ) -> Fence {
        let mut shown_files: HashMap<String, FileStamp> = HashMap::new();
        let mut shown_dirs: HashMap<String, (u64, u64)> = HashMap::new();
        for (rel, sha256) in shown {
            let rel = rel.trim_matches('/');
            let Some(stamp) = checked(&root, rel, sha256) else {
                continue;
            };
            // Two spellings of one path with different files behind them: neither is shown.
            shown_files
                .entry(rel.to_lowercase())
                .and_modify(|known| {
                    if *known != stamp {
                        *known = NO_FILE;
                    }
                })
                .or_insert(stamp);
            for (slash, _) in rel.match_indices('/') {
                let folder = &rel[..slash];
                let Ok(stat) = open_folder(root.as_raw_fd(), folder).and_then(|fd| stat_at(fd.as_raw_fd(), c"")) else {
                    continue;
                };
                let id = identity(&stat);
                shown_dirs
                    .entry(folder.to_lowercase())
                    .and_modify(|known| {
                        if *known != id {
                            *known = NO_FOLDER;
                        }
                    })
                    .or_insert(id);
            }
        }
        let mut hidden_ids = HashSet::new();
        for rel in hidden {
            let rel = rel.trim_matches('/');
            let (folder, name) = split(rel);
            let stat =
                open_folder(root.as_raw_fd(), folder).and_then(|folder| stat_at(folder.as_raw_fd(), &cstring(name)?));
            // A folder opened up for a shown file is listed as hidden too:
            // it is refused by name where that applies, not by identity.
            if let Ok(stat) = stat {
                if policy.is_hidden(rel, is_kind(&stat, libc::S_IFDIR)) {
                    hidden_ids.insert(identity(&stat));
                }
            }
        }
        Fence {
            root,
            swap,
            policy,
            hidden_ids,
            shown_files,
            shown_dirs,
            guarded: Mutex::new(HashMap::new()),
            tables: Mutex::new(Tables::new()),
        }
    }

    /// The swap storage, if this path is served from it.
    fn swap_for(&self, rel: &str) -> Option<&OwnedFd> {
        self.swap.as_ref().filter(|_| self.policy.swap_at(rel).is_some())
    }

    /// The real folder a path is found below: the repo or the swap storage.
    fn base(&self, rel: &str) -> std::os::fd::RawFd {
        self.swap_for(rel).unwrap_or(&self.root).as_raw_fd()
    }

    /// The same folder in the swap storage, if both exist there. For a repo
    /// folder: where its swapped folders are.
    fn beside(&self, folder_rel: &str) -> Option<OwnedFd> {
        open_folder(self.swap.as_ref()?.as_raw_fd(), folder_rel).ok()
    }

    /// The tables, locked. Never call this while a guard from it is alive.
    fn tables(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn handle(&self, fh: FileHandle) -> Res<Arc<Handle>> {
        self.tables().handle(fh)
    }

    fn file(&self, fh: FileHandle) -> Res<Arc<Handle>> {
        let handle = self.handle(fh)?;
        match *handle {
            Handle::File(_) => Ok(handle),
            Handle::Folder(_) => Err(Errno::EISDIR),
        }
    }

    /// The exact names in a folder, read again whenever the folder changes.
    fn names(&self, rel: &str, folder: &OwnedFd) -> Res<Arc<HashSet<String>>> {
        let stat = stat_at(folder.as_raw_fd(), c"")?;
        let stamp: Stamp = (
            stat.st_ino as u64,
            stat.st_mtime as i64,
            stat.st_mtime_nsec as i64,
            stat.st_ctime as i64,
            stat.st_ctime_nsec as i64,
        );
        let known = self.tables().listing(rel, &stamp);
        if let Some(names) = known {
            return Ok(names);
        }
        let names: HashSet<String> = read_folder(folder.as_raw_fd())?
            .into_iter()
            .filter_map(|(name, _)| String::from_utf8(name).ok())
            .collect();
        let names = Arc::new(names);
        self.tables().keep_listing(rel, stamp, names.clone());
        Ok(names)
    }

    /// A folder's listing is out of date: this process changed the folder.
    fn changed(&self, folder_rel: &str) {
        self.tables().drop_listing(folder_rel);
    }

    fn is_hidden(&self, rel: &str, stat: &libc::stat) -> bool {
        let is_dir = is_kind(stat, libc::S_IFDIR);
        if self.policy.is_hidden(rel, is_dir) || self.hidden_ids.contains(&identity(stat)) {
            return true;
        }
        if !self.policy.shown_only(rel, is_dir) {
            return false;
        }
        // Visible by exception only: it must still be what was checked at
        // the start. Anything else under that name is hidden.
        let key = rel.to_lowercase();
        if is_dir {
            self.shown_dirs.get(&key) != Some(&identity(stat))
        } else {
            self.shown_files.get(&key) != Some(&file_stamp(stat))
        }
    }

    /// The open handles on shown files, locked.
    fn guarded(&self) -> MutexGuard<'_, HashMap<u64, FileStamp>> {
        self.guarded.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// An existing node, checked again: it may have changed since it was looked up.
    fn object(&self, ino: INodeNo) -> Res<Object> {
        let rel = self.tables().rel_of(ino.0)?;
        let fd = if rel.is_empty() {
            open_folder(self.root.as_raw_fd(), "")?
        } else {
            let (folder, name) = split(&rel);
            let folder = open_folder(self.base(&rel), folder)?;
            open_exact(folder.as_raw_fd(), &cstring(name)?)?
        };
        let stat = stat_at(fd.as_raw_fd(), c"")?;
        if self.is_hidden(&rel, &stat) {
            return Err(Errno::ENOENT);
        }
        Ok(Object { fd, stat, rel })
    }

    /// A name in a folder. `missing` is the error for a name that can't exist here.
    fn place(&self, parent: INodeNo, name: &OsStr, missing: Errno) -> Res<Place> {
        self.place_in(parent, name, missing, false)
    }

    /// A name in a folder, for something new. A swapped folder may be new
    /// anywhere in the repo, so the way to it is made in the swap storage.
    fn new_place(&self, parent: INodeNo, name: &OsStr) -> Res<Place> {
        self.place_in(parent, name, Errno::EACCES, true)
    }

    fn place_in(&self, parent: INodeNo, name: &OsStr, missing: Errno, make_way: bool) -> Res<Place> {
        let name = name.to_str().filter(|name| valid_name(name)).ok_or(missing)?;
        let folder_rel = self.tables().rel_of(parent.0)?;
        let rel = join(&folder_rel, name);
        let (folder, key) = match self.swap_for(&rel) {
            None => (open_folder(self.root.as_raw_fd(), &folder_rel)?, folder_rel.clone()),
            Some(swap) => {
                // Only for a repo folder that is there and visible, and only
                // the part outside any swapped folder: the rest must exist.
                if make_way && self.policy.swap_at(&folder_rel).is_none() && !self.policy.is_hidden(&rel, true) {
                    open_folder(self.root.as_raw_fd(), &folder_rel)?;
                    sys::make_folders(swap, &folder_rel)?;
                }
                (open_folder(swap.as_raw_fd(), &folder_rel)?, format!("\0{folder_rel}"))
            }
        };
        Ok(Place {
            folder,
            rel,
            key,
            folder_rel,
            name: name.to_string(),
            c_name: cstring(name)?,
        })
    }

    /// An existing, visible name. The listing is checked before the Mac is
    /// asked about the name: asking about another spelling of a real name
    /// would make the VM remember that spelling as a second name for the file.
    fn exact(&self, place: &Place) -> Res<libc::stat> {
        if !self.names(&place.key, &place.folder)?.contains(&place.name) {
            return Err(Errno::ENOENT);
        }
        let stat = stat_at(place.folder.as_raw_fd(), &place.c_name)?;
        if self.is_hidden(&place.rel, &stat) {
            return Err(Errno::ENOENT);
        }
        Ok(stat)
    }

    /// The entry for an existing name, if the agent may see it.
    fn entry(&self, parent: INodeNo, place: &Place) -> Res<FileAttr> {
        let stat = self.exact(place)?;
        let ino = self.tables().intern(parent.0, &place.name);
        Ok(attr(&stat, ino))
    }

    /// Refuse to change what git rules keep shut (see `Policy::locked`), and
    /// a file shown by exception: that name is never changed, replaced,
    /// removed or created.
    fn writable(&self, rel: &str) -> Res<()> {
        if self.policy.locked(rel) || self.policy.shown_only(rel, false) {
            Err(Errno::EROFS)
        } else {
            Ok(())
        }
    }

    /// Refuse to create a name that would be hidden, or a `.git`.
    fn creatable(&self, rel: &str, is_dir: bool) -> Res<()> {
        self.writable(rel)?;
        if self.policy.is_hidden(rel, is_dir) {
            Err(Errno::EACCES)
        } else {
            Ok(())
        }
    }

    /// An existing name that may be removed or renamed.
    fn removable(&self, place: &Place) -> Res<libc::stat> {
        let stat = self.exact(place)?;
        self.writable(&place.rel)?;
        Ok(stat)
    }
}
