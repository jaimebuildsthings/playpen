# Contributing

## Build

```sh
cargo build --release
```

See Setup in the README for the Podman machine `pen` needs.

## Test

```sh
# cargo fmt --check and cargo clippy on all three crates, as CI runs them
.github/scripts/lint
# no container
cargo test --bins --test cli --test launch
cargo test --manifest-path gateway/Cargo.toml
cargo test --manifest-path file-fence/Cargo.toml
# the release and lint scripts
.github/scripts/test
# needs Podman, with a connection called `playpen`
cargo test --test container
```

CI runs every test on every pull request, plus `.github/scripts/lint` and
shellcheck on the scripts.

To run `.github/scripts/lint` before every `git push`, and stop the push when
it fails, turn on the hook in `.githooks` once in your clone:

```sh
git config core.hooksPath .githooks
```

`git push --no-verify` skips it. On a Mac, clippy skips the fence in
`file-fence`, which is built only on Linux; CI checks it.

`./coverage.sh` runs the tests that need no container and prints line
coverage per crate. It needs `rustup component add llvm-tools` and
`cargo install cargo-llvm-cov`. The fence itself is only built, and counted, on
Linux.

## Pull requests

Title a pull request as a Conventional Commit (`feat: …`, `fix(cli): …`,
`feat!: …` for a breaking change), and its commits too. It is squash-merged,
and the release job picks the next version from these titles.

After every push to main, a workflow keeps a draft pull request,
`chore: release X.Y.Z`, open while a release is due: it sets that version in
Cargo.toml and Cargo.lock, and lists the commits it releases. GitHub runs no
checks on a pull request that a workflow opens, so mark it Ready for review to
run them, then merge it: the release job tags and publishes that commit. When a
later merge changes the release, the workflow updates the pull request and
makes it a draft again; mark it ready again. Do not set the version by hand.

A change in behavior needs tests that cover it. Report security problems
privately, as `SECURITY.md` says, not in a pull request.
