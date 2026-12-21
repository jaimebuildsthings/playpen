# Harnesses

One folder per coding agent. `pen <name>` runs the one in `<name>/`. To add
one, copy `pi/` and change it; no rebuild of `pen` is needed.

A harness folder holds:

- `Containerfile`: the image. Start it with `ARG BASE` and `FROM $BASE`, the
  image in `../base/`, and add the agent. The base has the common tools, the
  packages from the `tools` setting and the `/workspace` folder. To support
  add-on packages, install each name in the `PACKAGES` build argument
  (space-separated, from the `<name>.packages` setting). Any `ENTRYPOINT` is
  ignored.
- `harness.toml`: how to start the agent (below).
- One template per config file the agent needs.

## harness.toml

```toml
command = ["pi"]                      # start command, placeholders allowed; args after -- are appended
history = "/root/.pi/agent/sessions"  # where the agent stores chats (kept per repo)
instructions = "/root/.pi/agent/AGENTS.md"  # optional: where it reads standing instructions

[env]                                 # optional extra environment
PI_OFFLINE = "1"

[[config]]                            # one per config file, mounted read-only
path = "/root/.pi/agent/models.json"  # where it appears in the container
template = "models.json"              # file in this folder to fill in
```

`pen` writes a description of the sandbox (network, git, hidden files, task
panes) to `instructions`, read-only, so the agent knows its limits.

Any other setting is an error. Paths must be absolute and outside
`/workspace`. A harness can't add mounts, networks, capabilities or keys.

## Templates

For provider X, `models.X.json` is used instead of `models.json` if it
exists. A `.json` template is valid JSON: placeholders go inside strings,
and a string that is only a placeholder takes the value's own type, so
`"{{context_window}}"` becomes a number and `"{{input}}"` a list. Other
files are filled in as plain text.

```
{{provider}}        provider name, such as ollama
{{model}}           model ID
{{each_model}}      in a list, as a value of an object: that object is repeated
                    for every model the provider offers, the selected one first
{{each_thinking_levels}}  next to {{each_model}}: the level to send for each one
                    the user can pick, from that model's `[[models]]` rule;
                    empty without one
{{base_url}}        API base URL at the gateway
{{gateway_url}}     the gateway itself, without the provider's base path
{{api}}             the provider's `api`
{{thinking}}        the provider's `thinking`
{{context_window}}  a number, or nothing when it is unknown (see below)
{{context_tokens}}  the same, as text
{{input}}           a list, such as ["text", "image"]
{{packages}}        a list: the `<name>.packages` setting
{{proxy_url}}       the gateway's proxy, which answers only with --internet
```

When the context window is unknown, a JSON key whose value is only
`"{{context_window}}"` or `"{{context_tokens}}"` is left out, so the harness
uses its own default. Elsewhere, and in other files, the placeholder becomes
empty text.

The real key is never available; give the agent any placeholder key.
