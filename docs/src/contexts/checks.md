# Due items and checks

The context store keeps queue, dependency, claim, submission, and check records for task-specific agents and future puppet runners. The generic worker and automatic waker have been retired; these records remain available through the context-store library and the manual CLI.

## Queueing

```
kudo-shim context enqueue <context> --due +2h "rotate the key"
kudo-shim context check <context> "the backup ran" \
    --pass "a snapshot newer than 26 hours" \
    --window "the last 26 hours" --due +1d
```

A time is `+30m`, `+2h`, `+1d`, or an RFC 3339 time. Before it, the item is not ready. Once due, it goes before items with no due time. `context show` counts the items not yet due and names the next one's time.

## Dependencies and blocked work

Name earlier items with repeated `--after` flags when their work must submit first:

```
kudo-shim context enqueue <context> "land the schema change"
kudo-shim context enqueue <context> --after <item> "update the client"
```

A dependent item is **waiting**, not ready, until every named item has submitted. Dependencies must be distinct existing items in the same context; release and blocked outcomes do not satisfy them.

The context-store API also records blocked attempts. A blocked submission settles the claim, leaves the head unchanged, and makes the item wait for the named submissions. A release makes an unfinished item ready immediately.

## Checks and evidence

A check record describes what passes and the evidence window. A submission can close it with `pass`, `fail`, or `snooze` and a note; a snooze queues the same check again for the requested time. Verdicts are stored in the submission history, so the context's log is also the check log.

Context-bound sessions can use `context_read`, `evidence`, and `inbox` through the MCP shim. These calls reach the context store directly and work without a hub. The former queue-execution calls `pull`, `submit`, and `release` were removed with the generic worker.

A context-bound session's job starts and ends can be traced in the context store, including a bounded excerpt of job output. Raw transcripts and shell output can contain credentials; keep secrets out of records written to a shared mirror.

## Wake-node metadata

Existing `wake-node` declarations remain readable for a future task-specific runner:

```
kudo-shim context wake-node <context> yolo
```

No service currently consumes these declarations or starts sessions automatically.
