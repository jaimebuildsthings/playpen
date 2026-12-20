# Security

`pen` exists to keep an agent inside its sandbox, so holes in that matter most.

## Reporting a vulnerability

Report it privately: on GitHub, open the **Security** tab of this repo and
click **Report a vulnerability**. Please don't open a public issue or pull
request for it.

Say what you ran, what the agent could reach or do, and how to reproduce it.

## In scope

- Sandbox escapes: the agent reaching the Mac, the Podman machine or files
  outside the repo, or getting capabilities, through how `pen` sets up the
  container, the file fence or the gateway.
- Secret exposure: the agent reading a hidden file (see Isolation in the
  README), a key from 1Password, or the GitHub App key.
- Network-fence bypasses: the agent reaching anything the gateway should
  refuse, such as the LAN, Tailscale, Mac ports or, without `--internet`, the
  public internet.

The README's "Not protected" list is out of scope, and so are bugs in Podman,
the kernel or the virtual machine themselves; report those to their projects.
