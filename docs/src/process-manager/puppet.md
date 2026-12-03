# Puppet mode

`session_send` reaches any live session in the mesh, but a bare session only
sees its mail inside a turn the user starts. Puppet mode closes that gap: a
target session is woken by its own mailbox, and a controller session forwards
the user's prompts to it and shows the answers.

## The wake

`kudo-shim wait-message` waits on the session's local mailbox — the same files
the shim's `session_messages` tool drains — and exits 2 with the rendered mail
on stderr when something arrives. Installed as a Claude Code `Stop` hook with
`asyncRewake`, that exit wakes an otherwise idle session; the stderr arrives
as a system reminder. No polling turn is spent.

The hook is inert unless puppet state exists for its session, so one hook in
the workspace settings serves every session in it. The waiter finds its
session from `--session`, then `KUDO_SESSION_ID`, then a mapping the shim
writes at startup against the CLI's process id: hooks inherit the CLI's
environment, not the MCP server's, and the `kudo-mcp` wrapper sets
`KUDO_SESSION_ID` only for MCP processes. Each `Stop` starts a new waiter and
supersedes the old one; a superseded waiter exits without taking mail.

Settings the skills merge when the hook is missing:

```json
{
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "kudo-shim wait-message",
            "timeout": 86400,
            "asyncRewake": true
          }
        ]
      }
    ]
  }
}
```

Claude Code reloads settings edits into a running session; the workspace must
be trusted for project hooks to run. The wake needs a long-lived interactive
session — async hooks are killed in headless `-p` runs. Harnesses without a
comparable hook (Kimi Code, agy) need their own wake mechanism; the mailbox
and `wait-message` command are harness-independent.

## The protocol

The two roles are enabled per session with `kudo-shim puppet enable --role
target|drive`; state (role, code, controller, target, last prompt number) is
a small file under the mailbox parent. Only bodies beginning `PUPPET ` are
acted on.

```
target → controller      controller → target
  PUPPET OK                PUPPET HELLO <code> FROM <id>
  PUPPET DENIED            PUPPET <code> #<n>: <prompt>
  PUPPET REPLY #<n>: …     PUPPET QUIT
  PUPPET BYE
```

A target accepts one controller after a correct `HELLO`, runs one prompt per
wake exactly as the user would have, records the number, and replies with
message id `drive-<code>-<n>` so a retried prompt is not run twice. Three
wrong codes and it leaves. The controller records the target id, forwards each
prompt verbatim, and shows each reply unchanged; a prompt beginning `local:`
runs locally instead.

The code keeps stray mail in the same mesh from being executed; it is not a
security boundary. The hub's authenticated identity is.

## Skills

| Skill | Side | Does |
|---|---|---|
| `/kudo-session-list` | either | lists live sessions, ids, nodes, harnesses |
| `/kudo-puppet-enter` | target | enables target mode, shows the code, installs the hook |
| `/kudo-puppet-exit` | target | tells the controller `BYE`, clears state |
| `/kudo-puppet-drive` | controller | connects with the code, forwards prompts, shows replies |
| `/kudo-puppet-release` | controller | sends `QUIT`, waits for `BYE`, clears state |

Names follow `kudo-<noun>-<verb>`, like the MCP tools' `session_list` and
`job_list`.
