---
name: kudo-puppet-release
description: End a drive to one remote puppet-mode target — tell it to quit with PUPPET QUIT, wait for its PUPPET BYE, kill its spawned job if one was recorded, and release its state (ending the controller wake only when it was the last target). Use on "/kudo-puppet-release [<session>]" or "stop driving that session".
---

# kudo-puppet-release — let one target go

1. `kudo-shim puppet status` prints this session's `code`, `target`, `nonce`,
   and one `peer=<id> code=<code> seq=<n>` line per target (with `job=<job-id>
   node=<node>` appended for targets started via `/kudo-puppet-spawn`). Always
   select the target by **session id**, never by node label (a session's
   reported node need not match the spawning node):
   - Use the `<session>` argument when YJ gave one.
   - Otherwise use the top-level `target=` (the most recently recorded target).
   - If that is empty and there is no `peer=` line, ask YJ which session to
     release; if `code` is empty, ask for it.
   - Read that target's six-digit `code` (and any recorded `job=`, `node=`, and
     `owner=`) from its `peer=` line (falling back to the top-level `code=`).

2. Tell the target:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-quit-<nonce>-<target-short>",
     "body": "PUPPET <code> QUIT"
   }
   ```

   The target answers `PUPPET BYE`. If it does, end the turn once to let the
   wake deliver the BYE and show it to YJ (agy / kimi: make sure the background
   waiter is running first; in agy, if it returns the BYE inline, that is the
   wake).
   On that wake, continue with step 3. If no BYE has arrived after **one**
   turn, do **not** wait any longer: note that no BYE arrived and proceed
   immediately to steps 3 and 4 (release the peer, `job_kill` the recorded job,
   and confirm with `job_list`).

3. Release that target's state (remembering any `job=` and `node=` read in
   step 1):

   ```
   kudo-shim puppet release --target <target>
   ```

   - If other targets remain, it prints `remaining=…` and keeps puppet mode and
     the mail wake active for them.
   - When the last target is released, it prints `puppet off. id=…` and clears
     puppet mode so the waiter exits.

4. If the target's `peer=` line recorded a spawned `job=<job-id>` and
   `node=<node>`, kill that job now and confirm it ended:

   - With `owner=<path>`, call `puppet_pool_release { "target": "<target>" }`;
     without MCP, run `kudo-shim puppet pool-release --target <target>`. This
     kills through the fixed pool owner from any driver cwd.
   - Otherwise call `job_kill(node="<node>", id="<job-id>")`.
   - Confirm it reached a terminal state with `job_list(node="<node>")` (retry
     once after a few seconds if still stopping, and report to YJ if it did not
     end). Do not call `job_tail` on a puppet job.
   - Why: `PUPPET QUIT` alone only leaves puppet mode and leaves the spawned
     agent process — and for a puppet launched through the `zellij-puppet`
     wrapper, its zellij session — running. `job_kill` stops the job and
     triggers the `zellij-puppet` wrapper's trap to delete its zellij session.
   - If no `job=` was recorded (a puppet YJ started manually), skip this step:
     release behaves exactly as before.

5. Tell YJ `released <target>` (and whether its spawned job ended; plus
   `still driving <others>`, or `drive off.` when none remain).

If a `PUPPET BYE` arrives without this skill being used, that target left on
its own: tell YJ, note any recorded `job=`/`node=` from `kudo-shim puppet
status`, run `kudo-shim puppet release --target <target>` (or `kudo-shim puppet
disable` if it was not recorded), and kill its recorded job with
`puppet_pool_release` when `owner=` is present or `job_kill` otherwise. Stop
forwarding prompts to it. If YJ wants to stop driving **all** targets at
once, note any recorded `job=`/`node=` pairs, send `QUIT` to each target, run
`kudo-shim puppet disable`, and release each recorded job with
`puppet_pool_release` when it has `owner=`, otherwise `job_kill`.
