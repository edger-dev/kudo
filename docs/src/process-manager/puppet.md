# Puppet mode

`session_send` reaches any live session in the mesh, but a bare session only
sees its mail inside a turn the user starts. Puppet mode closes that gap: a
target session is woken by its own mailbox, and a controller session forwards
the user's prompts to it and shows the answers.

## The wake

`kudo-shim wait-message` waits on the session's local mailbox — the same files
the shim's `session_messages` tool drains — and exits 2 with the rendered mail
on stderr when something arrives. Installed as a Claude Code `Stop` hook with
`asyncRewake`, that exit wakes an otherwise idle session; the stderr arrives
as a system reminder. No polling turn is spent.

The hook is inert unless puppet state exists for its session, so one hook in
the workspace settings serves every session in it. The waiter finds its
session from `--session`, then `KUDO_SESSION_ID`, then a mapping the shim
writes at startup against its direct parent — the CLI. Hooks inherit the CLI's
environment, not the MCP server's, and only an MCP launcher that sets
`KUDO_SESSION_ID` bridges the two. The mapping lives under
`~/.local/state/kudo/cli`, outside the store, and carries the store the shim
actually uses, so a hook whose own environment resolves a different store
still finds the right mail and state. It is written for the direct parent
only: a shared ancestor (a tmux server) would let one session resolve to
another.

A session reports its harness as `KUDO_AGENT_HARNESS` when the launcher sets
it, else as the first recognized CLI above the shim — `claude`, `agy`, `kimi`
(or `kimi-code`) — and only then `unknown`. That is what lets the skills
choose the right wake; for `unknown` they ask rather than guess.

Each `Stop` starts a new waiter and supersedes the old one. A superseded
waiter that already took mail puts it back before exiting; only the newest
waiter wakes the session, and each wake carries one message, so one prompt is
run per turn.

### Claude Code

The skills install the Stop hook with a command, not a hand-merged file:

```
kudo-shim puppet hook [--session <id>] [--settings <file>]
```

It merges one `wait-message` Stop hook (`timeout` 86400, `asyncRewake` true)
plus `UserPromptSubmit` and `Notification` status hooks (`timeout` 10) running
`kudo-shim puppet notify <event>` into `.claude/settings.local.json`, preserving
every other setting, updates them when the session id changes, and is
idempotent. Without `--session` the commands are bare, so every hook resolves
its own session and store; `--session` is a fallback for a session that cannot
be resolved. `--remove` takes only those three hooks out. Claude Code reloads
settings edits; if a session does not pick one up, restart it. The workspace
must be trusted for project hooks to run. The wake needs a long-lived interactive
session — async hooks are killed in headless `-p` runs.

### Target status to the driver

Once a target has accepted a controller, `puppet notify` sends one short
message to the controller on two events:

- `UserPromptSubmit` with a `PUPPET <code> #<n>:` prompt (bare or wrapped in
  Claude Code's `<task-notification>…Stop hook blocking error…` wake): `PUPPET
  STATUS #<n>: started`, and records `n` in `started_seq` without advancing
  `seq`, which stays the model's last-completed-prompt marker.
- `Notification` (a permission prompt or idle wait): `PUPPET STATUS #<n>:
  waiting — <one line, at most 200 chars>`, deduplicated per `(n, message)` so a
  repeated notification does not wake the driver again. There is no PostToolUse
  heartbeat.

The hook is inert (exit 0, no output) when the session is not a target with a
controller. Hooks inherit the CLI's environment, not the MCP wrapper's, so the
shim records the hub address, the default `~/.config/kudo/hub.env`, and its
`SessionInfo` in `<mailbox-parent>/puppet/<session>.hub`. `puppet notify` loads
those (process environment wins), dials a short-lived session lane with the
target's own `SessionInfo` — safe alongside the live shim because the hub
reference-counts registrations per session id — and bounds the whole exchange
to 3 seconds. An unreachable hub never stalls the CLI.

### agy

agy's hooks are synchronous — a `Stop` hook holds the agent loop for as long
as it runs — so there is no `asyncRewake`. agy does resume an idle agent when
a background task it started finishes, with the task's output and exit code.
The skills use that: in agy the waiter is a background command, not a hook.

```
run_command  kudo-shim wait-message   (WaitMsBeforeAsync 500 → background)
```

The agent arms it as the last step of every turn while puppet state exists,
and only when no waiter task of its own is still running: a second waiter
would supersede the first, whose exit-0 completion is a wake with no mail.
Exit 2 carries one message; exit 0 with no output is a superseded or disabled
waiter; exit 0 with output is an error. When mail is already waiting, the
waiter returns before `run_command` backgrounds it, so the tool result itself
is the wake and must be handled in the same turn — the mail is already taken
from the mailbox. Nothing else changes — the background command's ancestors reach the
agy process that started the shim, so the by-CLI mapping resolves its
session, and `puppet disable` still ends a running waiter.

### Kimi Code

Kimi Code's `Stop` hooks are capped at 600 seconds and do not chain a second
continuation turn, so they cannot serve as a multi-turn puppet wake. Instead,
Kimi uses the same background-waiter pattern as agy via its `Bash` tool:

```
Bash  command="kudo-shim wait-message"  run_in_background=true  disable_timeout=true
```

Before ending each turn while puppet state exists, the agent checks `TaskList`
(`active_only: true`) so it does not supersede an already-running waiter, and
starts one if none is running. When `wait-message` exits 2 with mail on stderr,
Kimi resumes the idle session with a `task.failed` `<notification>` pointing at
`<output-file>`, which the agent reads (`Read` or `TaskOutput`) and handles as
the wake. Exit 0 arrives as `task.completed` with an empty output file when
superseded or disabled (or non-empty output on error).

Other harnesses without either mechanism still need their own wake; the mailbox
and `wait-message` are harness-independent.

## The protocol

Puppet mode is for agent sessions and their live messaging. The two roles are
enabled per session with `kudo-shim puppet enable
--role target|drive|both`; state (role, code, controller, target, last prompt
number, pairing nonce) is a small file under the mailbox parent. Only bodies
beginning `PUPPET ` are acted on.

A session can hold **both** capabilities at once (`role=both`): it is an
inbound target (its own code, controller, `seq`, `started_seq`) and an outbound
controller (its own peers, codes and sequences) in the same state file, with
the target side (`target_code`, `target_seq`) kept apart from the controller
mirror. Adding one role never wipes the other: `puppet enter` on a drive
session adds the target without losing peers; `puppet enable --role drive` or
`puppet spawn` on a paired target adds drive without losing its code,
controller, sequence or readiness. Legacy `target` and `drive` `.state` files
load unchanged.

Role-specific removal preserves the other capability: `puppet exit --role
target` (after sending `PUPPET BYE`/`QUIT` handling) drops the target side and
keeps drive; `puppet release` on the last peer drops drive and keeps the
target; `puppet exit --role drive` drops drive; `puppet disable` clears
everything.

On an unpaired both-role session, `wait-message` (the bare Stop hook used by
Claude Code and Codex wrappers) wakes only for a `PUPPET HELLO` with the inbound
code and a `FROM` id matching the authenticated envelope sender. After pairing,
only that controller's mail wakes it, including a reconnect from the same
controller. Lower-peer replies, unrelated mail, and a HELLO claiming another
sender's id stay queued in their original order. Collect lower-peer mail
manually with `session_messages`, or wait for it with `kudo-shim wait-message --lower`.
Pure target and pure drive sessions keep their original wake behavior.

```
target → controller        controller → target
  PUPPET OK                  PUPPET HELLO <code> FROM <id>
  PUPPET DENIED              PUPPET <code> #<n>: <prompt>
  PUPPET STATUS #<n>: …      PUPPET <code> QUIT
  PUPPET REPLY #<n>: …
  PUPPET BYE
```

A target accepts a correct-code `HELLO` from the authenticated sender. On a
pure target, a later correct-code `HELLO` can replace the controller; the old
controller is told `BYE` best-effort and the new controller numbers prompts
from 1. On a both-role target, the default wake will not accept a HELLO from a
different sender while an upstream controller is recorded. The target runs
one prompt per wake, records its number, and replies with id
`reply-<id of the prompt message>` so a retried prompt is not run twice. Three
wrong codes and it leaves. A controller records each target's code and sequence
independently and shows replies unchanged: `/kudo-puppet-drive` lets the agent
choose when to prompt which target, while `/kudo-puppet-prompt` forwards every
prompt YJ types verbatim to one target (a prompt beginning `local:` runs
locally instead).

Message ids carry a random per-pairing nonce plus the full target id (`puppet-hello-<nonce>-<target>-<attempt>`,
`drive-<nonce>-<target>-<n>`, …). The mailbox remembers every id it has delivered, so a
fixed id would be silently dropped on a later pairing with the same code; the
nonce makes re-entering with a chosen code work, and the connect attempt keeps
a same-session reconnect from colliding.

The code keeps stray mail in the same mesh from being executed; it is not a
security boundary. The hub's authenticated identity is.

### Controller state and release

A controller (`--role drive`) tracks every target it drives independently. Each
target record holds the target's session id, six-digit code, and last sent
prompt number (`seq`), plus any spawned job, worktree, and fixed pool owner:

```
kudo-shim puppet state --target <id> [--code <code>] [--seq <n>]
kudo-shim puppet status        # prints peer=<id> code=<code> seq=<n> per target
kudo-shim puppet release [--target <id>]
```

`state --target` also mirrors that target to the legacy top-level `target`,
`code`, and `seq` fields; recording a new code for a known target without an
explicit `--seq` resets its sequence to 0. `release` removes one target (the
most recently recorded one when `--target` is omitted) and re-mirrors the last
remaining target. While other targets remain, the controller stays in puppet
mode and its mail wake stays armed; releasing the last target disables puppet
mode and removes the generation token so a running `wait-message` exits 0.
On a both-role session releasing the last peer drops only the drive capability
and keeps the target role; `puppet disable` still drops every role at once.

## Automated spawn and launcher enter

`puppet_spawn {node, variant, cwd, worktree}` is the normal driver entry point.
It validates the node's `puppet` choice recipe, enables drive mode, installs the
Claude wake hook when needed, starts the job, and waits up to 90 seconds for a
structured ready record and the exact live session id. It then records the peer
and its job, sends HELLO from the driver's existing identity, and returns only
after the target's authenticated `PUPPET OK`. Pairing claims only the `OK` or
`DENIED` for its own HELLO; other messages stay queued in place. The JSON result
includes `target`, `code`, `job`, `node`, any `worktree` and `branch`, and elapsed `ready_ms`.
Pending approval, denial, early exit, timeout, and messaging failure are errors;
a failed pairing cleans up its owned job and partial peer state. The equivalent
CLI is:

```
kudo-shim puppet spawn [--session <id>] --node <node> --variant <variant> \
  --cwd <path> [--worktree] [--timeout-s 90]
```

The yolo launcher preassigns `KUDO_SESSION_ID` and runs this before the model:

```
kudo-shim puppet enter --session <id> --harness <claude|agy|kimi|dsh>
```

Enter enables target mode, installs Claude hooks, drains old mail once, prints
`puppet on.`, and atomically writes `{session, code, shim, config, entered_at}`
beside the node-allocated controller file. `puppets-0` `ready` returns that
record by job id, so no driver reads terminal output. Re-entering preserves the
code and readiness timestamp and does not drain a newly arrived HELLO. One
minimal initial model turn remains: agy/Kimi must create their background task,
and Claude's first Stop hook runs when that turn ends.

For a target harness without MCP, protocol replies use the same recorded
identity as the target instead of registering a fresh sender:

```
kudo-shim puppet send --session <target-id> --target <controller-id> \
  --id <message-id> --body 'PUPPET OK'
```

## Warm single-use pool

`puppet_claim` accepts the same arguments as `puppet_spawn`. On yolo it
atomically renames a matching idle record to a claimed record before pairing;
two concurrent claims therefore cannot receive the same puppet. Records match
node, variant, cwd, worktree mode, the canonical shim path, and launcher
configuration. Dead, stale, rebuilt, or reconfigured entries are not handed out.
A claimed puppet is never returned to the pool. A miss uses `puppet_spawn`, and
a successful claim starts at most one guarded replacement in the background.
Pool storage is yolo-local in v1; a remote driver calling `puppet_claim` falls
back to an ordinary spawn.

Pool jobs are owned by an explicit fixed pool directory through
`WireCaller::Session`, without changing the shim process's cwd. The claimed peer
records `owner=`. Release calls `puppet_pool_release {target}` (or `kudo-shim
puppet pool-release --target <id>`) after QUIT and before releasing the peer
state, so the kill works from any driver cwd; ordinary spawned jobs still use
`job_kill`.

Node GC distinguishes pooled idle jobs from abandoned ordinary spawns. Pooled
unpaired jobs survive the normal ten-minute unpaired timeout but expire after
twenty hours. Once claimed and paired, the normal controller-absence GC applies.

## Skills

| Skill | Side | Does |
|---|---|---|
| `/kudo-session-list` | either | lists live sessions, ids, nodes, harnesses |
| `/kudo-puppet-enter` | target | uses launcher enter or performs it once, shows the code, arms the wake |
| `/kudo-puppet-spawn` | controller | starts and pairs with `puppet_spawn`; uses `puppet_claim` for a warm puppet |
| `/kudo-puppet-exit` | target | tells the controller `BYE`, clears state |
| `/kudo-puppet-drive` | controller | orchestrates one or more targets; the agent decides when to prompt which target, without hijacking user prompts |
| `/kudo-puppet-prompt` | controller | single-target pass-through: forwards every prompt YJ types verbatim, with `local:` escape |
| `/kudo-puppet-release` | controller | sends `<code> QUIT` to one target, waits for `BYE`, releases it (ends the wake on the last target) |

Names follow `kudo-<noun>-<verb>`, like the MCP tools' `session_list` and
`job_list`.
