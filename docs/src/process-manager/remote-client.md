# A remote MCP client

`kudo-shim` is a stdio MCP server. It needs no daemon and no node: on any
machine that can reach a hub, it can list and drive the mesh's jobs and
sessions. This page sets up a client machine — a laptop away from the home
network — through a public WSS hub.

The home mesh's public hub is `wss://hub.yjpark.org`: a VPS serves the same
routing and authentication as the private hubs, with TLS terminated in front of
its WebSocket listener. Its nodes appear one hop away as `edger::<node>` and
`pc::<node>`. Any public hub works the same way; the transport is a detail of
the address.

## What it needs

- The `kudo-shim` binary, built from the same revision as the hubs — the shim
  and hub share a protocol, and the flake pins compatible revisions.
- A hub address reachable over `ws://` or `wss://`.
- An identity: this machine's own Ed25519 key (preferred), or the shared
  `HUB_AUTH_TOKEN` while migration keeps it enabled.
- For the worker tools, a context store and its mirror (see [The context store
  mirror](../contexts/mirror.md)); a bare client does not get those tools —
  the table below says which ones it does.

## Install the shim

There is no separate release artifact; the flake carries the package. Install
it (home-manager, or the profile command below), or build it and point the
wrapper at `./result/bin/kudo-shim`:

```sh
nix profile install github:edger-dev/kudo#kudo
kudo-shim --version
```

A wrapper is the easiest way to give the MCP client a stable environment. Save
it as `~/.local/bin/kudo-mcp`, make it executable, and let it source the
secrets file, default the hub, and use the key when one exists:

```sh
#!/bin/sh
set -eu
if [ -r "$HOME/.config/kudo/hub.env" ]; then
  set -a
  . "$HOME/.config/kudo/hub.env"
  set +a
fi
export KUDO_HUB_ADDR="${KUDO_HUB_ADDR:-wss://hub.yjpark.org}"
if [ -z "${HUB_PRIVATE_KEY_FILE:-}" ] && [ -r "$HOME/.config/kudo/hub.key" ]; then
  export HUB_PRIVATE_KEY_FILE="$HOME/.config/kudo/hub.key"
fi
exec kudo-shim "$@"
```

If the agent launches more than one MCP client, its launcher should give all
of them the same `KUDO_SESSION_ID`: they then appear once in `session_list` and
share one mailbox. Without it, each process registers a separate session.

## Enroll an identity

Each machine authenticates with its own Ed25519 key. Generate one as the hub
README's *Generating a key* describes
([hub#generating-a-key](https://github.com/edger-dev/hub#generating-a-key)),
then add the printed public key to the trust file of the hub it dials — or the
shared trust file every hub uses:

```text
<name> <public-key> session,consumer
```

`<name>` is the identity the shim presents — `NODE_ID`, else the machine's
hostname — not the label passed to `keygen`. `session` is needed because a shim
registers a session; `consumer` covers the routed calls. Keep the private seed
at `~/.config/kudo/hub.key` with mode `0600`; the wrapper above passes it on.

During migration `HUB_AUTH_TOKEN` works without a key. Put it in
`~/.config/kudo/hub.env` (`HUB_AUTH_TOKEN=…`, mode `0600`) and the wrapper
sources it. Enroll the key before the token is removed from the hubs.

## Configure the agent

Register the wrapper as a **user-level** MCP server; a worker's node decides
its servers, but a bare session on this machine is the user's own. For Claude
Code:

```sh
claude mcp add --scope user kudo -- "$HOME/.local/bin/kudo-mcp"
```

Kimi reads user servers from `~/.kimi-code/mcp.json`:

```json
{
  "mcpServers": {
    "kudo": { "command": "/home/me/.local/bin/kudo-mcp", "args": [] }
  }
}
```

Keep `HUB_AUTH_TOKEN` and `CF_ACCESS_*` in `hub.env`, not in the MCP config:
the wrapper sources them, and the file can stay at mode `0600` with the token.

## What you get, and what you do not

| Tools | Off-site |
|---|---|
| `nodes`, `job_*`, `recipes` | work with the hub alone |
| `session_*` | work with the hub; sessions are live, there is no offline history |
| `send_note`, `intake_list` | work when a home node runs the `kudo-intake` receiver |
| `context_read`, `pull`, `submit`, `release`, `inbox`, `evidence` | **not listed**: these are worker tools and need `KUDO_CONTEXT` and `KUDO_LEASE` |

A bare client does not become a worker by pointing it at the mirror. The job
and session tools need nothing local; the context tools need a worker launch.

The hub qualifies a peer hub's nodes. With private hubs named `pc` and `edger`,
their nodes are `pc::<node>` and `edger::<node>` — `send_note` to the receiver
on edger's host is `edger::edger`. Use the `node` value `nodes` prints.

## Things that bite

- **No hub address, no start.** A session that is not a worker refuses to
  start without `KUDO_HUB_ADDR`; there is no local listener to fall back on.
- **A bare session dials at startup.** It has a 3-second deadline and exits if
  the hub does not answer. A slow *call* is different: raise
  `KUDO_CALL_TIMEOUT_MS`, and do not retry a timeout — the work may still be
  running.
- **The token authenticates; WSS encrypts.** Never put the token in front of a
  public plaintext listener, and keep it out of logs and command lines.
- **Access is a separate gate.** An Access-protected hostname needs both
  `CF_ACCESS_CLIENT_ID` and `CF_ACCESS_CLIENT_SECRET`; one alone is refused.
  The public hub above is not Access-protected.
- **No offline queue.** A note that comes back `unavailable` was not accepted;
  retry with the same id so a retry cannot duplicate.
- **Keep the versions on one line.** Build the shim from the same revision the
  hubs run; the flake pins that pairing for you.

## Check it

Ask the agent for `nodes`: the home nodes appear as `edger::…` and `pc::…`.
`job_list` on one returns its jobs. `kudo-shim doctor <session-id>` prints a
registration and callback report from a consumer-only connection, without
registering another session.
