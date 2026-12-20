//! The fence's operations on a real folder, called as the kernel would call
//! them. Nothing is mounted, so these need no privileges.

use super::ops::Changes;
use super::*;
use fuser::RenameFlags;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const SECRET: &str = "FAKE-SECRET";

struct Repo {
    dir: PathBuf,
    fence: Fence,
}

/// A repo with a few secrets, then a fence over it.
fn repo(git_work: bool) -> Repo {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "file-fence-ops-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    for (file, text) in [
        (".env", SECRET),
        ("sub/server.pem", SECRET),
        ("sub/plain.txt", "plain"),
        ("store/values", SECRET),
        ("readme.md", "hello"),
        (".git/HEAD", "ref: refs/heads/main\n"),
        (".git/config", "[core]\n\tbare = false\n"),
        (".git/hooks/sample", ""),
        ("vendored/.git/config", "[core]\n"),
    ] {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::hard_link(dir.join(".env"), dir.join("second-name")).unwrap();
    let hidden = [
        ".env".to_string(),
        "store/values".to_string(),
        "sub/server.pem".to_string(),
    ];
    let policy = Policy::new(crate::rules::DEFAULT_PATTERNS, &hidden)
        .unwrap()
        .with_git_work(git_work);
    let root = OwnedFd::from(fs::File::open(&dir).unwrap());
    Repo {
        fence: Fence::new(root, None, policy, &hidden, &[]),
        dir,
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Repo {
    /// Look a path up one name at a time, as the kernel does.
    fn find(&self, rel: &str) -> Res<INodeNo> {
        let mut ino = INodeNo(tables::ROOT);
        for name in rel.split('/').filter(|name| !name.is_empty()) {
            ino = self.fence.do_lookup(ino, OsStr::new(name))?.ino;
        }
        Ok(ino)
    }

    /// The folder a path is in, and its last name.
    fn at<'a>(&self, rel: &'a str) -> (INodeNo, &'a OsStr) {
        let (folder, name) = split(rel);
        (self.find(folder).unwrap(), OsStr::new(name))
    }

    fn read(&self, rel: &str) -> Res<String> {
        let fh = self.fence.do_open(self.find(rel)?, libc::O_RDONLY)?;
        let data = self.fence.do_read(fh, 0, 4096)?;
        self.fence.do_release(fh);
        Ok(String::from_utf8(data).unwrap())
    }

    fn create(&self, rel: &str, text: &str) -> Res<()> {
        let (parent, name) = self.at(rel);
        let (_, fh) = self.fence.do_create(parent, name, 0o644, libc::O_WRONLY)?;
        self.fence.do_write(fh, 0, text.as_bytes())?;
        self.fence.do_release(fh);
        Ok(())
    }

    fn mkdir(&self, rel: &str) -> Res<()> {
        let (parent, name) = self.at(rel);
        self.fence.do_mkdir(parent, name, 0o755, 0o022).map(|_| ())
    }

    fn link(&self, target: &str, rel: &str) -> Res<()> {
        let (parent, name) = self.at(rel);
        self.fence.do_symlink(parent, name, Path::new(target)).map(|_| ())
    }

    fn rename(&self, from: &str, to: &str) -> Res<()> {
        let ((from, name), (to, new_name)) = (self.at(from), self.at(to));
        self.fence.do_rename(from, name, to, new_name, RenameFlags::empty())
    }

    fn remove(&self, rel: &str, folder: bool) -> Res<()> {
        let (parent, name) = self.at(rel);
        self.fence.do_remove(parent, name, folder)
    }

    fn list(&self, rel: &str) -> Vec<String> {
        let fh = self.fence.do_opendir(self.find(rel).unwrap()).unwrap();
        let handle = self.fence.do_readdir(fh).unwrap();
        let Handle::Folder(entries) = &*handle else {
            panic!("not a folder")
        };
        let mut names: Vec<String> = entries.iter().map(|(name, _)| name.clone()).collect();
        names.sort();
        names
    }

    fn on_disk(&self, rel: &str) -> String {
        fs::read_to_string(self.dir.join(rel)).unwrap()
    }
}

#[track_caller]
fn refused<T>(result: Res<T>, code: i32) {
    match result {
        Ok(_) => panic!("it was allowed"),
        Err(error) => assert_eq!(error.code(), code),
    }
}

fn no_changes() -> Changes {
    Changes {
        mode: None,
        uid: None,
        gid: None,
        size: None,
        atime: None,
        mtime: None,
    }
}

#[test]
fn a_hidden_file_does_not_exist() {
    let repo = repo(false);
    for rel in [".env", "sub/server.pem", "store/values"] {
        refused(repo.find(rel), libc::ENOENT);
        refused(repo.remove(rel, false), libc::ENOENT);
        refused(repo.rename(rel, "taken"), libc::ENOENT);
        assert_eq!(repo.on_disk(rel), SECRET);
    }
    // The second name of one is refused by identity, whatever it is called.
    refused(repo.read("second-name"), libc::ENOENT);
    refused(repo.rename("second-name", "taken"), libc::ENOENT);
    assert_eq!(repo.list("sub"), [".", "..", "plain.txt"]);
    assert!(!repo.list("").contains(&".env".to_string()));
}

#[test]
fn a_hidden_name_cannot_be_made_or_taken() {
    let repo = repo(false);
    for rel in [".env", ".ENV", "new.pem", "sub/credentials.json", "store/Values"] {
        refused(repo.create(rel, "mine"), libc::EACCES);
        refused(repo.link("readme.md", rel), libc::EACCES);
        refused(repo.rename("readme.md", rel), libc::EACCES);
    }
    refused(repo.mkdir("secrets"), libc::EACCES);
    refused(repo.create("second-name", "mine"), libc::EACCES);
    refused(repo.rename("readme.md", "second-name"), libc::EACCES);
    assert_eq!(repo.on_disk(".env"), SECRET);
    assert_eq!(repo.on_disk("store/values"), SECRET);
}

#[test]
fn a_folder_that_holds_a_secret_stays_where_it_is() {
    let repo = repo(false);
    refused(repo.rename("store", "moved"), libc::EBUSY);
    refused(repo.remove("store", true), libc::ENOTEMPTY);
    assert_eq!(repo.on_disk("store/values"), SECRET);
}

#[test]
fn a_file_that_became_secret_after_it_was_found_is_refused() {
    let repo = repo(false);
    let ino = repo.find("readme.md").unwrap();
    fs::remove_file(repo.dir.join("readme.md")).unwrap();
    fs::hard_link(repo.dir.join(".env"), repo.dir.join("readme.md")).unwrap();
    refused(repo.fence.do_open(ino, libc::O_RDONLY), libc::ENOENT);
    refused(repo.fence.do_access(ino), libc::ENOENT);
}

#[test]
fn no_symlink_is_followed() {
    let repo = repo(false);
    let outside = repo.dir.with_extension("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("plain.txt"), SECRET).unwrap();
    symlink(&outside, repo.dir.join("way-out")).unwrap();
    // The link itself is there, with nothing behind it.
    let link = repo.find("way-out").unwrap();
    assert_eq!(
        repo.fence.do_readlink(link).unwrap(),
        outside.to_str().unwrap().as_bytes()
    );
    assert!(repo.find("way-out/plain.txt").is_err());
    assert!(repo.fence.do_open(link, libc::O_RDONLY).is_err());
    // Nor is one that takes the place of a folder already looked up.
    let file = repo.find("sub/plain.txt").unwrap();
    fs::rename(repo.dir.join("sub"), repo.dir.join("sub-was")).unwrap();
    symlink(&outside, repo.dir.join("sub")).unwrap();
    assert!(repo.fence.do_open(file, libc::O_RDONLY).is_err());
    fs::remove_dir_all(outside).unwrap();
}

#[test]
fn git_folders_are_read_only() {
    let repo = repo(false);
    assert_eq!(repo.read(".git/HEAD").unwrap(), "ref: refs/heads/main\n");
    for rel in [".git/HEAD", ".git/config", "vendored/.git/config"] {
        let ino = repo.find(rel).unwrap();
        for flags in [libc::O_WRONLY, libc::O_RDWR, libc::O_RDONLY | libc::O_TRUNC] {
            refused(repo.fence.do_open(ino, flags), libc::EROFS);
        }
        let shorter = Changes {
            size: Some(0),
            ..no_changes()
        };
        refused(repo.fence.do_setattr(ino, shorter, None), libc::EROFS);
        refused(repo.remove(rel, false), libc::EROFS);
        refused(repo.rename(rel, "taken"), libc::EROFS);
        refused(repo.rename("readme.md", rel), libc::EROFS);
    }
    refused(repo.create(".git/new", ""), libc::EROFS);
    refused(repo.rename(".git", "old-git"), libc::EROFS);
    for planted in ["sub/.git", "sub/.GIT"] {
        refused(repo.mkdir(planted), libc::EROFS);
        refused(repo.create(planted, "gitdir: /elsewhere"), libc::EROFS);
        refused(repo.link("../vendored", planted), libc::EROFS);
        assert!(repo.rename("vendored", planted).is_err());
    }
}

#[test]
fn git_work_still_keeps_what_git_runs_shut() {
    let repo = repo(true);
    repo.create(".git/index", "").unwrap();
    refused(repo.create(".git/hooks/pre-commit", "evil"), libc::EROFS);
    refused(repo.create(".git/commondir", "/elsewhere"), libc::EROFS);
    let config = repo.find(".git/config").unwrap();
    refused(repo.fence.do_open(config, libc::O_WRONLY), libc::EROFS);
    refused(repo.remove(".git/config", false), libc::EROFS);
    refused(repo.link("../sub", ".git/refs"), libc::EPERM);
    // A folder could bring hooks or a config with it.
    repo.mkdir("modules").unwrap();
    refused(repo.rename("modules", ".git/modules"), libc::EPERM);
    let nested = repo.find("vendored/.git/config").unwrap();
    refused(repo.fence.do_open(nested, libc::O_WRONLY), libc::EROFS);
}

#[test]
fn the_git_config_takes_only_harmless_changes() {
    let repo = repo(true);
    let before = repo.on_disk(".git/config");
    let replace = |text: &str| {
        repo.create(".git/config.lock", text).unwrap();
        repo.rename(".git/config.lock", ".git/config")
    };
    refused(
        replace(&format!("{before}\tfsmonitor = /workspace/evil\n")),
        libc::EACCES,
    );
    assert_eq!(repo.on_disk(".git/config"), before);
    repo.remove(".git/config.lock", false).unwrap();
    // A link in place of the new file is not read.
    fs::write(repo.dir.join("evil"), "").unwrap();
    symlink("../evil", repo.dir.join(".git/config.lock")).unwrap();
    assert!(repo.rename(".git/config.lock", ".git/config").is_err());
    repo.remove(".git/config.lock", false).unwrap();

    let after = format!("{before}[branch \"work\"]\n\tremote = origin\n");
    // A handle kept on the lock file can't change what was installed.
    let (parent, name) = repo.at(".git/config.lock");
    let (_, kept) = repo.fence.do_create(parent, name, 0o644, libc::O_WRONLY).unwrap();
    repo.fence.do_write(kept, 0, after.as_bytes()).unwrap();
    repo.rename(".git/config.lock", ".git/config").unwrap();
    repo.fence.do_write(kept, 0, b"[alias]\n\tst = !evil\n").unwrap();
    assert_eq!(repo.on_disk(".git/config"), after);
    assert!(!repo.dir.join(".git/config.lock").exists());
    assert!(!fs::read_dir(repo.dir.join(".git"))
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with(".file-fence-")));
}

#[test]
fn only_plain_kinds_of_files_can_be_made() {
    let repo = repo(false);
    let root = INodeNo(tables::ROOT);
    let make = |name: &str, kind: libc::mode_t| repo.fence.do_mknod(root, OsStr::new(name), (kind | 0o644) as u32, 0);
    refused(make("disk", libc::S_IFBLK), libc::EPERM);
    refused(make("device", libc::S_IFCHR), libc::EPERM);
    refused(make(".env.local", libc::S_IFREG), libc::EACCES);
    make("pipe", libc::S_IFIFO).unwrap();
    refused(repo.create(".file-fence-config-1", ""), libc::EACCES);
}

#[test]
fn ordinary_work_reaches_the_real_files() {
    let repo = repo(false);
    repo.mkdir("src").unwrap();
    repo.create("src/a.rs", "fn a() {}").unwrap();
    assert_eq!(repo.read("src/a.rs").unwrap(), "fn a() {}");
    repo.rename("src/a.rs", "src/b.rs").unwrap();
    refused(repo.find("src/a.rs"), libc::ENOENT);
    repo.rename("src/b.rs", "src/B.rs").unwrap();
    assert_eq!(repo.on_disk("src/B.rs"), "fn a() {}");
    repo.rename("src/B.rs", "readme.md").unwrap();
    assert_eq!(repo.on_disk("readme.md"), "fn a() {}");

    let ino = repo.find("readme.md").unwrap();
    let changes = Changes {
        mode: Some(0o600),
        size: Some(2),
        ..no_changes()
    };
    let attr = repo.fence.do_setattr(ino, changes, None).unwrap();
    assert_eq!((attr.size, attr.perm), (2, 0o600));
    assert_eq!(repo.on_disk("readme.md"), "fn");
    let mode = fs::metadata(repo.dir.join("readme.md")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // Creating over an existing file opens it, unless it has to be new.
    let root = INodeNo(tables::ROOT);
    let name = OsStr::new("readme.md");
    refused(
        repo.fence.do_create(root, name, 0o644, libc::O_WRONLY | libc::O_EXCL),
        libc::EEXIST,
    );
    let (_, fh) = repo.fence.do_create(root, name, 0o644, libc::O_WRONLY).unwrap();
    repo.fence.do_write(fh, 2, b"!").unwrap();
    repo.fence.do_fsync(fh, false).unwrap();
    repo.fence.do_release(fh);
    refused(repo.fence.do_write(fh, 0, b"late"), libc::EBADF);
    assert_eq!(repo.on_disk("readme.md"), "fn!");

    repo.remove("src", true).unwrap();
    repo.remove("readme.md", false).unwrap();
    assert!(!repo.dir.join("src").exists() && !repo.dir.join("readme.md").exists());
    // The kernel may still hold the number of a removed file.
    refused(repo.fence.do_getattr(ino, None), libc::ESTALE);
    repo.fence.do_forget(ino, 100);
    refused(repo.fence.do_getattr(ino, None), libc::ESTALE);
}

#[test]
fn a_shown_file_is_read_only_and_hidden_again_once_it_changes() {
    let mut repo = repo(false);
    let hash = |text: &str| {
        let digest = Sha256::digest(text.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
    };
    let hidden = [".env".to_string(), "store/values".to_string()];
    let shown = [
        ("sub/server.pem".to_string(), hash(SECRET)),
        // Not what it held when it was checked.
        (".env".to_string(), hash("something else")),
    ];
    let names = shown.clone().map(|(name, _)| name);
    let policy = Policy::new(crate::rules::DEFAULT_PATTERNS, &hidden)
        .unwrap()
        .with_shown(&names);
    let root = OwnedFd::from(fs::File::open(&repo.dir).unwrap());
    repo.fence = Fence::new(root, None, policy, &hidden, &shown);

    refused(repo.find(".env"), libc::ENOENT);
    assert_eq!(repo.read("sub/server.pem").unwrap(), SECRET);
    let ino = repo.find("sub/server.pem").unwrap();
    refused(repo.fence.do_open(ino, libc::O_WRONLY), libc::EROFS);
    refused(repo.remove("sub/server.pem", false), libc::EROFS);
    refused(repo.rename("readme.md", "sub/server.pem"), libc::EROFS);

    // Changed on the Mac: neither its name nor an open handle shows the new content.
    let open = repo.fence.do_open(ino, libc::O_RDONLY).unwrap();
    fs::write(repo.dir.join("sub/server.pem"), "a new and longer secret").unwrap();
    refused(repo.fence.do_read(open, 0, 4096), libc::EACCES);
    refused(repo.fence.do_open(ino, libc::O_RDONLY), libc::ENOENT);
    assert_eq!(repo.list("sub"), [".", "..", "plain.txt"]);
}

#[test]
fn swapped_folders_come_from_the_sandboxes_own_storage() {
    let base = std::env::temp_dir().join(format!("file-fence-swap-{}", std::process::id()));
    let (dir, store) = (base.join("repo"), base.join("store"));
    for (file, text) in [
        ("node_modules/mac/index.js", "MAC"),
        ("web/node_modules/mac/index.js", "MAC"),
        ("web/package.json", "{}"),
        ("readme.md", "hello"),
    ] {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::create_dir_all(&store).unwrap();
    let policy = Policy::new(crate::rules::DEFAULT_PATTERNS, &[])
        .unwrap()
        .with_swapped(&["node_modules".to_string()]);
    let root = OwnedFd::from(fs::File::open(&dir).unwrap());
    let swap = OwnedFd::from(fs::File::open(&store).unwrap());
    let repo = Repo {
        fence: Fence::new(root, Some(swap), policy, &[], &[]),
        dir,
    };

    // The repo's own folders of that name are not there.
    refused(repo.find("node_modules"), libc::ENOENT);
    refused(repo.find("web/node_modules/mac"), libc::ENOENT);
    assert!(!repo.list("").contains(&"node_modules".to_string()));

    // What is made under that name lands in the storage, at the same path,
    // whatever it is called: packages ship files named like secrets.
    repo.mkdir("node_modules").unwrap();
    repo.mkdir("node_modules/pkg").unwrap();
    repo.create("node_modules/pkg/server.pem", "cert").unwrap();
    assert_eq!(repo.read("node_modules/pkg/server.pem").unwrap(), "cert");
    assert_eq!(
        fs::read_to_string(store.join("node_modules/pkg/server.pem")).unwrap(),
        "cert"
    );
    assert!(!repo.dir.join("node_modules/pkg").exists());
    assert_eq!(repo.on_disk("node_modules/mac/index.js"), "MAC");
    repo.mkdir("web/node_modules").unwrap();
    assert!(store.join("web/node_modules").is_dir());
    let listed = |rel: &str| {
        repo.list(rel)
            .into_iter()
            .filter(|name| name != "." && name != "..")
            .collect::<Vec<_>>()
    };
    assert_eq!(listed("web"), ["node_modules", "package.json"]);
    assert!(listed("web/node_modules").is_empty());
    assert_eq!(listed("node_modules"), ["pkg"]);

    // Nothing moves between the two: tools copy instead.
    refused(repo.rename("node_modules/pkg", "pkg"), libc::EXDEV);
    refused(repo.rename("readme.md", "node_modules/readme.md"), libc::EXDEV);
    repo.rename("node_modules/pkg", "node_modules/other").unwrap();
    assert_eq!(repo.read("node_modules/other/server.pem").unwrap(), "cert");

    // A repo folder takes what the storage keeps for it along, and is not
    // empty while that holds something.
    repo.mkdir("api").unwrap();
    repo.mkdir("api/node_modules").unwrap();
    repo.create("api/node_modules/a", "1").unwrap();
    repo.rename("api", "moved").unwrap();
    assert_eq!(repo.read("moved/node_modules/a").unwrap(), "1");
    assert!(!store.join("api").exists());
    refused(repo.remove("moved", true), libc::ENOTEMPTY);
    repo.remove("moved/node_modules/a", false).unwrap();
    repo.remove("moved/node_modules", true).unwrap();
    repo.remove("moved", true).unwrap();
    assert!(!store.join("moved").exists() && !repo.dir.join("moved").exists());

    drop(repo);
    let _ = fs::remove_dir_all(&base);
}
