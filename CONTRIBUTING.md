# Contributing

## Build

```sh
cargo build --release
```

See Setup in the README for the Podman machine `pen` needs.

## Test

```sh
cargo fmt --check   # and with --manifest-path gateway/Cargo.toml, file-fence/Cargo.toml
cargo clippy --all-targets -- -D warnings
# no container
cargo test --bins --test cli --test launch
cargo test --manifest-path gateway/Cargo.toml
cargo test --manifest-path file-fence/Cargo.toml
# the release and lint scripts
.github/scripts/test
# needs Podman, with a connection called `playpen`
cargo test --test container
```

CI runs every test on every pull request, plus `cargo fmt --check` and
`cargo clippy` on all three crates and shellcheck on the scripts.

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
