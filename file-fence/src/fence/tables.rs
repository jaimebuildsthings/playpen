//! What the fence remembers between requests: the names the kernel knows,
//! the open files and folders, and the last listing of each folder.

use super::sys::Res;
use fuser::{Errno, FileHandle, FileType};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::sync::Arc;

/// The node number of the repo root.
pub(super) const ROOT: u64 = 1;

/// One name the kernel knows: where it is, and how many references it holds.
struct Node {
    parent: u64,
    name: String,
    refs: u64,
    /// False once the name was removed or replaced.
    live: bool,
}

/// An open file, or the entries of an open folder as they were when it was opened.
pub(super) enum Handle {
    File(File),
    Folder(Vec<(String, FileType)>),
}

/// When a folder listing was read, to notice that it has changed.
pub(super) type Stamp = (u64, i64, i64, i64, i64);

pub(super) struct Tables {
    nodes: HashMap<u64, Node>,
    names: HashMap<(u64, String), u64>,
    next_node: u64,
    handles: HashMap<u64, Arc<Handle>>,
    next_handle: u64,
    listings: HashMap<String, (Stamp, Arc<HashSet<String>>)>,
}

impl Tables {
    pub(super) fn new() -> Tables {
        Tables {
            nodes: HashMap::new(),
            names: HashMap::new(),
            next_node: ROOT + 1,
            handles: HashMap::new(),
            next_handle: 1,
            listings: HashMap::new(),
        }
    }

    /// The path of a node from the repo root.
    pub(super) fn rel_of(&self, ino: u64) -> Res<String> {
        let mut parts = Vec::new();
        let mut current = ino;
        while current != ROOT {
            let node = self.nodes.get(&current).filter(|node| node.live).ok_or(Errno::ESTALE)?;
            parts.push(node.name.as_str());
            current = node.parent;
            if parts.len() > 4096 {
                return Err(Errno::ELOOP);
            }
        }
        parts.reverse();
        Ok(parts.join("/"))
    }

    /// The node for a name, counting one more reference from the kernel.
    pub(super) fn intern(&mut self, parent: u64, name: &str) -> u64 {
        let key = (parent, name.to_string());
        if let Some(&ino) = self.names.get(&key) {
            if let Some(node) = self.nodes.get_mut(&ino) {
                node.refs += 1;
                return ino;
            }
        }
        let ino = self.next_node;
        self.next_node += 1;
        self.nodes.insert(
            ino,
            Node {
                parent,
                name: name.to_string(),
                refs: 1,
                live: true,
            },
        );
        self.names.insert(key, ino);
        ino
    }

    /// Forget that a name exists (it was removed or replaced).
    pub(super) fn retire(&mut self, parent: u64, name: &str) {
        if let Some(ino) = self.names.remove(&(parent, name.to_string())) {
            if let Some(node) = self.nodes.get_mut(&ino) {
                node.live = false;
            }
        }
    }

    /// The kernel dropped `nlookup` references to a node.
    pub(super) fn forget(&mut self, ino: u64, nlookup: u64) {
        let Some(node) = self.nodes.get_mut(&ino) else {
            return;
        };
        node.refs = node.refs.saturating_sub(nlookup);
        if node.refs == 0 {
            let key = (node.parent, node.name.clone());
            self.nodes.remove(&ino);
            if self.names.get(&key) == Some(&ino) {
                self.names.remove(&key);
            }
        }
    }

    /// A name was moved, replacing whatever had the new name.
    pub(super) fn renamed(&mut self, parent: u64, name: &str, new_parent: u64, new_name: &str) {
        if let Some(replaced) = self.names.remove(&(new_parent, new_name.to_string())) {
            if let Some(node) = self.nodes.get_mut(&replaced) {
                node.live = false;
            }
        }
        if let Some(moved) = self.names.remove(&(parent, name.to_string())) {
            if let Some(node) = self.nodes.get_mut(&moved) {
                node.parent = new_parent;
                node.name = new_name.to_string();
                node.live = true;
            }
            self.names.insert((new_parent, new_name.to_string()), moved);
        }
        self.listings.clear();
    }

    pub(super) fn add_handle(&mut self, handle: Handle) -> FileHandle {
        let id = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(id, Arc::new(handle));
        FileHandle(id)
    }

    pub(super) fn handle(&self, fh: FileHandle) -> Res<Arc<Handle>> {
        self.handles.get(&fh.0).cloned().ok_or(Errno::EBADF)
    }

    pub(super) fn release(&mut self, fh: FileHandle) {
        self.handles.remove(&fh.0);
    }

    /// The names last read from a folder, if it still has the same stamp.
    pub(super) fn listing(&self, rel: &str, stamp: &Stamp) -> Option<Arc<HashSet<String>>> {
        let (seen, names) = self.listings.get(rel)?;
        (seen == stamp).then(|| names.clone())
    }

    pub(super) fn keep_listing(&mut self, rel: &str, stamp: Stamp, names: Arc<HashSet<String>>) {
        if self.listings.len() > 4096 {
            self.listings.clear();
        }
        self.listings.insert(rel.to_string(), (stamp, names));
    }

    pub(super) fn drop_listing(&mut self, rel: &str) {
        self.listings.remove(rel);
    }
}
