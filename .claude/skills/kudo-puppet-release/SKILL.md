---
name: kudo-puppet-release
description: End a drive to one remote puppet-mode target — tell it to quit with PUPPET QUIT, wait for its PUPPET BYE, and release its state (ending the controller wake only when it was the last target). Use on "/kudo-puppet-release [<session>]" or "stop driving that session".
---

# kudo-puppet-release — let one target go

1. `kudo-shim puppet status` prints this session's `code`, `target`, `nonce`,
   and one `peer=<id> code=<code> seq=<n>` line per target:
   - Use the `<session>` argument when YJ gave one.
   - Otherwise use the top-level `target=` (the most recently recorded target).
   - If that is empty and there is no `peer=` line, ask YJ which session to
     release; if `code` is empty, ask for it.
   - Read that target's six-digit `code` from its `peer=` line (falling back
     to the top-level `code=`).

2. Tell the target:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-quit-<nonce>-<target-short>",
     "body": "PUPPET <code> QUIT"
   }
   ```

   The target answers `PUPPET BYE`. If it does, end the turn once to let the
   wake deliver the BYE and show it to YJ (agy: make sure the background
   waiter is running first; if it returns the BYE inline, that is the wake).
   On that wake, continue with step 3. If no BYE arrives after a turn, say
   so and continue.

3. Release that target's state:

   ```
   kudo-shim puppet release --target <target>
   ```

   - If other targets remain, it prints `remaining=…` and keeps puppet mode and
     the mail wake active for them.
   - When the last target is released, it prints `puppet off. id=…` and clears
     puppet mode so the waiter exits.

4. Tell YJ `released <target>` (and `still driving <others>`, or `drive off.`
   when none remain).

If a `PUPPET BYE` arrives without this skill being used, that target left on
its own: tell YJ, run `kudo-shim puppet release --target <target>` (or
`kudo-shim puppet disable` if it was not recorded), and stop forwarding
prompts to it. If YJ wants to stop driving **all** targets at once, run
`kudo-shim puppet disable` after sending `QUIT` to each one.
