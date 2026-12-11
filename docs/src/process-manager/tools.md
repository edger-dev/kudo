# Agent tools

The MCP shim exposes the supervisor to an agent. It runs **one per workspace**,
launched in the project directory — that directory is how the engine knows which
workspace a write belongs to, so nothing has to be configured.

Set `KUDO_HUB_ADDR` to the hub's address. Every node is reached through the hub;
there is no local listener to fall back on. A worker session is the exception:
its worker tools (`context_read`, `pull`, `submit`, `release`, `evidence`,
`inbox`) reach
the context store directly, so it starts without a hub — the job and node tools
are then not offered, or, if a hub address is set but the hub is down, answer
"no hub" and are tried again on the next call.

## Reading

| Tool | Use it for |
|---|---|
| `nodes` | What machines and connectors exist. |
| `job_list` | Every job on a node, with owner, status and port. |
| `recipes` | A node's own named commands: what each is for, what it runs, where. |
| `job_rules` | A node's effective job rules: the merged seed and standing allow/deny argvs, each with its exact argv and source. Read-only; a node without the rules connector is named. |
| `job_read` | A job's findings, through its machine view. **Prefer this.** |
| `job_screen` | What a redrawing job looks like right now. |
| `job_tail` | Exact output; pass `next_offset` to resume. |
| `job_stats` | CPU and memory, now and at peak. |
| `session_list` | Live agent sessions on this hub and its one-hop peers. |
| `session_messages` | Retrieve and drain this session's pending direct messages. |
| `session_probe` | Check registration freshness and callback responsiveness without sending a message. |

## Writing

| Tool | Use it for |
|---|---|
| `job_start` | Start a declared job by name — this workspace's, or with `node_recipe` one of the node's recipes. |
| `job_start_adhoc` | Run something not in the manifest. With no `cwd` it runs in this session's directory on this machine's node, and in the node's allowed root (`/` unless the node sets one) on any other. This machine's node is `KUDO_NODE`, else `NODE_ID`, else the hostname — the name the node goes by. On a governed node an argv no rule allows waits for the author's verdict, and the reply says so. |
| `job_wait` | Wait for a job to end (approval included); says how, and under which authority. |
| `job_ensure` | Bring up `@Session` jobs; safe to re-run. |
| `job_restart` | Re-read the declaration and start again. |
| `job_kill` | Stop a job. Its record and output stay readable. |
| `job_clear` | Remove finished entries. Never signals anything. |
| `session_send` | Send a direct text message to a live session; delivered means its local mailbox accepted it. |
| `session_send_file` | Send one regular file to a live session's node without passing bytes through the model; see below. |

Every job tool takes `node`, plus optional `link` and `connector`.

**Sending a file.** `session_send_file` takes `target` (a session id from
`session_list`, including `<peer>::<id>`), `path` (on the sender's node),
optional `file_name`, optional retry `id`, and `attestation: true`. The sender
refuses symlinks escaping its allowed roots, non-regular files, files over the
cap (default 4 MiB), and disallowed destinations before sending. The target
node's `files-0` connector writes atomically under
`<node state>/incoming/<sender>/<file_name>`, never overwrites different
content, and verifies sha256 before the target session receives a short
notification naming only the path, size, sha256, transfer id, and sender.

The sender reads `/etc/kudo/send-file.json` (override with
`KUDO_SEND_FILE_POLICY`). The file must be owned by `root` and not writable by
group or others, so a session cannot rewrite the policy that restrains it. A
missing or invalid policy denies every send:

```json
{
  "allowed_roots": ["/home/yj/shared", "/etc/home-manager"],
  "allowed_destinations": ["office-personal", "hub::review-*"],
  "require_attestation": true
}
```

`allowed_destinations` matches the target session id or its node name, with a
trailing `*` as the only wildcard. Roots must stay specific: `/`, bare home
directories (`/root`, `/home/<user>`, `/Users/<user>`, or the shim's own
`$HOME`), `/etc`, `/nix`, `/nix/store`, and any root equal to or under
`/etc/kudo`, `.ssh`, `.gnupg`, or `.config/kudo` are refused (only the shim's
own `HOME` is consulted for the home-directory check).
`KUDO_SEND_FILE_MAX_BYTES` overrides the sender cap; on the node,
`KUDO_FILES_INCOMING` overrides the incoming root, `KUDO_FILES_MAX_BYTES`
overrides the per-file cap (default 4 MiB), and `KUDO_FILES_MAX_SENDER_BYTES`
(64 MiB), `KUDO_FILES_MAX_SENDER_FILES` (256), and `KUDO_FILES_MAX_TOTAL_BYTES`
(256 MiB) bound the incoming root against disk exhaustion. Stale `.tmp-*` files
older than five minutes are swept across sender directories on receive. If the
target node runs no `files-0` connector, the call fails naming the node rather
than falling back to a message.

**File trust boundaries.** Hub connectors receive only `(method, payload)`, not
an authenticated caller identity, so the `<sender>` directory name is asserted
by the sending shim. Treat the notification's `from` — which the hub does
authenticate — as the authoritative sender, and confirm it matches the path
before trusting provenance. Likewise, the sender policy is enforced inside the
sender's shim: it restrains a session that uses the MCP tool, not one that can
bypass the shim and call the hub or `files-0` directly with a hub credential
readable by that session. Keep hub keys out of confined sessions, or rely on
container/OS boundaries for hard isolation.

**Sessions are live, not jobs.** `session_list` shows registered agent sessions,
including one-hop peers as `<peer>::<session-id>`. `session_send` uses that id and
returns `delivered <message-id>` only after the receiving shim accepts the message.
Unknown and offline sessions are errors; there is no hub-side offline history.

A listing is a registration snapshot, not proof of reachability. `session_probe`
returns timestamped checks with `ok`, `failed`, `unsupported`, and `unknown`
statuses. `SessionService.ping` checks only the callback; it does not prove
mailbox admission. `kudo-shim doctor <session-id>` prints the same report from a
consumer-only connection without registering another session.
Worker sessions receive pending messages as their next Stop-hook prompt, with the
authenticated sender and reply address. Bare sessions retrieve theirs with
`session_messages`, or wake on them in [puppet mode](./puppet.md). Kudo never
types a message into a terminal implicitly.

A harness may run several MCP clients for one agent. Its launcher should give all
of them the same `KUDO_SESSION_ID`: they appear once in `session_list` and share
one locked local mailbox, so a message accepted through any registration can be
drained through any of them. Without that variable a bare shim generates its own
UUID. Accepted messages stay in the local mailbox until drained; the hub itself
still has no offline queue or history.

## Things worth knowing

**Reads are global, writes are not.** You can list and read every job on the
machine; you may only stop or restart jobs your workspace owns. A refusal names
the owner.

**A timeout is not a failure.** If a call exceeds its budget the reply says the
work may still be running. Treat it as unknown, not as "nothing happened" —
otherwise you start the same work twice.

**Every node is governed.** An ad-hoc command no rule allows waits for the
author's verdict (from the console); `job_wait` it. A worker traces each job
it starts, and its end when it sees it, in its context's trace (`job-start`,
`job`), the job id pointing into the node's audit. The end record keeps the
first and last 2 KB of the job's output, and the replies of `job_start`,
`job_wait` and `job_tail` name each record (`kino://…`) for a submission to
cite.

**`job_kill` is a stop, not a crash.** A stopped job is not restarted, whatever
its restart policy says: an explicit stop must not be fought by the supervisor.
A job that *crashes* is restarted according to its policy.

**Resource limits are advisory.** `job_stats` reports a breach and nothing acts
on it — not the supervisor, and not you. A job over its ceiling is
overwhelmingly the job someone is diagnosing.

**`job_clear` removes tombstones only.** A crashed job lingers so you can see
*that* it died and read its last output. Clearing never signals a live job, and
never moves a declaration's port.
