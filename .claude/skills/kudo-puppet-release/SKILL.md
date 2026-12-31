---
name: kudo-puppet-release
description: End a drive to one remote puppet-mode target — tell it to quit with PUPPET QUIT, wait for its PUPPET BYE, kill its spawned job if one was recorded, and release its state (ending the controller wake only when it was the last target). Use on "/kudo-puppet-release [<session>]" or "stop driving that session".
---

# kudo-puppet-release — let one target go

1. `kudo-shim puppet status` prints one `peer=<id> code=<code> seq=<n>` line per
   target, with any `job=`, `node=`, worktree, and `owner=`. Select by exact
   session id: use `<session>` when given, otherwise the top-level `target=`.
   If neither identifies a target, ask YJ. Read the target's code and recorded
   job fields now; pool release needs the peer record.

2. Tell the target:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-quit-<nonce>-<target>",
     "body": "PUPPET <code> QUIT"
   }
   ```

   End one turn so the wake can deliver `PUPPET BYE` (arm the agy/Kimi waiter
   first). If no BYE arrives after that turn, note it and continue; do not wait
   longer.

3. Kill the recorded job before releasing its peer state:
   - With `owner=`, call `puppet_pool_release { "target": "<target>" }`, or
     without MCP run `kudo-shim puppet pool-release --target <target>`. This
     uses the fixed pool owner from any driver cwd.
   - With `job=`/`node=` and no owner, call `job_kill(node, id)`.
   - With no recorded job, there is nothing to kill.
   - Confirm terminal state with `job_list(node=...)`, retrying once if needed.
     Do not call `job_tail` on a puppet job. Killing the wrapper also cleans up
     its zellij session; QUIT alone leaves the agent process running.

4. Release the peer:

   ```
   kudo-shim puppet release --target <target>
   ```

   It prints any `remaining=` targets and keeps the wake for them, or clears
   drive mode when none remain. On a both-role session the target role and its
   pairing stay after the last peer is released.

5. Report `released <target>`, whether the job ended, and any remaining targets.

If `PUPPET BYE` arrives without this skill being used, stop forwarding prompts,
kill the recorded job using step 3, then release the peer using step 4. To stop
all targets, send QUIT to each, kill each recorded job while its peer record is
still available, then run `kudo-shim puppet disable`.
