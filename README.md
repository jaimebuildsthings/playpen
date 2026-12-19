# playpen

`pen` runs a coding agent in a locked-down container on the current git repo.

## Setup

Needs Rust, git, Podman, Ollama for local models, and the 1Password CLI
(`op`) for cloud providers.

Give it its own Podman machine, sharing only the folder your repos are in,
with more than the default 2 GiB of memory (agents get killed in that):

```sh
podman machine init playpen --memory 8192 --volume $HOME/Code:$HOME/Code
podman machine start playpen
```

Then build:

```sh
cargo build --release
ln -sf "$PWD/target/release/pen" ~/.local/bin/pen
```

Rebuild if you move this folder: `pen` reads its harness and provider files
from here.

## Usage

```sh
pen                             # default harness, local Ollama, no internet
pen pi                          # name the harness
pen --openrouter [model]        # use OpenRouter instead of Ollama
pen --ollama <model>            # local Ollama with another model
pen claude                      # Claude Code, on local Ollama
pen claude --anthropic [model]  # Claude Code on your Claude subscription
pen --internet                  # allow the public internet for this run
pen pi -- --continue            # arguments after -- go to the harness
pen --shell                     # bash in the same sandbox
pen scratch                     # no repo, from any folder; nothing is kept
pen scratch --persist=~/notes   # same, working in that folder
pen build                       # rebuild the images (updates the harness)
pen hide [--global] '*.tfvars'  # hide more files, here or everywhere
pen hidden                      # show what is hidden in this repo
pen config                      # show the settings
pen config root ~/Code          # set one; `pen config root` shows it
pen config --unset root         # remove one
```

## Config

`~/.config/playpen/config`, all optional:

```
root = ~/Code                                # only open repos under this folder
protect = ~/Code/dotfiles, ~/Code/x          # never open these repos
harness = pi                                 # harness for plain `pen`
connection = playpen                         # Podman machine to run in (default)
ollama.model = qwen3.8:27b
openrouter.model = openrouter/auto
openrouter.key = op://vault/item/field       # needed for --openrouter
anthropic.key = op://vault/item/field        # needed for --anthropic: a `claude setup-token` token
pi.packages = npm:pi-subagents, npm:pi-lens  # Pi packages, built into the image
```

Packages are installed when the image is built (`pen build` updates them)
and run inside the same sandbox as the agent. Anything in them that needs
the web, such as `pi-web-access` or the tools `pi-lens` downloads, works only
with `--internet`.

playpen's own repo is always refused; to work on it, use a second clone.
`PLAYPEN_CONFIG_DIR` and `PLAYPEN_DATA_DIR` move its config and log folders.

Chat history is kept per harness and repo in Podman volumes named
`playpen-history-<harness>-<repo>`. The Podman machine only needs to share
the folder your repos are in.

## Isolation

- **Files:** the agent reaches the repo only through the file fence (see
  `file-fence/README.md`). `.git` is read-only at any depth. No SSH agent,
  Podman socket, credentials or host environment (except `TERM`). The agent
  runs with no capabilities.
- **Secrets:** `.env`, `.env.*` (not `.env.example` and similar), `*.pem`,
  `*.key`, `credentials.json` and `secrets/` don't exist for the agent, at
  any depth and in any spelling, including symlink targets and hard links.
  They are listed at launch; if anything can't be checked, nothing starts.
- **Network:** the agent can reach only the gateway container, which forwards
  to the one selected model provider (see `gateway/README.md`). With
  `--internet` it also proxies HTTP/HTTPS to public addresses only: no LAN,
  Tailscale or Mac ports.
- **Keys:** read from 1Password at launch and held only by the gateway.
- **Harness config:** generated per run, mounted read-only.

Not protected:

- Every file in the working tree that matches no hide pattern, dotfiles
  included: the agent can change or delete them.
  Anything it writes runs unsandboxed if you run it afterwards.
- Secrets in git history, stashes or `.git/config`, or in files matching no
  pattern. Launch and `pen hidden` list gitignored files the agent can still
  see, to help spot one.
- Hard links to a secret that are made on the Mac during a run.
- Two runs in one repo at the same time.
- The harness's read-only config stops accidents, not a determined agent,
  which can start the harness with other settings inside the same sandbox.
- What the agent reads goes to the model provider, and with `--internet`
  anywhere public. A cloud key can be spent while it runs.
- Image builds, including package installs, run with the Podman machine's
  normal network.
- Container or VM escapes. The container starts with `SYS_ADMIN` so the
  fence can mount itself; the agent never holds it.
- Git commands don't work inside a worktree.

## Adding a harness or provider

- **Harness:** add a folder under `harnesses/`; see `harnesses/README.md`.
- **Provider:** add a `[providers.<name>]` table to `providers.toml`, which
  explains each setting. Cloud providers get a `--<name>` flag and a
  `<name>.key` config line.

Neither needs a rebuild, and neither can loosen the isolation.

## Tests

```sh
# no container
cargo test --bins --test cli
cargo test --manifest-path gateway/Cargo.toml
cargo test --manifest-path file-fence/Cargo.toml
# needs the machine
cargo test --test isolation
```
