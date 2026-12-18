---
name: case
description: Keep a case's `## State` (overview) and `## Handover` (resume) blocks current (in a bean or, in a kinora repo, a task/plan kino) so any fresh session can pick the case up cold, and so one session can mix several cases without losing anything. Use when the user says "switch to <id>" (e.g. yj-xxxx, flakes-xxxx), "move on to …", "wrap up", "park <id>", "flush state", "hand this over", or "/case"; when work on a bean stops (parked, handed off, waiting on a check); when the injected case context says a bean has no State block; or before ending a session that changed any bean or case kino. Where a hook injects State for a bean named in the prompt, starting a case needs no skill. This skill is for everything else, and for switching between cases.
---

# case: the tracker is the memory, the session can be thrown away

Works in any repo with a `.beans.yml` (bean ids use that repo's prefix: `yj-`, `flakes-`, …) or a
`.kinora/config.styx` (e.g. ~/keep): see **Trackers** below. Everywhere else in these skills,
"bean" means "the case's record" in whichever tracker the repo has.
If a `work.md` sits next to this file, read it before acting: it adds the rules of the machine you are
on (its trackers, checks, privacy and logs) and wins where the two differ.

The one rule: **nothing a future session needs may live only in this transcript.**

## Two blocks: State (the overview) and Handover (the resume)

A case record has two blocks at the top of the body, for two readers, written at two speeds
(split 10 Dec 2026: one block doing both jobs turned into a log of what each short session did).

**`## State`: the overview.** For a person (and the console's case page) building a mental picture of
the case. At most **10 lines**, rewritten in place, and **only when the case itself changed**: its state
word, its goal, a decision, a new open question, the next action's headline. A session that only made
progress leaves it alone. It describes the present, never what was done (that goes to `## Stages`).
The as-of time comes from `TZ=Asia/Shanghai date '+%Y-%m-%d %H:%M'`.

```
## State
_as of <YYYY-MM-DD HH:MM CST>_
state:       active | parked — <check id(s), due> or <waiting on whom> | blocked — <on what>
             (these words only, no trailing punctuation: the pickers read the first word)
what:        <the case in one line: what it is and why it exists>
where:       <1–2 lines: the current position, verdict first>
decided:     <decision → why; one line each, ruled-out options included>
open:        <questions that still matter, one line each>
next_action: <one headline · who: agent | YJ | <team>>
aliases:     <optional: names that attach this case>
must-read:   <optional: files to read first>
```

**`## Handover`: the resume.** For the next session, cold. At most **15 lines**, **replaced at every
stop** (it is a scratchpad that never grows): where the last session stopped and how to go on.

```
## Handover
_as of <YYYY-MM-DD HH:MM CST> · <session name or "from log">_
stopped:     <where the last session stopped, 1–3 lines>
do next:     <the exact next steps, in order; commands or files, not intentions>
established: <facts not to re-derive → where the evidence is, one line each>
gotchas:     <traps this case has already bitten someone with>
read-next:   <only if needed: handover doc § / log heading / permalink>
```

A case with nothing left says `next_action: none` in State and has **no Handover** (delete it). A bean
with a State and no Handover is a legacy bean: read it as before, and write a Handover the first time
you stop work on it. Old States that carry `established:` / `read-next:` keep working; move those lines
into the Handover when you next rewrite.

Where the hook injects a case it prints State, then Handover. Pickers and `/pickup` list from State only
(`state:` word, `next_action:`).

Git commit subjects carry no case state: State + Handover are the only store.

If the repo keeps deferred checks (a log of dated follow-ups tied to a case), list the case's open
checks in State before writing. Another session may have added one since you last looked, and `state:`
must name all of them.

## Trackers: beans or kinora

Detect first: `.beans.yml` → beans; `.kinora/config.styx` (and `kinora` on PATH) → kinora. If both, the
repo's CLAUDE.md names the canonical one. Then use the matching column.

| | beans | kinora |
|---|---|---|
| The case | a bean | a kino in the **case root**: `tasks` if the config declares it (the *task* kino, not its plan), else `plans` (~/keep). Name it by its `name`, or by full 64-hex id: 8-hex prefixes do not resolve (grep the listing for `id <prefix>`) |
| Listing | `beans list` | `L=$(echo .kinora/store/*/$(cat .kinora/roots/<root>).styxl)`: one line per kino with `id`, `version`, `metadata {name …}`. Reads *committed* state |
| Read State | `python3 ~/.claude/scripts/case-context.py --case <id>` where installed, else the bean file's `## State` | `python3 ~/.claude/scripts/case-context.py --case <name-or-full-id>`, or `kinora resolve "<name>"`; State is the first `## State`, right under the `# ` title |
| Rewrite State | edit the bean file in place | `kinora resolve "<name>" > <scratch>`, Edit there, then `kinora store markdown <scratch> --id <id> --parents <version> --name "<name>" --provenance "case: <what changed>"`, repeating every `-m` key from the listing (metadata is per version, not inherited) |
| Record it | `git commit <bean file>` | on `main`: `kinora commit`, then `git add .kinora && git commit`. On a branch: no `kinora commit`; git-commit the staged files only, and take the next `--parents` from the `hash=` the last store printed (the listing is stale until main commits) |
| Stage notes | `## Stages` in the bean | `## Stages` in the kino, stored in the same version as the State |
| Changed cases | `git status --short .beans/` | `git status --short .kinora/` plus the cases named in the session |
| New case | `beans create … --body-file` | `kinora store markdown <file> --root <case root> --name "Task: <topic>" --provenance "case: opened"` |
| Close it | `beans update <id> -s completed` | re-store with `-m status::resolved=true` (a task *and* its plan, where the repo pairs them) |

In ~/keep, store **quietly** (skill `keep-kinora`: content via the Write tool, the store + commit as one
background command); its hook refuses anything else.

The backend contract is the table above: detect the tracker, list and read cases, then create, update,
or close them with that tracker's own storage commands. A new backend (for example GitHub Issues) adds
these operations without changing State, Handover, Stages, or the user-facing skills. The read-only
`case-context.py` and `pickup-list.py` helpers dispatch through the same contract.

## Verbs

**attach by lookup**: the hook only sees ids the user typed. When you find the case yourself (a search,
"continue it", an id in a link), read its State per the Trackers table, from inside the repo. Start from
that, not the whole record.

**switch <bean>**: before touching the next case, flush the one you are leaving (rewrite its Handover; its State only if the case itself changed)
(rewrite State, commit `beans: <id> — state`). Then name the next bean. The hook injects its State;
if it did not (already injected this session), read the State section of the bean file. A quick lookup
on another bean without changing its state is not a switch.

**wrap up**: flush every bean touched in this session (Handover always, State only on a real change) (`git status` on the beans dir shows
the candidates), then commit and push. Tell YJ in one line per bean: its `state` and `next_action`.

**park <bean>**: work stops on something that needs time. If the wait is time-bound and the repo keeps
checks, add one with `--bean` (its `--how` names the exact query and evidence window). Set `state: parked — <check id>`,
keep the bean in-progress. If nothing time-bound restarts it, move it to `todo` and let `next_action`
say what would.

**no State yet** (the hook says so): write one from the bean's log before working, in one read of the
bean (State for the overview, Handover for where it stopped). Do not open handover docs for this unless the log is empty.

## Friction log

When the protocol fails or costs more than it should, and `work.md` names a friction log, add one line
there: `- YYYY-MM-DD · <case> · <kind> · <what, and what would have prevented it>`. Kinds: `cold-miss` ·
`rederive` · `transcript-only` · `resume-cost` · `mixed` · `stale-block` · `ok`. Log `ok` too: a cold
start that just worked is data.

## Don'ts

- Don't append a second State or Handover, or a dated "update" under either. Rewrite in place; history belongs in `## Stages`.
- Don't put what was done into State ("done", "verified", "pushed" lines): that is a stage note. State says what the case is and where it stands.
- Don't touch State when only progress was made: rewrite the Handover instead.
- Don't put evidence in State. Point at the log section that holds it.
- Don't write commitments to other people into commit messages (case ids only).
