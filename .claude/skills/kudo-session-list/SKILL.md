---
name: kudo-session-list
description: List the live agent sessions in the kudo mesh with their id, node, harness and workspace, and mark which one is this session. Use on "/kudo-session-list", "what sessions are live", or before driving another session.
---

# kudo-session-list — who is live

Call the kudo MCP tool `session_list`. It returns the live sessions on this
hub and its one-hop peers.

Show one line per session, in this order:

```
<id>  <node>  <harness>  <workspace>
```

Mark this session with `← here` when its workspace is the session's current
directory and its harness matches (ask if two entries match). Peer sessions
appear as `<peer>::<id>`.

Do not send anything, and do not guess a session from a hostname alone.
`session_list` is a registration snapshot, not proof of reachability; say so
if the list looks stale.
