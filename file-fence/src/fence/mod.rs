//! The filesystem served at /workspace. Every request is checked against the
//! policy and then carried out on the real repo, which only this process can
//! reach.
//!
//! Three rules hold for every path:
//!   - a name must be spelled exactly as the real folder lists it, so another
//!     capitalisation of a name does not exist here even if the Mac accepts it;
//!   - no part of a path is ever followed through a symlink by this process;
//!   - a hidden file is refused by name and by identity (device and inode).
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

use crate::policy::{valid_name, Policy};
use attr::{attr, identity, is_kind};
use fuser::{Errno, FileAttr, FileHandle, INodeNo};
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};
use sys::{cstring, open_exact, open_folder, read_folder, stat_at, Res};
use tables::{Handle, Stamp, Tables};

pub(crate) struct Fence {
    root: OwnedFd,
    policy: Policy,
    /// Files and folders hidden when the run started, by device and inode,
    /// so that no other name for them works either.
    hidden_ids: HashSet<(u64, u64)>,
    tables: Mutex<Tables>,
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
    pub(crate) fn new(root: OwnedFd, policy: Policy, hidden: &[String]) -> Fence {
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
            policy,
            hidden_ids,
            tables: Mutex::new(Tables::new()),
        }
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
        self.policy.is_hidden(rel, is_kind(stat, libc::S_IFDIR)) || self.hidden_ids.contains(&identity(stat))
    }

    /// An existing node, checked again: it may have changed since it was looked up.
    fn object(&self, ino: INodeNo) -> Res<Object> {
        let rel = self.tables().rel_of(ino.0)?;
        let fd = if rel.is_empty() {
            open_folder(self.root.as_raw_fd(), "")?
        } else {
            let (folder, name) = split(&rel);
            let folder = open_folder(self.root.as_raw_fd(), folder)?;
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
        let name = name.to_str().filter(|name| valid_name(name)).ok_or(missing)?;
        let folder_rel = self.tables().rel_of(parent.0)?;
        let folder = open_folder(self.root.as_raw_fd(), &folder_rel)?;
        Ok(Place {
            folder,
            rel: join(&folder_rel, name),
            folder_rel,
            name: name.to_string(),
            c_name: cstring(name)?,
        })
    }

    /// An existing, visible name. The listing is checked before the Mac is
    /// asked about the name: asking about another spelling of a real name
    /// would make the VM remember that spelling as a second name for the file.
    fn exact(&self, place: &Place) -> Res<libc::stat> {
        if !self.names(&place.folder_rel, &place.folder)?.contains(&place.name) {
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

    /// Refuse to change what git rules keep shut: see `Policy::locked`.
    fn writable(&self, rel: &str) -> Res<()> {
        if self.policy.locked(rel) {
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
