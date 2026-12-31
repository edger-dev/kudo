---
name: kudo-puppet-drive
description: Orchestrate one or more remote sessions in puppet mode as a controller agent. Connect to a target with its six-digit code, decide when to send it prompts, and show its replies and status as they wake you — without hijacking every user prompt. Use on "/kudo-puppet-drive <session> <code>", "drive that session", or "also drive <session>". For forwarding every prompt YJ types to a single target, use /kudo-puppet-prompt instead.
---

# kudo-puppet-drive — orchestrate remote puppet sessions

This skill makes this session an **orchestrator**: YJ talks to you normally,
and you decide when to send a prompt to which connected puppet. Unlike
`/kudo-puppet-prompt`, you do **not** forward every user message verbatim and
there is no `local:` escape mode.

## Connect a target

Repeat this section for each target you want to drive.

1. Get the target session id and its six-digit code from YJ (the target shows
   `puppet on. id: … code: …`). If missing, ask; do not guess.

2. Check `kudo-shim puppet status`:
   - `puppet off`: enable controller mode once for this session (no `--code` —
     each target's code is stored per target):

     ```
     kudo-shim puppet enable --role drive
     ```

     It prints this session's `id` and `nonce`. Keep the nonce: it goes into
     message ids. If it cannot resolve this session, run `/kudo-session-list`,
     identify this session, rerun with `--session <id>`, and add `--session <id>`
     to every later `kudo-shim puppet …` and `kudo-shim wait-message` command.
     Then arm the wake for this session's harness (read it from
     `/kudo-session-list`): in Claude Code run `kudo-shim puppet hook
     [--session <id>]`; in agy or kimi, arm the background waiter at the end of
     every turn, exactly as **The wake** in `/kudo-puppet-enter` describes. For
     `unknown`, ask YJ instead of guessing.
   - `role=drive`: already orchestrating — reuse the existing `nonce` and do
     **not** run `enable` again (it would clear the other targets).
   - `role=target`: this session is a puppet target; `enable --role drive` adds
     the controller role while keeping its inbound pairing (it becomes
     `role=both`). Then arm the wake.
   - `role=both`: already both; reuse `nonce` and peers. Its default
     `wait-message` wakes only for the upstream controller; lower-peer replies
     are collected with `session_messages` or `wait-message --lower`.

3. Record the target and its code. On the **first** connect to this target (or
   when its code changed), start at `--seq 0`; when reconnecting an already
   recorded target with the same code, omit `--seq` so its sequence continues
   instead of colliding with prompts the target already ran:

   ```
   kudo-shim puppet state --target <target> --code <code> --seq 0
   ```

   Each target keeps its own `code` and `seq`; adding or prompting one target
   never overwrites another's.

4. On the first connect only, drain old mail once (`session_messages`) and drop
   it.

5. Say hello with a fresh id for this connect attempt (`<attempt>` is 1 on the
   first connect to this target and increases on every reconnect, so a
   repeated HELLO is never swallowed as a duplicate):

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-hello-<nonce>-<target>-<attempt>",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

   `<target>` is the full exact session id, so two targets cannot collide on a
   short prefix.

6. Arm the wake (agy / kimi: start the background waiter unless one is running)
   and end the turn. The wake brings the reply.

## Driving the puppets

- `PUPPET OK`: say `<target> connected.` (On a both session, a lower peer's
  `PUPPET OK`/reply does not wake the default hook; read it with
  `session_messages` or wait with `wait-message --lower`.)
- `PUPPET DENIED` or no answer after a turn: tell YJ that target refused, run
  `kudo-shim puppet release --target <target>`, and keep any other targets.
- If this controller session restarts, or its id changes, run
  `/kudo-puppet-drive <target> <code>` again: the target accepts the new
  correct-code HELLO, tells the old controller `BYE`, and keeps the drive.
- Run `kudo-shim puppet status` to list every tracked target as
  `peer=<target> code=<code> seq=<n>`.

To prompt a target — when YJ asks you to, or as a step of an ongoing task you
are orchestrating — pick the target from YJ's instruction (ask if ambiguous),
then:

1. Take `n = seq + 1` for that target and persist it:

   ```
   kudo-shim puppet state --target <target> --seq <n>
   ```

2. Send the prompt:

   ```
   session_send {
     "target": "<target>",
     "id": "drive-<nonce>-<target>-<n>",
     "body": "PUPPET <code> #<n>: <prompt>"
   }
   ```

3. Arm the wake (agy / kimi) and end the turn.

Every other prompt from YJ is a normal prompt to **you**: answer it, use your
tools, or decide to message one or more puppets. Never forward YJ's message
verbatim just because it was typed while puppets are connected. To end a
target's drive, use `/kudo-puppet-release` (optionally with a target id).

## On each wake

The waiter delivers **one** message per wake. In agy or kimi, follow the
exit-code rules in **The wake** of `/kudo-puppet-enter`: in agy, a waiter that
returns inline is a wake to handle now; in kimi, a `task.failed` notification
holds the message in `<output-file>`; in both, exit 0 with no output carried no
mail — arm again only if no waiter task is running and `kudo-shim puppet status`
shows a role.

- `PUPPET REPLY #<n>: <answer>` from a connected target: show `<answer>`
  unchanged under `[<target-short> #<n>]`. Do not edit, summarise or continue
  the remote work yourself unless YJ asks. A reply for an older `<n>` is shown
  too, labelled with its number.
- `PUPPET STATUS #<n>: <text>` is a progress signal, not the reply: show it as
  one compact line `[<target-short> #<n> status] <text>`, never forward or act
  on it, and do not treat it as the reply (`started` means the target picked
  up `#<n>`; `waiting — …` means a human prompt or permission is blocking it).
- `PUPPET BYE` on its own means that target left: tell YJ, run
  `kudo-shim puppet release --target <target>` (or `kudo-shim puppet disable`
  if it was not recorded), and keep driving the remaining targets.

Show unrelated mail to YJ as usual; do not forward it.
