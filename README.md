<img src="assets/icon.svg" width="96" alt="playpen icon: a small bot peeking over a wall">

# playpen

[![release](https://img.shields.io/github/v/release/jaimebuildsthings/playpen)](https://github.com/jaimebuildsthings/playpen/releases/latest)
![coverage](../../raw/badges/coverage.svg)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

`pen` runs a coding agent in a locked-down container on the current git repo.

## Setup

### Requirements

Always:

- macOS, with git
- Rust, only to build `pen` from source (for `--HEAD`, Homebrew fetches it)
- Podman, with a machine of its own (below)
- a model: Ollama (the default), llama.cpp's `llama-server`, or a cloud key

Only for some features:

| For | You need |
|---|---|
| `--openrouter`, `--anthropic`, `--github` | the 1Password CLI (`op`), signed in, holding the key |
| `--openrouter` | an OpenRouter API key |
| `--anthropic` | a Claude subscription token, from `claude setup-token` |
| `--github` | a GitHub App of your own, installed on the repo ([GitHub](#github)) and an `origin` on github.com |
| task panes (`pen-task`) | starting `pen` from a [Rex](https://www.superlogical.com/rex) terminal |
| `--sdcpp` | stable-diffusion.cpp's `sd-server`, running on the Mac ([Images](#images)) |

### Install

Give it its own Podman machine, sharing only the folder your repos are in,
with more than the default 2 GiB of memory (agents get killed in that):

```sh
podman machine init playpen --memory 8192 --volume $HOME/Code:$HOME/Code
podman machine start playpen
```

Then install `pen` with Homebrew:

```sh
brew tap jaimebuildsthings/playpen
brew trust --tap jaimebuildsthings/playpen   # Homebrew loads only trusted taps
brew install pen                             # the latest release
brew install --HEAD pen                      # or the main branch
```

On Apple silicon a release installs a prebuilt binary from the GitHub
release. Intel Macs, and `--HEAD`, build from source, and Homebrew fetches
Rust for that. Homebrew puts `pen`'s harness and provider files in
`$(brew --prefix)/share/playpen`.

Or build it from a checkout:

```sh
cargo build --release
ln -sf "$PWD/target/release/pen" ~/.local/bin/pen
```

Rebuild if you move this folder: a `pen` built this way reads its harness and
provider files from here. To point any `pen` at another copy of them, set
`PLAYPEN_SHARE_DIR`.

## Usage

```sh
pen                             # default harness, local Ollama, no internet
pen pi                          # name the harness
pen --openrouter [model]        # use OpenRouter instead of Ollama
pen --ollama <model>            # local Ollama with another model
pen --llamacpp [model]          # local llama.cpp: llama-server on port 8080
pen claude                      # Claude Code, on local Ollama
pen claude --anthropic [model]  # Claude Code on your Claude subscription
pen hermes                      # Hermes Agent, on local Ollama
pen opencode                    # opencode (sst/opencode), on local Ollama
pen --internet                  # allow the public internet for this run
pen --sdcpp                     # let the agent make images with sd-server on the Mac
pen --github                    # let the agent commit, push and use gh here
pen --org=acme                  # every repo in <root>/acme at once (or a path)
pen pi -- --continue            # arguments after -- go to the harness
pen --shell                     # bash in the same sandbox
pen --video                     # add the tool group `tools.video` (see Config)
pen -v                          # also show Podman's output (builds and so on)
pen --scratch                   # no repo, from any folder; nothing is kept
pen --scratch --persist         # same, working in this folder, so the work is kept
pen --scratch --persist=~/notes # same, working in that folder (not ~ itself)
pen build [--video]             # rebuild the images (updates the harness)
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
provider = openrouter                        # provider for that harness (default: local)
connection = playpen                         # Podman machine to run in (default)
ollama.model = qwen3.8:27b
llamacpp.context_window = 65536              # tokens, when the server can't say
openrouter.model = openrouter/auto
openrouter.key = op://vault/item/field       # needed for --openrouter
anthropic.key = op://vault/item/field        # needed for --anthropic
github.app = Iv23abc                         # needed for --github, see below
github.key = op://vault/item/field           # the GitHub App's private key
pi.packages = npm:pi-subagents, npm:pi-lens  # Pi packages, built into the image
tools = imagemagick, npm:prettier@3.6.2      # extra packages, in every image
tools.video = ffmpeg, pip:yt-dlp             # a tool group: added only with --video
```

Packages are installed when the image is built (`pen build` updates them)
and run inside the same sandbox as the agent. Anything in them that needs
the web, such as `pi-web-access` or the tools `pi-lens` downloads, works only
with `--internet`.

`tools` are Debian package names for the stock images, or npm or PyPI packages
when marked `npm:` or `pip:`, whose commands the agent can then run. npm packages
are installed without their install scripts and PyPI ones only as wheels, so one
that needs more may not work. Pin a version (`npm:name@1.2.3`,
`pip:name==1.2.3`) to get the same one each time. Changing the list
rebuilds the image on the next run.

A tool group, `tools.<group>`, is a list like `tools` that a run adds with
`--<group>`: `pen --video --pentesting` gets `tools` and both groups. Group
names are lowercase letters, digits and hyphens, and can't be a name `pen`
already uses as a flag, command, harness or provider. Each combination is its
own image, built the first time it is used.

`pen` refuses the folder it reads its own files from: the checkout it was
built from, or `PLAYPEN_SHARE_DIR`. To work on playpen with a `pen` built from
a checkout, use a second clone.

`PLAYPEN_CONFIG_DIR` and `PLAYPEN_DATA_DIR` move its config and log folders;
`PLAYPEN_GITHUB_API` replaces GitHub's API address (for the tests).

The context window the harness is told about, shown as `Context:` when a
run starts, comes from the first of these that has one:

1. `<provider>.context_window` in the config.
2. The local server: llama-server's `/props`, or Ollama's `/api/ps` while the
   model is loaded.
3. `context_window` in `providers.toml`, set only for cloud providers.

When the config and the server disagree, the config wins and `Context:` shows
both in yellow. When nothing says, the harness uses its own default; for a
local provider `Context:` shows that in yellow, because the default may be
more than the server has. Set `<provider>.context_window` to fix it.

With a local provider, Pi's `/model` lists every model the server had when
`pen` started. For llama.cpp, start `llama-server` without a model to have it
offer all the downloaded ones.

A local server is asked to load the model as soon as `pen` knows which one it
is, while the images, the gateway and the container get ready, so the first
prompt doesn't wait for it. `pen -v` says how far it got before the agent
started.

Chat history is kept per harness and repo in Podman volumes named
`playpen-history-<harness>-<repo>`.

Hermes Agent gets its model in its managed config, which wins over its own
`config.yaml`. To use another model, name it when you start, such as
`pen hermes --ollama <model>`.
Its history volume also keeps the memories and skills it writes. `pen`'s
description of the sandbox takes the place of Hermes's built-in identity
(its `SOUL.md`).

opencode gets its model in its system config (`/etc/opencode/opencode.json`),
which wins over any global or project `opencode.json`. To use another model,
name it when you start, such as `pen opencode --ollama <model>`. Its history
volume holds opencode's data directory, so the sessions it writes are kept.
`pen`'s description of the sandbox goes in opencode's global `AGENTS.md`.

Every `node_modules` folder the agent sees is the sandbox's own, at any depth:
built for Linux, kept per repo in the volume `playpen-deps-<repo>`, and never
mixed with yours, which the agent can neither see nor change. It starts
empty: let the agent install in one `--internet` run (`npm ci`,
`pnpm install`), and later runs have it offline. To start over, remove the
volume with `podman volume rm`. The Podman machine only needs to share
the folder your repos are in.

## GitHub

With `--github` the agent can commit, push, and use `gh` on the current
repo. `pen` makes a token that works on that repo only, replaces it every
50 minutes and revokes it when the run ends. It needs a GitHub App of your
own, set up once:

1. GitHub → Settings → Developer settings → GitHub Apps → New GitHub App.
   Any name and homepage URL, webhook off. Repository permissions: Contents
   and Pull requests read and write, plus whatever else the agent should do
   (Checks and Actions read to see CI, Workflows write to push workflow
   changes).
2. Generate a private key, store the content of the downloaded `.pem` in
   1Password, and delete the download.
3. Install the app on the repos you want to use it in.
4. `pen config github.app <the app's client ID>` and
   `pen config github.key op://vault/item/field`.

The repo's `origin` must be on github.com. There is no signing key in the
sandbox, so the agent is told to publish its commits through GitHub's API:
GitHub signs those as the App, and they show as verified. A plain `git push`
still works, with unsigned commits under your git name and email.

## Several repos

`pen --org=FOLDER` gives the agent a folder of repos in one sandbox, each
repo a folder in `/workspace/<folder name>`. FOLDER is a name under `root`, or a
path. A protected repo inside it is kept out: hidden like a secret, and listed at
launch. Every repo's hide patterns apply
to the whole folder. With `--github` the one token covers the repos found
there, which must share one GitHub owner; one without a GitHub `origin` is
left out. The agent can't create new repos (`git init`, `git clone`).

## Task panes

Started from a Rex terminal, the agent can open more
agents with `pen-task NAME [PROMPT]`, each in a pane beside it (`--tab` for
a tab of its own), and end them with `pen-task --close NAME`. They run in
the same sandbox as the first: same files, network and limits. The agent
never talks to Rex; it only names the pane, at most 16 per run.

## Images

With an image provider the agent can make images. `--sdcpp` adds
stable-diffusion.cpp's `sd-server`, which runs on the Mac and can use its GPU,
beside the model provider: `pen --llamacpp --sdcpp`. In the sandbox the agent
runs `pen-image`, which saves each image to a file:

```sh
pen-image -o cat.png "a cat asleep on a keyboard"
```

`pen-image -h` shows how to set the size and count, or change an image the
agent already has.

To set it up:

1. Get `sd-server` and a model it can run, from
   [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp).
2. Start it on the Mac, on its default port, 8368:

   ```sh
   sd-server -m <MODEL_FILE>
   ```

   Replace `<MODEL_FILE>` with the model's path. A model that comes in parts,
   such as Flux, takes other flags: see stable-diffusion.cpp's documentation.
3. Start `pen` with `--sdcpp`.

`sd-server` serves only the model it was started with. If it isn't running,
the run starts anyway and `Images:` in the summary says so: start it before
the agent asks for an image.

The gateway forwards only `/v1/images/generations` and `/v1/images/edits`
to it, so the agent can't use its web UI, model downloads, uploads or
scripts.

## Isolation

- **Files:** the agent reaches the repo only through the file fence (see
  `file-fence/README.md`). `.git` is read-only at any depth; with `--github`
  the repo's own is writable, except its hooks and, but for new branches and
  GitHub remotes, its config. No SSH agent, Podman socket, credentials or
  host environment (except `TERM` and `COLORTERM`). The agent runs with no
  capabilities.
- **Secrets:** `.env`, `.env.*` (not `.env.example` and similar), `*.pem`,
  `*.key`, `credentials.json` and `secrets/` don't exist for the agent, at
  any depth and in any spelling, including symlink targets and hard links.
  They are listed at launch; if anything can't be checked, nothing starts.
  One that is committed and unchanged stays visible but read-only, and is
  listed too: its content is in the repo's history, which the agent can read
  anyway. Changed, untracked or only staged, it is hidden, and so is one that
  changes during the run.
- **Packages:** your `node_modules` folders are not given to the agent; see
  above. Hide patterns do not apply inside the sandbox's own, as packages ship
  files named like secrets.
- **Network:** the agent can reach only the gateway container, which forwards
  to the one selected model provider (see `gateway/README.md`). With
  `--internet` it also proxies HTTP/HTTPS to public addresses only: no LAN,
  Tailscale or Mac ports.
  With `--github` it proxies HTTPS to `github.com` and `api.github.com` only.
  With `--sdcpp` it also forwards the two image paths to `sd-server` on the
  Mac.
- **Keys:** read from 1Password at launch and held only by the gateway. The
  GitHub App key never leaves `pen`; the gateway hands the agent the run's
  token.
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
- With `--sdcpp`: `sd-server` reads whatever the agent sends it, images
  included, on the Mac and outside the sandbox.
- With `--github`: what the agent reads can be sent to GitHub, and it can
  read anything public there. It can do whatever the app may on the repo,
  such as merging pull requests or rewriting unprotected branches, and can
  rewrite local history. If it leaves a rebase unfinished, `pen` says so:
  continuing one can run commands on the Mac.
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
- **Image provider:** add an `[image_providers.<name>]` table to
  `providers.toml`, for a server on the Mac with an OpenAI-style images API.
  It gets a `--<name>` flag.

Neither needs a rebuild, and neither can loosen the isolation.

## Tests

See [CONTRIBUTING.md](CONTRIBUTING.md#test). Every pull request runs all the
tests.

## License

MIT; see `LICENSE`.
