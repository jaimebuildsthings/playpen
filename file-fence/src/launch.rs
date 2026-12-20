//! `file-fence run`: puts the fence in place, then starts the command behind it.
//!
//! The order matters and must not change:
//!   1. open the raw repo and mount the fence at /workspace, or inside it;
//!   2. take the raw repo mount away and close this process to the others;
//!   3. fork, before any thread exists; the child drops every capability and
//!      becomes the command;
//!   4. only then start threads: one collects finished processes, the rest
//!      serve the filesystem.

use crate::fence::Fence;
use crate::policy::Policy;
use serde::Deserialize;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, Ordering};

const RAW: &str = "/playpen-raw";
/// Where the sandbox's own storage for swapped folders arrives.
const SWAP: &str = "/playpen-swap";
/// Where the fence is mounted unless the config names a folder inside it.
const WORKSPACE: &str = "/workspace";

#[derive(Deserialize)]
struct Config {
    /// Every hide pattern, one per line.
    patterns: String,
    /// Paths found hidden at launch, relative to the repo root.
    hidden: Vec<String>,
    /// Where to mount the fence: `/workspace`, or one folder inside it, so
    /// that the agent sees the project's name in its path.
    #[serde(default = "default_mount")]
    mount: String,
    /// Files to show, read-only, although a pattern covers them: `pen` found
    /// them committed and unchanged.
    #[serde(default)]
    shown: Vec<ShownFile>,
    /// Folder names to serve from the sandbox's own storage, mounted at
    /// `/playpen-swap`, instead of from the repo: `node_modules`.
    #[serde(default)]
    swap: Vec<String>,
    /// Folder to start in, relative to the repo root.
    #[serde(default)]
    cwd: String,
    /// Let the agent change the repo's `.git`, except what git would run.
    #[serde(default)]
    git_work: bool,
    /// With `git_work`: the repos it covers, as folders under the root, when
    /// that is not one repo at the root.
    #[serde(default)]
    git_roots: Vec<String>,
    /// What `enter` starts: the agent, for a task pane.
    #[serde(default)]
    task_command: Vec<String>,
}

/// A file to show, with the SHA-256 of what it held when `pen` checked it.
#[derive(Deserialize)]
struct ShownFile {
    path: String,
    sha256: String,
}

fn default_mount() -> String {
    WORKSPACE.to_string()
}

fn load(config_path: &str) -> Result<Config, String> {
    let text = std::fs::read_to_string(config_path).map_err(|e| format!("cannot read {config_path}: {e}"))?;
    let config: Config = serde_json::from_str(&text).map_err(|e| format!("bad config: {e}"))?;
    let inside = config.mount.strip_prefix(WORKSPACE).unwrap_or("/");
    let name = inside.strip_prefix('/').unwrap_or("/");
    let plain = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0']);
    if !inside.is_empty() && !plain {
        return Err(format!("bad config: the fence cannot be mounted at {}", config.mount));
    }
    Ok(config)
}

/// The search path with this image's tools (`gh`, `pen-task`) first.
fn path_with_tools() -> String {
    let rest = std::env::var("PATH")
        .unwrap_or_else(|_| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string());
    format!("/playpen/bin:{rest}")
}

fn start_folder(mount: &str, cwd: &str) -> String {
    if cwd.is_empty() {
        mount.to_string()
    } else {
        format!("{mount}/{cwd}")
    }
}

/// `file-fence enter <id>`: `pen` starts this from outside, in a container
/// whose fence is already up, for a task pane. It becomes the agent, with
/// the arguments `pen-task` left for it. Returns only on failure.
pub(crate) fn enter(config_path: &str, id: &str) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    // Before anything else: a process started from outside arrives with the
    // capabilities the container was given for the fence.
    drop_privileges()?;
    let config = load(config_path)?;
    let Some((program, fixed)) = config.task_command.split_first() else {
        return Err("this run has no task command".to_string());
    };
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("bad task id".to_string());
    }
    let file = crate::helper::task_file(id);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {file}: {e}"))?;
    // Best effort: a leftover file is harmless.
    let _ = std::fs::remove_file(&file);
    #[derive(Deserialize)]
    struct Task {
        name: String,
        args: Vec<String>,
    }
    let task: Task = serde_json::from_str(&text).map_err(|e| format!("bad task: {e}"))?;
    if !crate::helper::plain_name(&task.name) {
        return Err("bad task name".to_string());
    }
    // This process becomes the agent, so its id is the task's: `pen-task
    // --close` ends it by that. Best effort: without the file it only can't.
    let _ = std::fs::write(crate::helper::pid_file(&task.name), std::process::id().to_string());
    let folder = start_folder(&config.mount, &config.cwd);
    let folder = if std::path::Path::new(&folder).is_dir() {
        folder
    } else {
        config.mount.clone()
    };
    let error = std::process::Command::new(program)
        .args(fixed)
        .args(&task.args)
        .env("PATH", path_with_tools())
        .env("PLAYPEN_TASK", &task.name)
        .current_dir(folder)
        .exec();
    Err(format!("cannot run {program}: {error}"))
}

/// An unused `prctl` argument. The kernel reads each one as a full-width
/// number, so they are passed at that width.
const NONE: libc::c_ulong = 0;

fn os_error(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

/// A C string. Panics on a NUL byte: the fixed paths have none, and a
/// command-line argument cannot hold one. The config is trusted not to.
fn c(text: &str) -> CString {
    CString::new(text).expect("text has no NUL byte")
}

/// Serve the repo through the fence and run `command` behind it. Returns
/// only on failure: when the command ends, the whole process exits with its
/// status.
pub(crate) fn run(config_path: &str, command: &[String]) -> Result<(), String> {
    let config = load(config_path)?;
    let shown_paths: Vec<String> = config.shown.iter().map(|file| file.path.clone()).collect();
    let policy = Policy::new(&config.patterns, &config.hidden)?
        .with_shown(&shown_paths)
        .with_swapped(&config.swap)
        .with_git_work(config.git_work)
        .with_git_roots(&config.git_roots);
    // Nothing else runs in this process yet, so changing its environment is safe.
    std::env::set_var("PATH", path_with_tools());

    let root = open_raw(RAW)?;
    let swap = if config.swap.is_empty() {
        None
    } else {
        Some(open_raw(SWAP)?)
    };
    let device = mount_fence(&config.mount)?;
    remove_raw_mount(RAW)?;
    if swap.is_some() {
        remove_raw_mount(SWAP)?;
    }
    protect_process()?;

    let shown: Vec<(String, String)> = config.shown.into_iter().map(|file| (file.path, file.sha256)).collect();
    let fence = Fence::new(root, swap, policy, &config.hidden, &shown);
    let mut session_config = fuser::Config::default();
    session_config.acl = fuser::SessionACL::All;
    session_config.n_threads = Some(4);
    session_config.mount_options = vec![fuser::MountOption::DefaultPermissions];
    let session = fuser::Session::from_fd(fence, device, fuser::SessionACL::All, session_config)
        .map_err(|e| format!("cannot start the fence: {e}"))?;

    // Nothing else runs in this process yet, so a fork is safe.
    let child = start_command(command, &config.mount, &config.cwd)?;
    forward_signals(child);
    reap_children(child);

    let ended = session.run();
    // SAFETY: plain system call on numbers.
    unsafe { libc::kill(child, libc::SIGKILL) };
    Err(format!("the fence stopped: {ended:?}"))
}

/// A handle on the real repo, or on the swap storage, taken while it is
/// still mounted.
fn open_raw(at: &str) -> Result<OwnedFd, String> {
    let raw = c(at);
    // SAFETY: `raw` is NUL-terminated and outlives the call.
    let root = unsafe { libc::open(raw.as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if root < 0 {
        return Err(os_error(&format!("cannot open {at}")));
    }
    // SAFETY: `root` was just opened and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(root) })
}

/// Mount the fence at `at`. Returns the device requests arrive on.
fn mount_fence(at: &str) -> Result<OwnedFd, String> {
    let path = c("/dev/fuse");
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let device = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if device < 0 {
        return Err(os_error("cannot open /dev/fuse"));
    }
    // SAFETY: `device` was just opened and nothing else owns it.
    let device = unsafe { OwnedFd::from_raw_fd(device) };
    // Not checked: if the folder is missing, the mount below fails and says so.
    let _ = std::fs::create_dir_all(at);
    // SAFETY: these two calls take nothing and cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let options = format!(
        "fd={},rootmode=40000,user_id={uid},group_id={gid},default_permissions,allow_other",
        device.as_raw_fd(),
    );
    let (source, target, kind, options) = (c("file-fence"), c(at), c("fuse"), c(&options));
    // SAFETY: all four strings are NUL-terminated and outlive the call.
    let mounted = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV,
            options.as_ptr().cast(),
        )
    };
    if mounted < 0 {
        return Err(os_error(&format!("cannot mount the fence at {at}")));
    }
    Ok(device)
}

/// Take a raw mount out of the container's view. This process keeps its
/// handle on it; nothing else can get one.
fn remove_raw_mount(at: &str) -> Result<(), String> {
    let raw = c(at);
    // SAFETY: `raw` is NUL-terminated and outlives the call.
    if unsafe { libc::umount2(raw.as_ptr(), libc::MNT_DETACH) } < 0 {
        return Err(os_error(&format!("cannot remove the mount at {at}")));
    }
    if std::fs::read_dir(at)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
    {
        return Err(format!("{at} is still visible"));
    }
    Ok(())
}

/// Keep other processes of the same user out of this one (/proc/1/root, /proc/1/fd).
fn protect_process() -> Result<(), String> {
    // SAFETY: plain system call on numbers.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, NONE, NONE, NONE, NONE) } < 0 {
        return Err(os_error("cannot protect the fence process"));
    }
    Ok(())
}

/// Fork, and in the child drop every privilege and become `command`.
/// Must be called before this process has a second thread.
fn start_command(command: &[String], mount: &str, cwd: &str) -> Result<libc::pid_t, String> {
    if cwd.contains('\0') {
        return Err("bad config: the start folder holds a NUL byte".to_string());
    }
    // Everything the child needs is prepared before the fork.
    let program = c(&command[0]);
    let arguments: Vec<CString> = command.iter().map(|arg| c(arg)).collect();
    let mut pointers: Vec<*const libc::c_char> = arguments.iter().map(|arg| arg.as_ptr()).collect();
    pointers.push(std::ptr::null());
    let start_in = c(&start_folder(mount, cwd));
    let workspace = c(mount);

    // SAFETY: this process has one thread, so the child starts from a
    // consistent copy of it.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(os_error("cannot start the command"));
    }
    if child == 0 {
        if let Err(message) = drop_privileges() {
            stop_child(&format!("file-fence: {message}\n"), 126);
        }
        // SAFETY: plain system call on numbers. It closes every handle above
        // stderr; nothing in the child uses one after this.
        unsafe { libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) };
        // SAFETY: both paths are NUL-terminated and outlive the calls.
        if unsafe { libc::chdir(start_in.as_ptr()) < 0 && libc::chdir(workspace.as_ptr()) < 0 } {
            stop_child("file-fence: cannot enter the workspace\n", 126);
        }
        // SAFETY: `program` is NUL-terminated, and `pointers` is a list of
        // NUL-terminated strings (owned by `arguments`) that ends with null.
        unsafe { libc::execvp(program.as_ptr(), pointers.as_ptr()) };
        stop_child(
            &format!(
                "file-fence: cannot run {}: {}\n",
                command[0],
                std::io::Error::last_os_error()
            ),
            127,
        );
    }
    Ok(child)
}

/// In the child: say why on stderr and end at once, running no cleanup.
fn stop_child(line: &str, code: libc::c_int) -> ! {
    // SAFETY: `line` is readable for the length passed with it, and `_exit`
    // only ends the process.
    unsafe {
        libc::write(2, line.as_ptr().cast(), line.len());
        libc::_exit(code)
    }
}

/// Give up every capability for good, for this process and all it starts.
fn drop_privileges() -> Result<(), String> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    for capability in 0..64 as libc::c_ulong {
        // SAFETY: plain system call on numbers.
        unsafe { libc::prctl(libc::PR_CAPBSET_DROP, capability, NONE, NONE, NONE) };
    }
    // SAFETY: plain system call on numbers.
    unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            NONE,
            NONE,
            NONE,
        )
    };
    let header = Header {
        version: 0x2008_0522,
        pid: 0,
    };
    let none = [0u32; 6];
    // SAFETY: `header` has the layout of the kernel's capability header for
    // this version, which reads two sets of three numbers from `none`.
    if unsafe { libc::syscall(libc::SYS_capset, &header, none.as_ptr()) } < 0 {
        return Err(os_error("cannot drop capabilities"));
    }
    // SAFETY: plain system call on numbers.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, NONE, NONE, NONE) } < 0 {
        return Err(os_error("cannot lock privileges"));
    }
    // Check, rather than trust, that nothing is left.
    let mut left = [u32::MAX; 6];
    // SAFETY: as for `capset`; the kernel writes the six numbers to `left`.
    if unsafe { libc::syscall(libc::SYS_capget, &header, left.as_mut_ptr()) } < 0 || left.iter().any(|&bits| bits != 0)
    {
        return Err("capabilities are still held".to_string());
    }
    for capability in 0..64 as libc::c_ulong {
        // SAFETY: plain system call on numbers.
        if unsafe { libc::prctl(libc::PR_CAPBSET_READ, capability, NONE, NONE, NONE) } == 1 {
            return Err(format!("capability {capability} can still be regained"));
        }
    }
    Ok(())
}

/// The command's process id, for the signal handler. 0 until it has started.
static CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn pass_on(signal: libc::c_int) {
    let child = CHILD.load(Ordering::SeqCst);
    if child > 0 {
        // SAFETY: `kill` is a plain system call and may be used in a signal handler.
        unsafe { libc::kill(child, signal) };
    }
}

/// Pass the signals that ask this process to stop on to the command.
fn forward_signals(child: libc::pid_t) {
    CHILD.store(child, Ordering::SeqCst);
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
        // SAFETY: `pass_on` has the signature of a signal handler and only
        // reads an atomic and calls `kill`, both allowed in one.
        unsafe { libc::signal(signal, pass_on as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

/// This is the container's first process: collect every finished process,
/// and end the container when the command ends.
fn reap_children(child: libc::pid_t) {
    std::thread::spawn(move || loop {
        let mut status = 0;
        // SAFETY: `status` is writable for the whole call.
        let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
        if pid == child {
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            };
            std::process::exit(code);
        }
        if pid < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            std::process::exit(125);
        }
    });
}

#[cfg(test)]
mod tests;
