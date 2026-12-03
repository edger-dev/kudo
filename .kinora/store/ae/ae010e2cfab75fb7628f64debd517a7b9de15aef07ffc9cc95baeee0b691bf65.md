# The mail-wake hook is installed by a command, not hand-edited JSON

**Chosen.** `kudo-shim puppet hook [--session <id>] [--settings <path>]
[--remove]` merges one `wait-message` Stop hook into the settings file
(default `<cwd>/.claude/settings.local.json`): it appends a hook group when
none runs `kudo-shim wait-message`, updates the existing one (command,
`timeout` 86400, `asyncRewake` true), and preserves every other setting.
`--remove` takes only those entries out, and an empty Stop list is removed.
Writes are atomic and the file's permissions are kept (0600 for a new file).

**Why.** The skills told the agent to merge JSON by hand. On office the hook
was written into a `.claude/` created mid-session and never ran; at best a
hand merge is error-prone and can clobber unrelated hooks. A tested merge is
idempotent, survives re-running, and updates a hook whose session id changed.

**Rejected.** Rewriting the file from a template (destroys unrelated
settings); a per-session settings file (Claude Code has none); a shell `jq`
one-liner (not every machine has `jq`, and errors are silent).

**Escape hatch.** `--settings` points at another file; `--remove` undoes only
the entries whose command runs `kudo-shim wait-message`. Whether the harness
supports a Stop hook, and whether the workspace is trusted, stay the
caller's to check.
