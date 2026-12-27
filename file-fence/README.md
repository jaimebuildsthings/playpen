# file-fence

A passthrough filesystem that hides files. It serves the repo to the agent
at `/workspace/<repo name>`; every file request from any program in the
container goes through it, and there is no other path to the repo.

Why not just mount empty files over the secrets: a mount covers one exact
name, and a Mac disk also answers to other spellings (`.ENV` opens `.env`).

## Rules

- **Exact names only.** A name must be spelled as the real folder lists it.
  Any other capitalisation does not exist.
- **Hidden files are missing.** Names matching the hide patterns are left out
  of listings and can't be opened, created, renamed or removed. A folder that
  holds one can't be moved or removed.
- **Checked by identity too.** Files hidden at launch are also refused by
  device and inode, so a hard link or symlink to one doesn't work.
- **Shown files are the exception.** A file named in `shown` is visible
  whatever the patterns say, along with the folders on the way to it. Nothing
  else in those folders is, and they can't be moved or removed. A shown file
  is read-only, must hold what its `sha256` says at the start, and is hidden
  again as soon as its size, times or identity change.
- **Swapped folders are the sandbox's own.** A folder with a name in `swap`
  (`node_modules`) is served from the storage mounted at `/playpen-swap`, at
  the same path, wherever it is in the repo. The repo's folder of that name is
  never shown or touched. Hide patterns do not apply inside one; a move
  between one and the repo is refused, so tools copy.
- **`.git` is read-only**, at any depth, and no new `.git` can be created.
  With `git_work` the repo's own `.git` is writable, apart from what git
  runs or obeys: `hooks`, and `config`, which may only gain branches and
  github.com remotes (checked when git renames `config.lock` into place).
  `git_roots` names the repos this covers when they are folders under the
  root and not the root itself.
- **No hard links**, and the fence itself never follows a symlink.
- Everything else is passed to the repo unchanged, live.

The patterns are in `src/rules.rs`, which `pen` shares to list what is hidden.

## How it runs

`pen` mounts this image's one binary into the agent container and starts it
as the first process:

```
file-fence run /playpen.json -- <harness command>
```

1. Mounts itself at the config's `mount` (`/workspace`, or one folder inside
   it), backed by the repo at `/playpen-raw`.
2. Unmounts `/playpen-raw` and keeps the only handle on it.
3. Starts the harness with every capability dropped for good.

Steps 1 and 2 need `SYS_ADMIN` and `/dev/fuse`, so the container starts with
those; the agent never has them. As process 1 the fence can't be killed from
inside, and its `/proc` entries are closed to the agent.

`file-fence fill` writes a run's read-only config files into a volume.

For `--github` runs the image also holds the GitHub CLI. `gh` on the agent's
path is this binary: it asks the gateway for the run's token, then runs the
real one. `file-fence git-credential` gives git the same token.

`pen-task` on the agent's path is this binary too: it asks `pen`, through
the gateway, for a pane with another agent. `pen` starts that agent with
`file-fence enter <id>`, which drops every capability first.

`pen-image` on the agent's path is a script in this image, for runs with an
image provider (`--sdcpp`): it sends a prompt to the image server through the
gateway and saves each image it gets back to a file. It runs on the agent image's bash, curl,
jq and base64.

## Config (`/playpen.json`)

```json
{
  "patterns": "…one per line…",
  "hidden": ["paths hidden at launch"],
  "mount": "/workspace/repo-name",
  "shown": [{ "path": "hidden file to show", "sha256": "…of its content…" }],
  "swap": ["node_modules"],
  "cwd": "sub/folder",
  "git_work": false,
  "git_roots": [],
  "task_command": ["pi"]
}
```

Only `patterns` and `hidden` are required; `mount` defaults to `/workspace`.

## Limits

- Slower than a plain mount: every operation is checked.
- No hard links, extended attributes or file locks across containers.
- Files the Mac adds mid-run are judged by name only.
