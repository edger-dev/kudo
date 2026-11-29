# Rethinking context coordination and the mirror

Status: exploratory draft, 29 November 2026. No implementation is implied.

## Three possible models

### Local execution plus GitHub collaboration

One kudo node owns its local execution state. GitHub Issues holds
contributor-visible tasks and discussion. This is the easiest model to start
and collaborate in, but GitHub is unsuitable for high-frequency leases,
claims, traces, and evidence.

### One hub-hosted context service

Moco provides the runtime and storage abstraction. One authoritative hub owns
queue and context state, and other nodes access it through the hub network.
This is the preferred long-term model if multi-node execution becomes a real
requirement, but it needs a real service API and availability model.

### Federated object-store mirror

Each node keeps a local store and synchronizes write-once objects through a
shared backend. This supports offline, multi-writer operation, but has the
most complex consistency model and is unnecessary for current single-node
work.

## Recommended direction

Use local execution plus GitHub collaboration now. Adopt one hub-hosted
context service when multi-node execution becomes a real requirement. Keep a
federated mirror only if offline multi-writer operation remains necessary.

## Separate the kinds of state

### Collaboration and project context

GitHub Issues can hold implementation ideas and tasks, design discussions,
contributor-visible status, review decisions, and links to PRs. It is mutable,
familiar, and accessible to contributors who do not use kinora.

### Durable semantic knowledge

Kinora can hold specs and decisions with provenance, durable context and
evidence, established findings, and links back to GitHub Issues and PRs. It
does not need to be the exclusive context store; it is most useful where
immutability, provenance, and composition provide real value.

### Execution state

Worker claims, leases, queues, traces, and progress should not move into
GitHub Issues. They need a purpose-built local or central context engine.

## Near term: edger-yolo only

For single-node development:

- The local kudo context store is authoritative.
- The R2 mirror is optional and can be disabled.
- The hub/MCP still handles remote notes, commands, and messages.
- Worktrees isolate code; PRs hand off completed changes.
- GitHub Issues can become an intake and collaboration surface without
  synchronization initially.

Initially, use links rather than bidirectional sync:

```text
GitHub Issue ↔ local kudo context ↔ resulting PR
```

Automatic GitHub synchronization should wait until the ownership rules are
clear.

## Longer term: hub-hosted moco context service

When multiple worker nodes are needed again:

- Run one authoritative context service on the home hub.
- Let moco `Place` abstract byte storage; S3, COS, RustFS, or local storage
  becomes configuration.
- Access context operations through the hub network.
- Use S2Lite or another event channel for change notifications only.
- Do not treat notifications as the source of truth.
- Do not federate multiple authoritative hubs initially.

A central service replaces the mirror for coordination, not necessarily local
caching or offline reads.

## The mirror's remaining role

The existing mirror should remain an optional backend, not a required
architectural layer. It becomes attractive again only if both conditions hold:

- multiple nodes must coordinate work;
- those nodes must continue operating and writing while disconnected from the
  authoritative hub.

No COS/R2 provider migration is needed for the current single-node phase.

## Open questions for revisit

- What transitions a GitHub Issue into a kudo execution context?
- Which system owns status after implementation starts?
- What consistency guarantees does the hub context service provide for claims
  and submissions?
- Are offline nodes read-only, or may they queue writes for later
  reconciliation?
- How are context snapshots rebuilt after losing the event channel?
- Where do raw transcripts and backups live?
- Does moco's working-copy model simplify the central service, or add
  unnecessary complexity?
