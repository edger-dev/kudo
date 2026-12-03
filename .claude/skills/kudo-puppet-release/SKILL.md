---
name: kudo-puppet-release
description: End a drive session — tell the remote puppet-mode target to quit with PUPPET QUIT, wait for its PUPPET BYE, and clear this session's drive state. Use on "/kudo-puppet-release" or "stop driving that session".
---

# kudo-puppet-release — let the target go

1. `kudo-shim puppet status` prints this session's `code`, `target`, `nonce`
   and `seq`. If `target` is empty, ask YJ which session to release; if `code`
   is empty, ask for it.

2. Tell the target:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-quit-<nonce>",
     "body": "PUPPET <code> QUIT"
   }
   ```

   The target answers `PUPPET BYE`. If it does, end the turn once to let the
   wake deliver the BYE and show it to YJ (agy: make sure the background
   waiter is running first; if it returns the BYE inline, that is the wake).
   On that wake, continue with step 3. If no BYE arrives after a turn, say
   so and continue.

3. Clear this session's state:

   ```
   kudo-shim puppet disable
   ```

4. Tell YJ `drive off. stopped driving <target>.`

If a `PUPPET BYE` arrives without this skill being used, the target left on its
own: tell YJ, run `kudo-shim puppet disable`, and stop forwarding prompts.
