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
and the release job picks the next version from these titles. A release whose
version differs from Cargo.toml's fails and names the version to set there.

A change in behavior needs tests that cover it. Report security problems
privately, as `SECURITY.md` says, not in a pull request.

## Releases

On a push to `main`, the `binaries` job of the tests workflow builds `pen` for
Apple silicon Macs with `.github/scripts/package`, which packs it with the
files the formula installs; Intel Macs build the tagged commit from source.
Once every test passes, the `release` job (`.github/scripts/release`) tags the
release, publishes it with the build attached, and only then writes
`.github/formula/pen.rb` to the tap, with the sha256 of the build. Change the formula there, not in the tap.
`brew install --HEAD pen` still builds from source.
