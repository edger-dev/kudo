---
name: kudo-session-list
description: List the live agent sessions in the kudo mesh with their id, node, harness and workspace, and mark which one is this session. Use on "/kudo-session-list", "what sessions are live", or before driving another session.
---

# kudo-session-list — who is live

Call the kudo MCP tool `session_list`. It returns the live sessions on this
hub and its one-hop peers, one per line as `<id> on <node> · <harness> ·
<workspace>` (peer sessions as `<peer>::<id>`).

Show the tool's output as-is; do not reformat its fields.

To mark this session, run:

```
kudo-shim puppet status
```

If it resolves, the `id=` line names this session — mark that line `← here`.
If it does not resolve, fall back to the entry whose workspace is the current
directory and harness matches, and say the match is inferred; two sessions in
one workspace are indistinguishable that way.

Do not send anything, and do not guess a session from a hostname alone.
`session_list` is a registration snapshot, not proof of reachability; say so
if the list looks stale.
