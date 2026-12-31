---
name: kudo-puppet-exit
description: Leave puppet mode on this session — tell the controller with PUPPET BYE and clear the local puppet state. Use on "/kudo-puppet-exit", "stop puppet mode", or "hand the session back".
---

# kudo-puppet-exit — take this session back

1. Read the state: `kudo-shim puppet status`. It prints the role, code,
   controller, target, seq and nonce, or `puppet off`.

2. If a controller is recorded, tell it:

   ```
   session_send {
     "target": "<controller>",
     "id": "puppet-bye-<nonce>",
     "body": "PUPPET BYE"
   }
   ```

   If delivery fails (the controller is gone), say so; still continue.

3. Clear the state. A both-role session can drop only the target side and
   keep its drive peers with `kudo-shim puppet exit --role target`; to leave
   puppet mode entirely use:

   ```
   kudo-shim puppet disable
   ```

4. Tell YJ `puppet off. <n> prompt(s) ran.` Leave the inert `wait-message`
   Stop hook in place (Claude Code) — it does nothing without state, and
   removing it from a shared settings file could disturb other sessions. Only
   if no other session in this workspace uses puppet mode and YJ wants it
   gone, `kudo-shim puppet hook --remove`. In agy and kimi, the background
   waiter exits by itself once the state is gone; do not re-arm it.
