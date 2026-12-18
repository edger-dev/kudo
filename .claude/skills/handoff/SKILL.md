---
name: handoff
description: Close a stage so the session can be thrown away and the next one starts cold and cheap. Rewrites the Handover of every bean touched, and its State when the case itself changed (via the case skill), appends a short stage note, commits and pushes only those files, and prints the exact next prompt. Use on "/handoff", "wrap up this stage", "hand over", "start fresh".
---

# handoff — end a stage, keep what the next session needs

Why: a session at 200k+ tokens re-reads all of it every turn, and a cold return (idle > 5 min) rewrites
all of it (measured 24 Nov 2026). The bean `## State` block is the resume point (skill `case`);
this skill adds a **stage note** (history) and the one-line restart; `/pickup` lists what is ready to resume.

**Rule from `case` still holds: nothing a future session needs may live only in this transcript.**

In a kinora repo (e.g. ~/keep) "bean" means the case kino: every step below uses the
kinora column of the **Trackers** table in the `case` skill (find, rewrite, `## Stages`, create, record).

If a `work.md` sits next to this file, read it before acting: it adds the rules of the machine you are
on and wins where the two differ.

## Steps (do them in this order, one pass)

1. **Find the beans touched.** `git status --short .beans/` (kinora: `.kinora/`) plus any id named in this session. For each one,
   per the `case` skill: **replace its `## Handover`** (≤ 15 lines, in place, right after State; where the session stopped, the exact
   next steps, what is established, gotchas), and **rewrite `## State`** (≤ 10 lines, `_as of_` from
   `TZ=Asia/Shanghai date '+%Y-%m-%d %H:%M'`, open checks listed) **only if the case itself changed**: state word, goal, a decision, a new
   open question, the next action's headline. Progress alone goes into the Handover and the stage note, never into State.
2. **Stage note.** Under a `## Stages` section placed right after `## State` (create it if missing), append
   at the end of that section:

   ```
   ### <YYYY-MM-DD HH:MM CST> · <stage name, e.g. design / implement / verify>
   done:     <1–2 lines>
   decided:  <decision → why, one line each>
   ruled out: <what was tried or rejected, so it is not re-tried>
   where:    <files, permalinks, check ids; pointers, not content>
   session: <$CLAUDE_CODE_SESSION_ID, the resume id>
   ```

   ≤ 6 lines. It is history for a human or a later `read-next:`; the hook never injects it.
3. **No bean for this work?** Create one, so it shows up in `/pickup`: write the body (`## State` and `## Handover` per the
   `case` skill, then `## Stages` with the note above) to a scratch file and run
   `beans create "<topic in one line>" -t task -s todo --body-file <file>`. `state:` is `parked` when work
   stops, `active` when it continues next session; if it will not come back soon, shelve it (`-p deferred`, see `pickup`). No loose handoff files: the bean is the store.
4. **Private stays out.** Facts about particular people do not go into a record others can read; where
   `work.md` names a private store, write a pointer to it and nothing else.
5. **Commit and push only the files you touched** (`git add <paths>`; `git commit -m "handoff: <bean or topic>" -- <paths>`;
   then push, if the repo has a remote). Never `git add -A`: the user often has edits of their own pending.
6. **Reply, three lines at most:**
   - `Handoff done`, with each bean's `state` and `next_action` in one line each (from State);
   - the restart: start a fresh session, then `/pickup <case-id-or-name>` or name the case;
   - anything you could not save, said plainly.
