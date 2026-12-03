---
name: kudo-puppet-drive
description: Drive a remote session that is in puppet mode. Connect with its six-digit code, then forward each of YJ's prompts to it and show its replies here. Use on "/kudo-puppet-drive <session> <code>" or "drive that session".
---

# kudo-puppet-drive — drive a remote session

## Connect

1. Get the target session id and its six-digit code from YJ (the target shows
   `puppet on. id: … code: …`). If missing, ask; do not guess.

2. Stay awake for replies:

   ```
   kudo-shim puppet enable --role drive
   ```

   If it cannot tell which session this is, run `/kudo-session-list`, identify
   this session, and rerun with `--session <id>`. Then ensure the
   `wait-message` Stop hook is installed exactly as `/kudo-puppet-enter`
   describes (merge it into `.claude/settings.local.json` if missing; Claude
   Code reloads settings without a restart).

3. Record the target so a later release can find it without the transcript:

   ```
   kudo-shim puppet state --target <target> --seq 0
   ```

4. Drain old mail once (`session_messages`) and drop it.

5. Say hello:

   ```
   session_send {
     "target": "<target>",
     "id": "puppet-hello-<code>",
     "body": "PUPPET HELLO <code> FROM <this-session-id>"
   }
   ```

   Use this session's own id from `kudo-shim puppet status` (or
   `/kudo-session-list`).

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
  "id": "drive-<code>-<n>",
  "body": "PUPPET <code> #<n>: <verbatim prompt>"
}
```

`<n>` increases by one each time; persist it with
`kudo-shim puppet state --seq <n>`. Send the text verbatim: no rewriting, no
summarising, no acting on it. Then end the turn and wait.

## On each wake

Handle delivered messages in order. `PUPPET REPLY #<n>: <answer>` from the
target: show `<answer>` unchanged under `[<target-short> #<n>]`. Do not edit,
summarise or continue the remote work yourself. A reply for an older `<n>` is
shown too, labelled with its number. `PUPPET BYE` on its own means the target
left: tell YJ, run `kudo-shim puppet disable`, and stop driving.

Show unrelated mail to YJ as usual; do not forward it.
