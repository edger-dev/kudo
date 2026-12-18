---
name: wrapup
description: >-
  Light handoff for work that is finished or will not need resuming. Same as handoff (rewrite State of every bean touched, append a stage note, commit and push only those files) but writes `next_action: none`, so the case stays out of the default `/pickup` list. Still loadable with `/pickup <id>` and visible in `pickup-list.py --all`. Use on "/wrapup", "wrap this up", "done for now, no need to resume", "close this out". Use `handoff` instead when the next session should continue the work.
---

# wrapup — close the stage, keep the record, skip the pickup list

`handoff` is for work that **comes back**: its beans are `parked` or `active`, so `/pickup` lists them.
`wrapup` is for work that is **done, or not worth resuming**: the same record is kept (State + stage
note, committed and pushed), but `next_action: none` keeps it out of the pickers (the legacy `state: wrapped`
word does too). Use it to say "done" explicitly.

**Rule from `case` still holds: nothing a future session needs may live only in this transcript.** A wrapped
case can still be reopened by naming it.

If a `work.md` sits next to this file, read it before acting: it adds the rules of the machine you are
on and wins where the two differ.

In a kinora repo (e.g. ~/keep) "bean" means the case kino: every step below uses the
kinora column of the **Trackers** table in the `case` skill (find, rewrite, `## Stages`, create, record).

## Steps (one pass)

1. **Find the beans touched.** `git status --short .beans/` (kinora: `.kinora/`) plus any id named in this session. For each one
   whose state changed, rewrite its `## State` per the `case` skill (≤ 10 lines, in place, `_as of_` from
   `TZ=Asia/Shanghai date '+%Y-%m-%d %H:%M'`) and **delete its `## Handover`** (nothing is left to resume; the stage note keeps the history), with these differences from handoff:
   - `state: wrapped — <one line: outcome, e.g. "answered in thread", "merged", "decided not to pursue">`
   - `next_action: none` (a follow-up that still needs YJ means this is a handoff, not a wrapup). Open checks stay listed (a check is the
     follow-up, never a reason to keep the case parked).
2. **Stage note.** Append to `## Stages` (right after `## State`, create if missing), same format and ≤ 6 lines:

   ```
   ### <YYYY-MM-DD HH:MM CST> · wrapup
   done:     <1–2 lines>
   decided:  <decision → why>
   ruled out: <what was tried or rejected>
   where:    <files, permalinks, check ids; pointers, not content>
   ```
3. **Complete the bean when the work is truly finished.** If it has no unchecked todo items, add
   `## Summary of Changes` and `beans update <id> -s completed` (kinora: re-store with `-m status::resolved=true`). If it is only set aside, leave the
   status alone (it still will not list, because of `next_action: none`).
4. **No bean for this work?** Only create one if the session produced something worth a record. Then
   `beans create "<topic>" -t task -s todo --body-file <file>` with the State above. If the session was
   throwaway, create nothing and say so.
5. **Private stays out.** Facts about particular people do not go into a record others can read; where
   `work.md` names a private store, write a pointer to it and nothing else.
6. **Commit and push only the files you touched** (`git add <paths>`; `git commit -m "wrapup: <bean or topic>" -- <paths>`;
   then push, if the repo has a remote). Never `git add -A`.
7. **Reply, two lines at most:** `Wrapped up <id>: <outcome>` per bean, and anything you could not save.
   No restart prompt: nothing is waiting to be picked up. Reopen with `/pickup <id>`.

## Not for

- Work that continues next session → `handoff`.
- Work waiting on a reply or rollout → `handoff` with `state: waiting — <chk-id>`.
