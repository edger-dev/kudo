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
   to every later `kudo-shim puppet …` and `kudo-shim wait-message` command.
   Then arm the wake for this session's harness (read it from
   `/kudo-session-list`): in Claude Code run `kudo-shim puppet hook
   [--session <id>]`; in agy, arm the background waiter at the end of every
   turn, exactly as **The wake** in `/kudo-puppet-enter` describes. For
   `unknown`, ask YJ instead of guessing.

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

6. Arm the wake (agy: start the background waiter unless one is running)
   and end the turn. The wake brings the reply.

## The exchange

- `PUPPET OK`: say `driving <target>. Type prompts; /kudo-puppet-release ends it.`
- `PUPPET DENIED` or no answer after a turn: tell YJ the target refused, run
  `kudo-shim puppet disable`, and stop.
- If this controller session restarts, or its id changes, run
  `/kudo-puppet-drive <target> <code>` again: the target accepts the new
  correct-code HELLO, tells the old controller `BYE`, and keeps the drive.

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
summarising, no acting on it. Then arm the wake (agy) and end the turn.

## On each wake

The waiter delivers **one** message per wake. In agy, follow the exit-code
rules in **The wake** of `/kudo-puppet-enter`: a waiter that returns inline is
a wake to handle now; exit 0 with no output carried no mail — arm again only
if no waiter task is running and `kudo-shim puppet status` shows a role. `PUPPET REPLY #<n>: <answer>`
from the target: show `<answer>` unchanged under `[<target-short> #<n>]`. Do
not edit, summarise or continue the remote work yourself. A reply for an older
`<n>` is shown too, labelled with its number. `PUPPET STATUS #<n>: <text>` from
the target is a progress signal, not the reply: show it as one compact line
`[<target-short> #<n> status] <text>`, never forward or act on it, and do not
treat it as the reply (`started` means the target picked up `#<n>`; `waiting — …`
means a human prompt or permission is blocking it). `PUPPET BYE` on its own means the
target left: tell YJ, run `kudo-shim puppet disable`, and stop driving.

Show unrelated mail to YJ as usual; do not forward it.
