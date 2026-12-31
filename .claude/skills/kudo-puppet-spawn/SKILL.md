---
name: kudo-puppet-spawn
description: Spawn a remote puppet session from a node's `puppet` choice recipe, pair as a controller in one call, and record the job so `/kudo-puppet-release` tears it down cleanly. Use on "/kudo-puppet-spawn <variant> <cwd> [node]" or "spawn a puppet".
---

# kudo-puppet-spawn — start and connect in one call

1. Resolve missing arguments. If `node` is omitted, call `nodes`; use the node
   offering `puppets-0` when exactly one does, otherwise ask YJ. Use `recipes`
   to list the `puppet` recipe's allowed variants and cwds when either is
   missing. Never guess a variant or cwd.

2. Call once:

   ```
   puppet_spawn {
     "node": "<node>",
     "variant": "<variant>",
     "cwd": "<cwd>",
     "worktree": true
   }
   ```

   Use `worktree: true` for a writing puppet; omit or use false for an
   intentionally shared read-only checkout. For a harness without kudo MCP, run
   `kudo-shim puppet spawn --node <node> --variant <variant> --cwd <cwd>
   --worktree` (add `--session <id>` when session resolution needs it).

   The tool validates the recipe, enables drive mode (on a paired target it adds
   drive, becoming `role=both`, and keeps the inbound pairing), installs Claude's wake
   hook, starts the job, waits for structured readiness and the exact live
   session id, records target/job/node/worktree, sends HELLO from this session,
   and waits for authenticated `PUPPET OK`. Do not call `job_screen`,
   `job_wait`, or `job_tail`, and do not add sleeps.

   For a warm single-use puppet on the local node, call `puppet_claim` with the
   same input instead. It claims a fresh idle entry or falls back to spawn, then
   starts one replacement in the background. Pool records are yolo-local in v1.

3. Report `<target> code <code>, connected` and include returned worktree and
   branch when present. On `pending approval`, report the job and that YJ must
   approve it in the console. Report denial, exit, timeout, or messaging failure
   from the tool; failed pairings clean up their owned job.

4. Drive with `/kudo-puppet-drive` and release with
   `/kudo-puppet-release <target>`. agy and Kimi still arm their background mail
   waiter at the end of each turn as described by `/kudo-puppet-enter`.
