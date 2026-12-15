---
name: kudo-puppet-spawn
description: Spawn a remote puppet session from a node's `puppet` choice recipe, read its six-digit code from `job_screen`, connect as a controller, and record the job so `/kudo-puppet-release` tears it down cleanly. Use on "/kudo-puppet-spawn <variant> <cwd> [node]" or "spawn a puppet".
---

# kudo-puppet-spawn — start and drive a remote puppet session

Starts a puppet session on a node using its `puppet` choice recipe (`puppets.styx`),
pairs with it as a `/kudo-puppet-drive` controller, and records its job id and node
on the peer state so `/kudo-puppet-release` kills the job (and any `zellij-puppet`
session) when done.

## 1. Resolve node, variant, and cwd

- **`node`**: if omitted, call `nodes`. If exactly one node offers the `puppets-0`
  (`choice-recipes`) connector, use it; otherwise ask YJ which node to spawn on.
- **`variant` and `cwd`**: if either is missing or unknown, call `recipes(node)` to
  show the `puppet` choice recipe's listed `variants` and `cwds`, and ask YJ to
  choose from them. Never guess or pass free text.

## 2. Start the choice recipe

```
job_start {
  "node": "<node>",
  "name": "puppet",
  "node_recipe": true,
  "variant": "<variant>",
  "cwd": "<cwd>"
}
```

- Keep the returned `<job-id>`.
- If the reply says the job is waiting for the author's verdict (`PendingApproval`)
  or was denied (`Denied`), show the reply to YJ and stop — no rule allows that
  variant's argv on `<node>`.
- **Ownership note**: the spawned job belongs to **this driver's workspace** (the
  shim's caller `cwd`), so only this driver (or the kudo console) can `job_kill` it.

## 3. Wait for the six-digit code and session id

1. Poll `job_screen(node="<node>", id="<job-id>")` every few seconds, up to ~90s,
   for the line:

   ```
   puppet on. id: <raw-id>  code: <code>
   ```

   The harness may run a few setup commands before printing that line. If the job
   exits early or hits a blocking prompt on screen, show the screen to YJ, run
   `job_kill(node="<node>", id="<job-id>")` if it is still running, and stop.

2. Call `session_list` and locate the live entry matching `<raw-id>`. Use the
   **exact session id as `session_list` shows it** — when `<node>` is behind a
   peer hub, `session_list` carries the peer prefix (e.g. `edger::<raw-id>` or
   `hub::<raw-id>`), and a bare id fails with `UnknownSession`.

## 4. Connect as controller and record the job

Follow the same controller connect steps as `/kudo-puppet-drive`, recording the
spawned job on the peer entry:

1. Check `kudo-shim puppet status`:
   - `puppet off`: run `kudo-shim puppet enable --role drive` (keep the printed
     `id` and `nonce`) and arm the wake for this session's harness (read from
     `session_list`: Claude Code runs `kudo-shim puppet hook`; agy arms the
     background `kudo-shim wait-message` waiter at the end of every turn).
   - `role=drive`: reuse the existing `nonce`; do **not** run `enable` again.
   - `role=target`: this session is a target, not a controller; tell YJ and stop.

2. Record the target, its six-digit code, initial sequence `0`, and the spawned job
   and node:

   ```
   kudo-shim puppet state --target <session-id> --code <code> --seq 0 --job <job-id> --node <node>
   ```

   `job=` and `node=` are stored on that peer's record in puppet state and
   preserved across `--seq` updates until `/kudo-puppet-release` removes the peer.

3. On the first connect only, drain old mail once (`session_messages`) and drop it.

4. Send `HELLO`:

   ```
   session_send {
     "target": "<session-id>",
     "id": "puppet-hello-<nonce>-<target-short>-1",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

5. Arm the wake (agy: start the background waiter unless one is running) and end
   the turn.

Once `PUPPET OK` arrives, drive the target normally as in `/kudo-puppet-drive`.
When finished, end it with `/kudo-puppet-release <session-id>` so the recorded job
is killed cleanly.
