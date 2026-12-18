---
name: pickup
description: Pick up a parked or active case in a fresh session. `/pickup` offers beans or kinora cases ready to resume (State says parked or active, newest first) as a short picker to tap, then `/pickup <case-id-or-name>` loads that case's State and its latest stage note and starts on next_action. Counterpart of /handoff. Use on "/pickup", "what can I resume", "continue where I left off", "what's parked". Not the built-in /resume, which reopens an old transcript.
---

# pickup — resume a case from its bean, not from a transcript

Optional. Starting with a plain prompt that names the case (or lets the agent find it) works as well: the
State is the only store, and nothing has to be marked when a case is resumed.

The counterpart of `handoff`: that skill ends a stage and leaves the case in its tracker (`## State` + `## Handover` +
`## Stages`); this one starts the next session from it. The case record is the only store.

If a `work.md` sits next to this file, read it before acting: it adds the rules of the machine you are
on (a faster lister, its checks) and wins where the two differ.

## `/pickup` (no argument)

**Show the list the machine already has, and let its rows be the choices.** Do not compose a second list:
one computation, one order, so the cases in the picker are the cases that were printed.

Run `python3 ~/.claude/scripts/pickup-list.py` and print its output as it comes — unless this session's
SessionStart banner already showed the same rows, in which case print nothing and go straight to the picker.
The lister detects beans or kinora from the current repo, skips resolved kinos, and computes the ready rows
from State. Its `ready` rows are the options, in that order. If the script is unavailable, use the Trackers
table in `case` to list open cases and read only their State blocks. If nothing is ready, say so; do not go
looking in other places.

With `AskUserQuestion` (Claude Code) ask one question — header `Pick up`, "Which case do you want to
resume?" — one option per row: label `<id> · <title>`, cut at a word boundary near 40 chars (never a bare
id); description the row's own status, `<word> <age>d · <time or check note>`. Nothing is re-ranked,
re-worded or looked up again for the dialog.

**Never make the reader type an id the list already holds.** Four options fit: if the rows number more than
four, give the first three and make the fourth `More · <n> others…`; the next dialog carries up to four of
those, and repeats only while more than four remain. `Other` is only for an id the list does not show.

A single ready case goes straight to `/pickup <id>`, no question. On the answer, run `/pickup <id>`; where
the harness has no picker (Codex), the printed list plus one line asking for the id is enough.

## `/pickup <case-id-or-name>`

1. Read the State per the Trackers table in `case` (`case-context.py --case <id-or-name>` where installed;
   otherwise the bean file or `kinora resolve "<name or full id>"`). Start from that, not the whole record.
2. Read only the **last** entry under `## Stages` (`beans show <id>`, the bean file or the resolved kino, from the last `### `
   heading), plus anything Handover or State lists under `read-next:` or `must-read:`. Nothing else.
3. Say in three lines: the `state` (State), what was `established` (Handover; do not re-derive it) and where it `stopped`, and the `next_action` / `do next`.
4. Start on `next_action` unless it names someone other than the agent. If `state:` is `blocked`, or the
   State is older than a week, say so before acting and check the evidence it points to first.
5. If the bean has no State block, say so and write one from its log before working (skill `case`).

## Waiting (an event wakes it, not you)

A case that restarts on someone else's reply or a rollout is `state: waiting — <chk-id or w-id>`, with a check
or a watch behind it (`work.md` names the tool, where there is one). The default list hides it.  Never nudge a waiting case: the check is the follow-up.

## Shelving

A case that will not come back soon is **shelved**, not scrapped: a `state: parked — shelved: <wake-up
condition>` line (what restarts it; a check if it has a date), and for a bean also `beans update <id> -p
deferred -s todo`. The default list hides it and ends with a count. Bring it back by rewriting State
(bean: `beans update <id> -p normal`).

## Finishing

The same rules as `case`: rewrite the Handover at every stop, State only when the case itself changed. When the case is done, close it (Trackers
table); that is the archive (`beans archive` only when the user asks). To stop again, run `/handoff`.
