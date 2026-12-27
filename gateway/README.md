# Gateway

The only thing an agent container can talk to. It runs in its own container,
on the agent's closed network and on one with a way out.

- **Port 8080:** forwards model API calls to the one selected provider, on
  that provider's allowed paths only, and adds the provider key. Anything
  else gets a 403.
- **With a service (an image provider, such as `--sdcpp`):** port 8080 also
  forwards the service's own paths to it, as they are and with no key, and
  with the Host header it asks for. They are matched before the provider's.
- **Port 3128, only with `--internet`:** an HTTP/HTTPS proxy that refuses
  every destination that isn't a public IPv4 address.
- **With `--github`:** port 3128 accepts HTTPS (`CONNECT` on port 443) to
  GitHub's hosts only, and `GET /playpen/token` on port 8080 answers with
  the run's GitHub token.
- **Task panes:** when `pen` allows them, `POST /playpen/task/<id>/<name>`
  (or `/playpen/tab/…`) on port 8080 is passed to `pen` as a line on
  stdout, 16 times at most.

`pen` sends its settings and the key as one JSON line on stdin; nothing is
written to disk. Later lines on stdin replace the GitHub token. It exits
when `pen` closes that pipe. Refused requests are logged as `DENY` lines in
`~/.local/share/playpen/logs/`.

It is compiled inside its image (`Containerfile`), so it needs no Rust
toolchain in the Podman machine. Run its tests here with `cargo test`.
