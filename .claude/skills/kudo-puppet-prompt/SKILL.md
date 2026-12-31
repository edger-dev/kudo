---
name: kudo-puppet-prompt
description: >-
  Enter single-target pass-through prompt mode — connect to one remote puppet-mode session with its six-digit code, forward every prompt YJ types verbatim to it, escape with local: to run one prompt locally, and end with /kudo-puppet-release. Use on "/kudo-puppet-prompt <session> <code>" or "prompt that session". For orchestrating multiple puppets without hijacking prompts, use /kudo-puppet-drive instead.
---

# kudo-puppet-prompt — pass every prompt to one remote session

While this mode is active, every prompt YJ types is forwarded verbatim to the
one connected target.

## Connect

1. Get the target session id and its six-digit code from YJ (the target shows
   `puppet on. id: … code: …`). If missing, ask; do not guess.

2. Stay awake for replies and keep the code for release (`role=target` can add
   drive this way and becomes `role=both`, keeping its inbound pairing):

   ```
   kudo-shim puppet enable --role drive --code <code>
   ```

   It prints this session's `id` and `nonce`. Keep the nonce: it goes into
   request ids. If it cannot resolve this session, run `/kudo-session-list`,
   identify this session, rerun with `--session <id>`, and add `--session <id>`
   to every later `kudo-shim puppet …` and `kudo-shim wait-message` command.
   Then arm the wake for this session's harness (read it from
   `/kudo-session-list`): in Claude Code run `kudo-shim puppet hook
   [--session <id>]`; in agy or kimi, arm the background waiter at the end of
   every turn, exactly as **The wake** in `/kudo-puppet-enter` describes. For
   `unknown`, ask YJ instead of guessing. On a `role=both` session the default
   wake reports only the upstream controller; collect target replies with
   `session_messages` or `kudo-shim wait-message --lower`.

3. Record the target and its code:

   ```
   kudo-shim puppet state --target <target> --code <code> --seq 0
   ```

4. Drain old mail once (`session_messages`) and drop it.

5. Say hello:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-hello-<nonce>-<target>",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

   `<target>` is the full exact session id, so two targets cannot collide on a
   short prefix.

6. Arm the wake (agy / kimi: start the background waiter unless one is running)
   and end the turn. The wake brings the reply.

## The exchange

- `PUPPET OK`: say `driving <target>. Type prompts; local: runs here; /kudo-puppet-release ends it.`
- `PUPPET DENIED` or no answer after a turn: tell YJ the target refused, run
  `kudo-shim puppet release --target <target>`, and stop.
- If this session restarts, or its id changes, run
  `/kudo-puppet-prompt <target> <code>` again: the target accepts the new
  correct-code HELLO, tells the old controller `BYE`, and keeps the drive.

Every later prompt YJ types goes to the target, except:

- a prompt starting with `/kudo-puppet-release` (use that skill), and
- a prompt starting with `local:` — strip the prefix and do it here.

For each forwarded prompt:

```
session_send {
  "target": "<target>",
  "id": "drive-<nonce>-<target>-<n>",
  "body": "PUPPET <code> #<n>: <verbatim prompt>"
}
```

`<n>` increases by one each time; persist it with
`kudo-shim puppet state --target <target> --seq <n>`. Send the text verbatim:
no rewriting, no summarising, no acting on it. Then arm the wake (agy / kimi)
and end the turn.

## On each wake

The waiter delivers **one** message per wake. In agy or kimi, follow the
exit-code rules in **The wake** of `/kudo-puppet-enter`: in agy, a waiter that
returns inline is a wake to handle now; in kimi, a `task.failed` notification
holds the message in `<output-file>`; in both, exit 0 with no output carried no
mail — arm again only if no waiter task is running and `kudo-shim puppet status`
shows a role.

`PUPPET REPLY #<n>: <answer>` from the target: show `<answer>` unchanged under
`[<target-short> #<n>]`. Do not edit, summarise or continue the remote work
yourself. A reply for an older `<n>` is shown too, labelled with its number.
`PUPPET STATUS #<n>: <text>` from the target is a progress signal, not the
reply: show it as one compact line `[<target-short> #<n> status] <text>`,
never forward or act on it, and do not treat it as the reply (`started` means
the target picked up `#<n>`; `waiting — …` means a human prompt or permission
is blocking it). `PUPPET BYE` on its own means the target left: tell YJ, run
`kudo-shim puppet release --target <target>`, and stop forwarding prompts.

Show unrelated mail to YJ as usual; do not forward it.
