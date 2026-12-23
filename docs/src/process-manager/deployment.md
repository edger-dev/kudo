# Deployment

Three binaries, and three quiet lines that are load-bearing.

## Binaries

| Binary | Role |
|---|---|
| `kudo-node` | The supervisor daemon. One per machine. |
| `moco-pty-holder` | Holds one job — a `@Terminal` job's pty, and every job's exit. Spawned by the daemon. |
| `kudo-shim` | The MCP server. One per workspace, launched by the agent. |

`moco-pty-holder` must be installed **beside** `kudo-node`, or named by
`KUDO_PTY_HOLDER`. The daemon says so at startup if it cannot find one.

## The unit

```ini
[Service]
ExecStart=/usr/local/bin/kudo-node
Restart=always

KillMode=process
Environment=MOCO_DIR=/var/lib/kudo-node
Environment=KUDO_PTY_HOLDER=/usr/local/bin/moco-pty-holder
```

Those last three lines look like clutter. They are the deployment, and each is
asserted by a test because each is only noticed by its absence, at the worst
possible moment.

**`KillMode=process`.** systemd's default signals every process in the unit's
cgroup — which is every job the daemon supervises. A routine `systemctl restart`
would take down the servers and builds the supervisor exists to keep alive, so
*a job outlives any one client* would be false exactly while deploying a new
version of the thing responsible for keeping them alive. `process` signals only
the daemon; its jobs keep running and are re-adopted when it returns.

**`MOCO_DIR`.** The state directory must be **stable across restarts**. The
default is a per-process directory — correct for a library, ruinous for a
daemon: a supervisor handed a fresh directory on every start re-adopts nothing,
boots nothing, and forgets every port it ever allocated. Nothing fails loudly;
it simply comes up empty.

**`KUDO_PTY_HOLDER`.** Every job runs under the holder: it outlives the daemon
and writes the job's exit beside its output, so a job that ends while the daemon
is down — a deploy that restarts the node, run through the node — still reads
back how it ended. The daemon finds it through `KUDO_PTY_HOLDER`, or beside its
own binary. Without one, jobs still run, but `@Terminal` jobs lose their live
terminal whenever the daemon restarts, and any job still running across a
restart reads `outcome-unknown` ("the node restarted under it") once it ends:
the new daemon is not its parent and cannot collect its exit. Deploy the holder
and the daemon from the same build: an older holder does not know log jobs, and
every log job would end at once with the holder's error code.

## The node manifest

`$MOCO_DIR/moco-processes.styx` declares what *this machine* runs, independent
of any checkout. Entries with `autostart @Boot` start when the daemon does.

```styx
proc ({name housekeeping, argv (/usr/local/bin/sweep),
       cwd "/var/lib/kudo-node", autostart @Boot})
```

A node entry must declare an **absolute `cwd`** — there is no workspace root to
fall back on, and an ambient working directory for a system service is a bug
that gets blamed on something else later.

Every entry left manual (no `autostart`) is a **recipe**: a named command the
node offers. Any
session on any host can list them (`recipes`) and start one by name
(`job_start` with `node_recipe`), so an agent need not know the exact argv —
which also keeps store paths out of what agents have to remember. An `about`
says what each is for:

```styx
proc ({name refresh-cookie, argv (/home/me/.local/bin/refresh-cookie),
       cwd "/home/me", about "refresh the browser session cookie"})
```

A recipe names a command; it does not grant one. Its start goes through the
gate exactly as an ad-hoc start of the same argv would, so allow it in the
node's rules if it should run unasked. The job belongs to whoever started it
(`node:refresh-cookie` in the listing), and a restart reads the node's
manifest again. Entries with `hosts` are recipes only on those nodes.

Boot is `ensure`, not `start`: re-adoption runs first, so a job the previous
daemon left running is left alone rather than started a second time alongside
itself. It also runs **before the hub is dialed** — these are the machine's own
services, and making them wait on a transport would tie a local concern to a
remote one.

## Environment

**`kudo-node`** — `MOCO_DIR` (state directory), `NODE_ID` (defaults to the
hostname; a shim on the machine reads it too, to know its own node), `NODE_LINK` (default `stable`), `HUB_ADDR` (or argv[1]),
`KUDO_FLEET_CONFIG` (path to a Styx fleet config file — `repos`, `nix`,
`incus`, `status_interval_secs`, `proxy_env`, the same shape as `moco-node`'s
config — to embed the RFC-0008 fleet cells `repo-0`, `nix-0`, `incus-0` under
this node and publish retained `fleet.<node>.<cell>` snapshots),
`KUDO_FLEET_ENABLED=1` (auto-detect Nix profile generations only, no repos or
incus), `KUDO_FLEET_STATUS_INTERVAL_SECS` (default `60`),
`KUDO_JOB_CONNECTOR` (default `jobs-0`), `KUDO_RULES_CONNECTOR` (default
`rules-0`; the read-only effective-rules capability), `KUDO_PTY_HOLDER`,
`MOCO_PORT_RANGE` (default `10000-19999`), `KUDO_FILES_INCOMING` (default
`$MOCO_DIR/incoming`), `KUDO_FILES_MAX_BYTES` (default `4194304`),
`KUDO_FILES_MAX_SENDER_BYTES` (default `67108864`), `KUDO_FILES_MAX_SENDER_FILES`
(default `256`), and `KUDO_FILES_MAX_TOTAL_BYTES` (default `268435456`). The
`files-0` connector stores incoming `session_send_file` payloads under the
incoming root, one subdirectory per sender, without overwriting or executing
anything. `HUB_AUTH_TOKEN` optionally requires
that exact token on every connection; see [Remote inbox
notes](../contexts/intake.md) for its transport boundary and the
`KUDO_INTAKE_*` receiver settings.

### Provisioning `session_send_file` policy on NixOS

`kudo-shim` refuses a symlink at `/etc/kudo/send-file.json` and requires a
root-owned regular file that is not group- or other-writable. NixOS
`environment.etc` entries default to `mode = "symlink"`, which the loader
refuses; set an explicit `mode` so NixOS copies the file into `/etc` instead:

```nix
environment.etc."kudo/send-file.json" = {
  mode = "0644"; # any non-symlink mode copies the file rather than linking it
  user = "root";
  group = "root";
  text = builtins.toJSON {
    allowed_roots = [ "/home/yj/shared" ];
    allowed_destinations = [ "office-personal" ];
    require_attestation = true;
  };
};
```

Two trust boundaries apply (see [Agent tools](./tools.md#writing)):

- **Sender provenance:** hub connectors receive no authenticated caller
  identity, so `incoming/<sender>/` is asserted by the sending shim. The
  receiving session must treat the notification's hub-authenticated `from` as
  authoritative and check that it matches the path.
- **Shim-only enforcement:** the policy restrains a session that uses the MCP
  tool, not one that can bypass the shim and call the hub or `files-0` directly
  (for example with a hub token or key readable by that session). Only the
  shim's own `HOME` is consulted when refusing bare-home and credential roots.

**Keeping the hub key away from a confined session.** In a container where the
agent session runs as the same uid as `kudo-shim` and can read
`~/.config/kudo/hub.key`, it can dial the hub directly with that key. Making
the key root-owned alone is not enough: a same-uid session can read the shim's
environment (`/proc/<pid>/environ`) or inspect its process memory. Real
containment needs a separate uid for the agent session (so neither the key file
nor the shim's process is readable), a host-side broker that holds the key
outside the container, or a container/VM boundary. Without one, treat the
sender policy as guardrails for a cooperative session, not a hard security
boundary. Run only one `kudo-node` process per incoming root: the quota lock is
in-process and does not serialize two daemons sharing a directory.

### The node's environment is every job's

A puppet and every other job is a child of the node, so it inherits the node's
environment, not the user's login shell. A service starts with almost none of
what the shell sets (a systemd user unit, a launchd agent), and anything a
job needs at run time has to be in the node's own environment:

- **Proxy.** `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` (internal hosts in the
  no-proxy list), when outbound traffic goes through a proxy. Node.js tools,
  MCP servers included, also need `NODE_USE_ENV_PROXY=1` to honour them.
- **Certificates.** `SSL_CERT_FILE` and `NIX_SSL_CERT_FILE` for a private CA
  bundle, and `NODE_EXTRA_CA_CERTS` for Node.js.
- **The agent harness.** `KUDO_AGENT_HARNESS` (`claude` or `kimi`) selects the
  harness reported in session discovery. Interactive Kimi also needs `script`
  from util-linux; kudo's Home Manager module installs it.

When the login shell sets these from a file it sources, give the unit the same
file rather than copying values:

```ini
[Service]
EnvironmentFile=%h/.config/proxy.env
```

A puppet that cannot reach a host, or finds its MCP servers missing, is most
often missing one of these: compare what the running node has (on Linux,
`tr '\0' '\n' < /proc/$(pgrep -xo kudo-node)/environ`) with the shell's `env`.

### Every node is governed

`kudo-node` always runs its registry **governed**: an ad-hoc start is matched
on its exact argv against the node's rules before anything spawns. A matching
allow runs, a matching deny never spawns, and anything else **waits for a
verdict** from the console — allow once, allow always, deny once, deny always
— and is denied if none arrives in time. The "always" verdicts write the
node's standing rules (`standing-rules.styx` in the state directory), on top
of the seed. A governed start that carries an environment is refused.

- `KUDO_NODE_RULES` — the seed: a Styx file of exact argvs, e.g.

  ```
  allow ((df -h /) (uptime))
  deny ((rm -rf /))
  ```

  Unset, there are no rules, so every command waits for a verdict. A file
  that is named but missing or broken stops the node from starting.
- `KUDO_NODE_ALLOWED_ROOT` — every job's cwd must resolve inside it (default
  `/`). An ad-hoc start from another machine that names no cwd runs here.
- `KUDO_APPROVAL_TIMEOUT` — seconds a request waits for a verdict (default
  1800).

Every attempt, denials included, is appended to `audit.styxl` in the state
directory.

Declared jobs pass the gate too — boot entries, `ensure`, named starts and
restart-policy respawns. Put their argvs in `KUDO_NODE_RULES`, or each one
waits for a verdict (the node's boot line counts those as *waiting*).

        The standing rules and the audit live where the node's own jobs, running as
the same user, can write: until governed jobs run as another user, the seed
(read-only, from the Nix store) is the only rule source a job cannot touch.

**`kudo-shim`** — `KUDO_HUB_ADDR`: required for a session that only offers
the job tools; optional for a context-bound session (`KUDO_CONTEXT` set), which
dials the hub when a job tool first needs it and serves its context tools without
one. `KUDO_SESSION_ID`: a logical bare-session id shared by every MCP process
launched for one agent; unset generates a per-process UUID. `KUDO_AGENT_HARNESS`
records the launching harness in session discovery. Bare accepted messages use
`KUDO_CONTEXT_STORE` when set, else `$XDG_STATE_HOME/kudo/sessions` or
`~/.local/state/kudo/sessions`. `HUB_PRIVATE_KEY_FILE`: this machine's Ed25519
private key; consumer and session lanes sign the hub's fresh challenge instead
of sending a shared token. Reconnects retain the same key. `HUB_AUTH_TOKEN`
remains available only for migration. A machine that is only a client — no
node or context binding — is set up as in [A remote MCP client](./remote-client.md);
generating a compatible identity key is in the hub README's [Generating a
key](https://github.com/edger-dev/hub#generating-a-key). The context store's
mirror: see [The context store mirror](../contexts/mirror.md).

## Checking it works

```console
$ kudo-node 127.0.0.1:7777
boot: started 1 node job(s)
kudo-node NodeId("alpha") link LinkLabel("stable") dialing hub at 127.0.0.1:7777 …
```

Then, from a workspace, `nodes` should list the machine and `job_list` should
show the boot job owned by `[system]` — running if its argv is in the seed
rules, pending a verdict if not. Restart the daemon and run `job_list`
again: the same jobs, the same ids, the same ports. If they vanished,
`MOCO_DIR` is not set.
