# Contributing

## Build

```sh
cargo build --release
```

See Setup in the README for the Podman machine `pen` needs.

## Test

```sh
cargo fmt --check
cargo clippy --all-targets
# no container
cargo test --bins --test cli --test launch
cargo test --manifest-path gateway/Cargo.toml
cargo test --manifest-path file-fence/Cargo.toml
# the release and lint scripts
.github/scripts/test
# needs Podman, with a connection called `playpen`
cargo test --test container
```

CI runs all of these on every pull request.

## Pull requests

Title a pull request as a Conventional Commit (`feat: …`, `fix(cli): …`,
`feat!: …` for a breaking change), and its commits too. It is squash-merged,
and the release job picks the next version from these titles. A release whose
version differs from Cargo.toml's fails and names the version to set there.

A change in behavior needs tests that cover it. Report security problems
privately, as `SECURITY.md` says, not in a pull request.
