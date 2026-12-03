---
name: kudo-puppet-drive
description: Drive a remote session that is in puppet mode. Connect with its six-digit code, then forward each of YJ's prompts to it and show its replies here. Use on "/kudo-puppet-drive <session> <code>" or "drive that session".
---

# kudo-puppet-drive — drive a remote session

## Connect

1. Get the target session id and its six-digit code from YJ (the target shows
   `puppet on. id: … code: …`). If missing, ask; do not guess.

2. Stay awake for replies and keep the code for release:

   ```
   kudo-shim puppet enable --role drive --code <code>
   ```

   It prints this session's `id` and `nonce`. Keep the nonce: it goes into
   request ids. If it cannot resolve this session, run `/kudo-session-list`,
   identify this session, rerun with `--session <id>`, and add `--session <id>`
   to the Stop hook command if the hook cannot resolve it either. Then ensure
   the `wait-message` Stop hook is installed exactly as `/kudo-puppet-enter`
   describes (append it to `hooks.Stop`; do not replace existing hooks).

3. Record the target so release can find it:

   ```
   kudo-shim puppet state --target <target> --seq 0
   ```

4. Drain old mail once (`session_messages`) and drop it.

5. Say hello:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-hello-<nonce>",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

6. End the turn. The Stop hook wakes this session when the reply lands.

## The exchange

- `PUPPET OK`: say `driving <target>. Type prompts; /kudo-puppet-release ends it.`
- `PUPPET DENIED` or no answer after a turn: tell YJ the target refused, run
  `kudo-shim puppet disable`, and stop.

Every later prompt YJ types goes to the target, except:

- a prompt starting with `/kudo-puppet-release` (use that skill), and
- a prompt starting with `local:` — strip the prefix and do it here.

For each forwarded prompt:

```
session_send {
  "target": "<target>",
  "id": "drive-<nonce>-<n>",
  "body": "PUPPET <code> #<n>: <verbatim prompt>"
}
```

`<n>` increases by one each time; persist it with
`kudo-shim puppet state --seq <n>`. Send the text verbatim: no rewriting, no
summarising, no acting on it. Then end the turn and wait.

## On each wake

The waiter delivers **one** message per wake. `PUPPET REPLY #<n>: <answer>`
from the target: show `<answer>` unchanged under `[<target-short> #<n>]`. Do
not edit, summarise or continue the remote work yourself. A reply for an older
`<n>` is shown too, labelled with its number. `PUPPET BYE` on its own means the
target left: tell YJ, run `kudo-shim puppet disable`, and stop driving.

Show unrelated mail to YJ as usual; do not forward it.
