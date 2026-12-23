---
name: kudo-puppet-spawn
description: Spawn a remote puppet session from a node's `puppet` choice recipe, pair as a controller in one step, and record the job so `/kudo-puppet-release` tears it down cleanly. Use on "/kudo-puppet-spawn <variant> <cwd> [node]" or "spawn a puppet".
---

# kudo-puppet-spawn — start and connect a remote puppet in one step

Executes the whole spawn-and-pair flow in **one step** — preflight rules, start
the job, wait for registration, connect as a `/kudo-puppet-drive` controller,
record the job, and report `<target id> code <code>, connected`. Do not make YJ
poll, sleep, or run `enable`/`hook`/`state` by hand.

## Rules (read before calling any job tool)

- **NEVER call `job_wait` on a puppet job**: a puppet is an interactive session
  that stays alive until released; `job_wait` will just hang until timeout.
- **NEVER call `job_tail` on a puppet job**: TUI scrollback is noisy terminal
  output; use `job_screen` only (current 120x40 frame).
- **Select puppets by session id, never by node label**: a session's reported
  node is whatever its shim advertises and need not match the spawning node.
- **Ownership**: the spawned job belongs to **this driver's workspace** (the
  shim's caller `cwd`), so only this driver (or the kudo console) can `job_kill`
  it.

## 1. Resolve node, variant, cwd, and check rules BEFORE starting

1. **`node`**: if omitted, call `nodes`. If exactly one node offers `puppets-0`
   (`choice-recipes`), use it; otherwise ask YJ which node to spawn on.
2. Call **`recipes(node)`** and **`job_rules(node)`** before calling `job_start`:
   - If `variant` or `cwd` is missing or not in the `puppet` choice recipe's
     listed `variants` / `cwds`, list the choices as **plain text** and stop,
     asking YJ to rerun with them (do not rely on an interactive question tool
     that may be unavailable or denied in `dontAsk` mode). Never pick a default,
     never guess or pass free text, and never spawn multiple puppets to cover
     an ambiguous choice.
   - Expand the chosen `variant` to its exact argv from `recipes(node)` and
     check whether `job_rules(node)` has a matching `allow` rule (seed or
     standing) for that exact argv (and no `deny` rule).
   - If **no `allow` rule matches**, tell YJ plainly:
     `this will need your approval in the console` before/when starting so a
     `PendingApproval` job never sits unexplained.

## 2. Start the choice recipe

```
job_start {
  "node": "<node>",
  "name": "puppet",
  "node_recipe": true,
  "variant": "<variant>",
  "cwd": "<cwd>",
  "worktree": true   // omit or false for read-only puppets sharing the checkout
}
```

- Pass `"worktree": true` for writing puppets so each puppet gets its own
  node-derived git worktree and `puppet/<hex>` branch (read-only puppets can
  keep sharing `<cwd>`).
- Keep `<job-id>` and, when `worktree: true`, the returned `worktree` path and
  `branch` name.
- If the reply says the job is waiting for the author's verdict (`PendingApproval`)
  or was denied (`Denied`), report the job id and reply to YJ (reminding them to
  approve in the console if pending) and stop.

## 3. Wait for `puppet on.` and the live session id

1. Poll `job_screen(node="<node>", id="<job-id>")` every few seconds, up to ~90s,
   for the line:

   ```
   puppet on. id: <raw-id>  code: <code>
   ```

   Do not use `job_wait` or `job_tail`. If the job exits early or hits a
   blocking prompt on screen, show the screen to YJ, run
   `job_kill(node="<node>", id="<job-id>")` if still running, and stop.

2. Call `session_list` and find the live entry matching `<raw-id>` **by session
   id** (never match by node label — a session's reported node need not match
   the spawning node). Always use the **exact session id as `session_list`
   shows it** — when `<node>` is behind a peer hub, `session_list` carries the
   peer prefix (e.g. `edger::<raw-id>` or `hub::<raw-id>`), and a bare id fails
   with `UnknownSession`.

## 4. Connect as controller and record `target <-> job <-> node`

Perform all of these automatically (never ask YJ to run them):

1. Check `kudo-shim puppet status`:
   - `puppet off`: run `kudo-shim puppet enable --role drive` (keep `id` and
     `nonce`) and arm the wake for this session's harness (Claude Code:
     `kudo-shim puppet hook`; agy / kimi: arm background `kudo-shim wait-message`
     at the end of every turn).
   - `role=drive`: reuse the existing `nonce`; do **not** run `enable` again.
   - `role=target`: this session is a target, not a controller; tell YJ and stop.

2. Record the target, code, initial seq `0`, the spawned job + node, and (when
   spawned with `worktree: true`) the worktree path + branch so
   `/kudo-puppet-release` kills the exact right job and status shows where it
   works:

   ```
   kudo-shim puppet state --target <session-id> --code <code> --seq 0 --job <job-id> --node <node> [--worktree <worktree> --branch <branch>]
   ```

   `job=`, `node=`, `worktree=`, and `branch=` persist on that peer's record
   across `--seq` updates until `/kudo-puppet-release` removes the peer.

3. On the first connect only, drain old mail once (`session_messages`) and drop it.

4. Send `HELLO`:

   ```
   session_send {
     "target": "<session-id>",
     "id": "puppet-hello-<nonce>-<target-short>-1",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

5. Arm the wake (agy / kimi: start the background waiter unless one is running)
   and end the turn. When `PUPPET OK` arrives, report:

   ```
   <session-id> code <code>, connected
   ```

   (If spawned with `worktree: true`, include the worktree path and branch when
   reporting to YJ and note them in the first prompt to the puppet.)

## 5. Driving and releasing

After `PUPPET OK`, send prompts to `<session-id>` exactly as `/kudo-puppet-drive`
does — always numbered from `1`, incrementing by `1` each time, and persisted
before sending (without `#<n>` the target's `seq` stays at `0` and prompts are
refused):

1. Take `n = seq + 1` for that target and persist it:

   ```
   kudo-shim puppet state --target <session-id> --seq <n>
   ```

2. Send the prompt:

   ```
   session_send {
     "target": "<session-id>",
     "id": "drive-<nonce>-<target-short>-<n>",
     "body": "PUPPET <code> #<n>: <verbatim prompt>"
   }
   ```

3. Arm the wake (agy / kimi) and end the turn.

When finished, end it cleanly with `/kudo-puppet-release <session-id>` (select
by session id, never by node label).
