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
# needs Podman, with a connection called `playpen`
cargo test --test container
```

CI runs all of these on every pull request.

## Pull requests

A change in behavior needs tests that cover it. Report security problems
privately, as `SECURITY.md` says, not in a pull request.
