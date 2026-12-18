# Case workflow

Kudo's `case`, `handoff`, `wrapup`, and `pickup` skills keep resumable work in the repository's existing task tracker. A case record has three sections:

- `State`: a size-capped overview, rewritten only when the case itself changes.
- `Handover`: a replaceable cold-start brief for the next session.
- `Stages`: short append-only notes recording what happened at each stop.

The nearest `.beans.yml` selects beans; otherwise `.kinora/config.styx` selects kinora. Beans is a transitional backend. The storage-specific commands live in the `case` skill's backend table, so another backend such as GitHub Issues can be added without changing these three sections or the user workflow.

## Read-only helpers

`scripts/case-context.py` is a UserPromptSubmit helper. A prompt containing a beans id or full kinora kino id receives that case's State and Handover once per session. Direct lookup accepts either backend:

```sh
python3 scripts/case-context.py --case <beans-id|kinora-name|full-kino-id>
```

`scripts/pickup-list.py` lists parked and active cases, waiting cases whose checks are ready, shelved cases, and malformed State blocks. Resolved kinos are excluded. Its normal output is suitable for `/pickup`; `--brief` provides a short list and `--banner` wraps it as a SessionStart hook payload.

```sh
python3 scripts/pickup-list.py
python3 scripts/pickup-list.py --json
python3 scripts/pickup-list.py --waiting
python3 scripts/pickup-list.py --shelved
```

The helpers never mutate a tracker. Hook mode stays quiet when no supported tracker or backend CLI is available; direct commands report the error.

Run the backend fixtures with:

```sh
mise run test-case-workflow
```
