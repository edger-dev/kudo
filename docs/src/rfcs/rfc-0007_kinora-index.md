# RFC-0007: Kinora Index

- **Status**: Draft
- **Created**: 2026-12-14
- **Project**: Kudo (edger-dev/kudo)
- **Components**: Kinora, Moco, Kudo, Kura

## Summary

Kinora's files in Git (or in a `moco-place` store) remain the only source of
truth (RFC-0003). Everything needed to query a store — metadata predicates,
forward and reverse edges, unsuperseded tips, name resolution, and filtered
graph walks — belongs in a **derived, rebuildable index** (`kinora-index`).

This RFC settles the query surface, metadata and typing semantics, unified edge
model, freshness mechanism, single-store scope with thin federation, and the
backend choice. Backed by a spike comparing plain in-memory Rust maps against
embedded SurrealDB 4.1.0 across real stores and a 100k-kino synthetic dataset,
the first version uses **in-memory Rust maps behind a backend trait** — leaving
persisted or full-text backends as optional crates later once measured need
justifies them.

## Motivation

Kinora's storage layer (`staged/` events + append-only `roots/` streams) is
deliberately optimized for append-only writes, conflict-free merges, and
verifiable history — not for ad-hoc queries. Today every consumer either scans
all identities linearly or builds its own ad-hoc map:

- **First consumer — `kudo-context`**: `ContextStore` currently rebuilds a
  full `View` (`Resolver::load` + `HashMap<String, Vec<Event>>`) on every
  operation (~43 `self.view()` call sites in `kudo-context/src/store.rs`), then
  linearly scans `by_id` for `of_kind_in`, `tips_of`, `known`, and
  `cited_elsewhere`.
- **Next consumers**:
  - **Kinora CLI**: fast `name → id` lookup, current version resolution,
    filtered `list`, `links`/`backlinks`, and dangling-link checks.
  - **Kudo decision map**: traversing write-once decision/claim/evidence kinos
    and their latest status records (specified in a later kudo RFC).
  - **Agent "related context"**: finding nearby specs, tasks, and notes via
    multi-hop graph walks.
  - **Kura at 100k+**: evaluating dynamic-collection metadata predicates
    (`a-dynamic-collection-stores-a-predicate`) and backup rules over large
    media archives (RFC-0005).

Separating a single derived index layer from storage keeps Kinora's on-disk
format simple and lets all of these consumers share one query model, one edge
definition, and one freshness rule.

## Core Queries

The index must answer five core queries:

1. **Metadata predicate** — evaluates the expression grammar already decided in
   kinora's `a-dynamic-collection-stores-a-predicate` (`3b5a71c6`): `eq`,
   `range`, `prefix`, `has`, combined with `and`, `or`, `not`.
2. **Edges in both directions** — forward links and reverse backlinks,
   filterable by edge type and source.
3. **Tips / latest per subject** — unsuperseded versions of a kino identity
   (for `MultipleHeads` and `kudo-context` head chains), and latest write-once
   state record(s) per subject ordered by parent chain (returning a set of
   tips, plus a `latest_one()` helper that flags contested state).
4. **`name → id`** — resolving a `metadata.name` value from tip versions to its
   matching kino id(s).
5. **Filtered recursive walk** — starting from one or more seed nodes, follow
   edge types `X, Y, …` in chosen direction(s) to arbitrary depth, with per-node
   predicates and stop conditions (e.g., cycle guard, max depth, stop-at-match).
   *(This query is new and was not benchmarked in the backend spike.)*

**Deferred**: Full-text search and vector similarity search are explicitly out
of scope for v1.

## Design

### Metadata Semantics

- **Each version carries its full metadata map.** This matches what Kinora's
  code already does (`Event::metadata` and `RootEntry::metadata` are complete
  per-version `BTreeMap<String, String>` maps). Current metadata for a kino is
  simply the head version's map (or each tip's map when forked).
- **Carry-forward is a tooling concern, not a read-time merge.** On
  `store --parents …`, tooling carries the parent version's metadata map forward
  by default unless a field is explicitly overridden (`-m`) or unset (via an
  explicit unset flag). On disk, the new version event still stores the
  resulting full map.
  - **Multi-parent carry-forward** (same rule for fork resolution and combine,
    with no ancestor walk): fields equal across all parents are carried
    forward automatically; fields that differ across parents, or are present in
    only some parents, must be supplied with `-m` or explicitly unset,
    otherwise `store` refuses and lists exactly those fields. A Dolt-style
    three-way per-field merge is a possible later upgrade (the strict refusal
    set is a strict superset/compatible subset of what a three-way merge would
    flag or auto-resolve).
- **No latest-wins-per-field.** RFC-0003's original "latest-wins per field by
  timestamp" rule is **rejected**: wall-clock timestamps create clock-skew
  winners and subtle silent forks across machines.
- **Changing state uses write-once records chained by parent.** Mutable-feeling
  domain state (task status, due dates, whose move, settlements) is modeled as
  small write-once kinos that reference their subject, following
  `kudo-context`'s pattern. Each new state record lists the previous latest
  record(s) for its subject as parent — forming a DAG just like kino versions,
  reusing the same tips logic, with **no sequence numbers** and no wall-clock
  ordering.
  - `latest_per_subject` returns a **set** of unsuperseded tips (usually of
    size one). Multiple tips represent **contested state**, surfaced explicitly
    and never silently resolved; a subsequent record naming all contested tips
    as parents resolves the contest.
  - A convenience helper `latest_one()` returns the single tip or flags the
    subject as contested.

### Typed Values and Schema Kinos

- **Values stay strings on disk.** No change to `Event::metadata` or
  `RootEntry::metadata` on disk, and no store migration.
- **Wire grammar for typed string values**:
  - **Canonical scalars**:
    - `time`: UTC RFC 3339 at fixed precision (so values sort lexicographically
      even when untyped).
    - `int`: base-10 decimal.
    - `bool`: `true` / `false`.
    - `ref`: 64-char lowercase hex kino id.
  - **Lists**: styx sequences, e.g. `(idea kinora)`.
  - **`links`**: a styx sequence of `type:id` items, e.g.
    `(spec:<id> plan:<id>)`; a bare `<id>` defaults to type `ref`.
  - **No structured values in metadata.** A link that needs `name`, `pin`, or
    `note` becomes a link kino (the planned extension) rather than an embedded
    object in metadata. (This supersedes RFC-0003's `metadata.links: [{type, id, name?, pin?, note?}]`
    sketch.) Kinograph entries keep their own `{id, name?, pin?, note?}` format
    because kinographs are content, not metadata.
- **Types are declared per key via schema kinos**:
  - Kinora's reserved bare keys are fixed in code and cannot be overridden:
    `tags` (`list`), `links` (`list of refs`), `draft` (`bool`), `inline`
    (`bool`), and string defaults for `name`, `title`, `description`,
    `entry_notes`.
  - Extension namespaces (e.g. `kudo::*`, `kura::*`) declare their key types in
    their own code **and** write those declarations into the store as a kino of
    a new reserved bare kind **`schema`** (styx content declaring that
    namespace's key types). Because declarations live in the store, every
    reader — the plain `kinora` CLI, Kura, or a future explorer — sees the same
    typed fields and the same edge graph without linking the extension's crate.
  - Schema kinos live in an auto-provisioned root **`schemas`** with policy
    `never` (parallel to `inbox` and `commits`). Each store carries its own
    schemas.
  - **One schema identity per namespace**; its tip is in force. Consumer code
    writes or updates its schema kino at startup only when its declarations
    differ (Phase 3 makes storing unchanged content a no-op rather than an
    error).
  - **Two-pass index load**: pass 1 picks out `kind = schema` kinos directly
    from root entry lines (and staged events) to assemble the active type map;
    pass 2 parses and indexes everything else against it.
  - **Conflicts and evolution**: if a schema kino is forked (`MultipleHeads`)
    or two identities claim the same namespace, keys where they agree are
    typed, while keys where they disagree fall back to plain strings and are
    reported — loading never blocks. Absent schema means plain strings. A
    schema change reinterprets existing data on the next rebuild (accepted
    because the index is derived); values that fail to parse stay strings and
    are reported as diagnostics, never dropped.

### Unified Edge Model

All graph relationships are normalized into one edge record shape:

```text
Edge {
  from_id:      KinoId,
  from_version: VersionHash,
  edge_type:    String,
  to_id:        KinoId,
  to_version:   Option<VersionHash>, // set for pinned refs / parent edges
  source:       content | kinograph | metadata | parent,
}
```

- **Edge types by source**:
  - `kino://<64hex>` links in markdown content → `edge_type = "ref"`,
    `source = content`.
  - Kinograph entries (`{id, pin?, …}`) → `edge_type = "entry"`,
    `source = kinograph` (with `to_version = pin` when pinned).
  - Version `parents[]` → `edge_type = "parent"`, `source = parent`.
  - Metadata keys declared as references → `edge_type = <key>`,
    `source = metadata`. In particular, `links` is Kinora's reserved
    list-of-refs key carrying per-item types, and declared extension ref keys
    such as `kudo::context` and `kudo::origin_id` become first-class edges.
- **Tip-only vs full-history edges.** Content, kinograph, and metadata edges are
  extracted from **tip versions only**. `parent` edges cover **all** versions.
  Searching edges in historical (non-tip) versions is an on-demand scan over
  older versions, which root prune policy may have removed (intended).
- **Dangling targets are preserved and reported.** An edge whose `to_id` is not
  held in this store is still indexed, marked as "not held in this store", and
  surfaced by a `check` command so typos and broken references are caught.
- **Planned extension — "link kinos as edges".** A declared link kino kind with
  explicit `from`/`to` fields projected into the graph as a direct edge is a
  named future extension, not required for v1.
- **GC boundary.** The index **never** decides GC protection. `kinora commit`'s
  retention rules remain purely a deterministic function of committed roots and
  staged events; backlinks from the index may inform human or tooling checks
  ("still referenced?") without coupling commit semantics to the derived index.

### Freshness and Rebuild Lifecycle

- **Store fingerprint.** A store's indexable state is uniquely identified by:
  - the set of current root head versions (`.kinora/roots/<name>/<ts>-<hash>.styxl`
    filenames, plus reading the 64-byte body of any legacy `roots/<name>`
    pointer file so unmigrated roots remain exact), and
  - the set of staged event hashes (`.kinora/staged/<ab>/<event-hash>.jsonl`).
  Computing this fingerprint is two directory listings (plus 64-byte reads for
  any remaining legacy pointers) and is exact. *(Follow-up: migrate the
  `edger-dev/kinora` repo's remaining legacy `inbox` and `rules` pointer files
  to streams via `kinora commit`.)*
- **CLI processes**: build the index once per process invocation.
- **Long-running processes** (e.g. `kudo-node`): keep the index in memory,
  re-check the store fingerprint before each query, and rebuild when the
  fingerprint changes.
- **Deferred optimizations** — built only when measured as needed (for example,
  if a common command's cold start exceeds ~200 ms):
  1. Incremental rebuild scoped to changed roots / newly staged events.
  2. A persisted index cache under `~/.cache/kinora/<shorthash>-<name>/`
     (RFC-0003's cache path convention), keyed by the store fingerprint.

### Store Scope and Multi-Store Federation

- **One store = one index and one fingerprint.** The core index never merges
  multiple stores into a single undifferentiated graph.
- **Thin federation layer.** Querying across several open stores runs against
  each store's index and tags every result with its owning store (`repo-url`).
- **Cross-store resolution.** Dangling edges in store A can resolve against
  other open stores in the federation layer.
- **No cross-store head merging.** If the same kino id exists in two stores, it
  is reported per store; heads are never merged across store boundaries.
- **Remote queries** travel through `kudo`/`hub`, not `kinora` (preserving
  RFC-0006's layering rule: `kinora` is an engine and links no transport).

### Backend Architecture and Spike Evidence

`kinora-index` ships as a core library with **in-memory Rust maps**
(`HashMap`/`BTreeMap`/`HashSet`) behind a **backend trait**, so a persisted or
full-text backend can be added as an optional crate later without changing
callers.

#### Spike Evidence: Plain Rust vs Embedded SurrealDB 4.1.0

A throwaway spike (`kinora-index-spike`) extracted identical facts via
`kinora`'s library (`Resolver::load`, `identities()`, `ContentStore`,
`Kinograph::parse`) across three real local stores (`kinora`, `kudo`,
`kudo-context`) plus a 100k-kino synthetic scale-up (121k versions, 250k edges,
1k forks) and ran 6 representative queries (`of_kind_in`, `tips_of`,
`cited_elsewhere`, `backlinks`, 2-hop backlinks, `name → id`) on both backends
with 100% result parity:

| Metric | (A) Plain Rust | (A)+(B) SurrealDB 4.1.0 (`kv-mem`) | Delta |
|---|---:|---:|---:|
| Clean release build | 70.49 s | 1,609 s (26m 49s) | 22.8× |
| Incremental release build | 1.80 s | 8.31 s | 4.6× |
| Stripped release binary (`strip = true`) | 3.12 MiB | 112.01 MiB | +108.9 MiB (35.9×) |
| Backend LOC | 144 | 333 | 2.3× |
| `kinora` (181 kinos, 281 edges) build | 0.49 ms | 157.85 ms | 322× |
| `kudo` (437 kinos, 213 edges) build | 0.80 ms | 152.30 ms | 190× |
| `kudo-context` (238 kinos, 265 vers) build | 0.56 ms | 101.72 ms | 182× |
| `synthetic-100k` (100k kinos, 250k edges) build | 850.76 ms | 52,799.01 ms | 62× |
| `synthetic-100k` Q1 `of_kind_in` (p50, n=167) | 6.11 µs | 1,874.40 µs | 307× |
| `synthetic-100k` Q2 `tips_of` (p50, n=2) | 0.14 µs | 901.05 µs | 6,436× |
| `synthetic-100k` Q3 `cited_elsewhere` (p50) | 0.06 µs | 1,083.46 µs | 18,058× |
| `synthetic-100k` Q4 `backlinks` (p50, n=193) | 6.83 µs | 1,735.98 µs | 254× |
| `synthetic-100k` Q5 `2-hop` (p50, n=482) | 153.73 µs | 7,441.49 µs | 48× |
| `synthetic-100k` Q6 `name → id` (p50, n=1) | 0.20 µs | 1,785.76 µs | 8,929× |

**Why embedded SurrealDB 4.x is rejected for now:**

- **Build & binary weight**: Even with `default-features = false, features = ["kv-mem"]`,
  `surrealdb-core` pulls in `aws-lc-rs`, `geo`, `rstar`, `diskann`, `icu_*`,
  `lindera`, `html5ever`, `reqwest`, `object_store`, `jsonwebtoken`, `hyper`,
  and `egg`, adding +108.9 MiB stripped and ~26 minutes to a clean release
  build (and `surrealdb-core` 4.0+ pins `sysinfo ^0.39.6`, forcing MSRV Rust
  1.95+).
- **Rebuild & query floor**: Rebuilding 100k kinos took 52.8 s (62× slower than
  plain Rust's 0.85 s), and every query pays a ~0.1–1.8 ms async +
  parse/planner floor.
- **Schema friction**: Indexing arbitrary namespaced metadata keys
  (`kudo::kind`, `kudo::context`, `kudo::origin_id`) required flattening them
  into dedicated top-level columns, turning new indexed metadata keys into
  schema changes.

SurrealDB's real strengths — concise graph traversal syntax and integrated
full-text/vector search — may still be worth revisiting later for a standalone
explorer tool, where binary size and build time are isolated from `kinora` and
`kudo-node`.

**Future optional backend candidates** (behind the backend trait, when measured
need arrives):
- **Dolt-style indexes as moco trees**: one content-defined sorted map per
  index (`value → id`, plus edges stored in both directions), sharing
  `moco`'s tree format (`root-entries-live-in-mocos-tree`, `5ed885fa`).
- **SQLite / FTS5**: mature persisted index + full-text search with a fraction
  of SurrealDB's footprint.

#### Forks and Disputed Root Entries

- **`MultipleHeads` stays as multiple tips.** The index records every
  unsuperseded tip per identity (`tips(id)` returns all of them, newest first).
  Forks are first-class data, never collapsed by a tiebreaker.
- **Disputed root entries are kept as data.** When `kinora::roots::fold_heads`
  reports disputed entries across concurrent root heads (`BTreeMap<KinoId, Vec<VersionHash>>`),
  the index stores them explicitly per `(root, kino_id)` so callers can surface
  or inspect disputes without failing the whole index load.

### Worked Example: Case Map with Current Status

The kudo decision map itself is out of scope here and gets its own kudo RFC.
To validate that the five core queries are sufficient, here is how "the map of
case `C` with current status" expresses against the planned `kinora-index` API:

- **Data shape**:
  - Case root, decision nodes, claims, and evidence are write-once kinos with
    `kudo::case = C` and `kudo::kind ∈ {case, decision, claim, evidence}`.
  - Relations between nodes are `ref` edges (from `kino://` links) or declared
    metadata reference edges (e.g. `kudo::supports`, `kudo::blocks`).
  - Status updates are write-once kinos with `kudo::kind = status`,
    `kudo::subject = <node-id>`, `kudo::state = open|decided|superseded`, and
    the previous latest status record(s) for that subject named as parent(s)
    (no sequence numbers).
- **Query plan**:
  1. **Walk the case graph (Query 5 — filtered recursive walk)**:
     ```text
     nodes = index.walk(Walk {
       seeds:      [C],
       edges:      [("ref", Both), ("kudo::supports", Both), ("kudo::blocks", Both)],
       node_where: Pred::eq("kudo::case", C),
       stop_when:  Stop::visited_or_depth(16),
     })
     ```
  2. **Fetch current status for each node (Query 1 + Query 3 — latest per subject)**:
     ```text
     // Returns a set of unsuperseded tips per subject; >1 tip = contested state.
     statuses = index.latest_per_subject(
       subject_key: "kudo::subject",
       subjects:    nodes.ids(),
       where_pred:  Pred::eq("kudo::kind", "status"),
     )
     // Or `index.latest_one(...)` to get the single tip or flag contested.
     ```
  3. **Surface dangling references (Query 2)**:
     ```text
     dangling = index.edges_from(nodes.ids())
       .filter(|e| !e.target_held_in_store)
     ```
     In a federated view (e.g. `kudo-context` + `kudo` repo), the federation
     layer resolves those dangling edges against the other open stores and tags
     each resolved node with its `repo-url`.

### Relationship to Existing Kinora Drafts and RFCs

- **RFC-0003 (Kinora Bootstrap)**: Settles the metadata open question raised in
  RFC-0003's Dec 2026 refresh (rejecting latest-wins-per-field in favor of
  per-version full maps + write-once state records) and revisits RFC-0003's
  "backlinks indexed in the cache layer post-bootstrap" intent.
- **RFC-0005 (Storage Layering and Kura)**: Provides the query engine for
  Kura's dynamic collections and backup rules (`a-dynamic-collection-stores-a-predicate`),
  keeping bytes in Moco and metadata/graph queries in Kinora.
- **RFC-0006 (Component Boundaries)**: `kinora-index` lives in the `kinora`
  engine layer (no transport, no UI); remote cross-store queries stay in
  `kudo`/`hub`.
- **Supersedes kinora typed-links draft (`e298936a`)**: This RFC supersedes
  "Typed non-composition links between kinos + reverse lookup" by unifying
  `links` metadata, `kino://` content refs, kinograph entries, declared
  metadata ref keys, and `parent` links into one edge model and index. Updating
  or retiring `e298936a` in `edger-dev/kinora` is a follow-up task.
- **Kinora task-lifecycle draft (`617c9ea4`)**: Status maps onto Q1
  (write-once status records chained by parent) and epic/parent relationships
  map onto Q3 (typed metadata/ref edges). "Sinking" a done task is split in
  two:
  - **Out of view** is an index query (`latest status != done`), available
    immediately with no storage mechanics.
  - **Out of storage** is deferred and explicit: if ever needed, completion
    `assign`s the task **and** its status records together to a sinking root
    (*rule: records move with their subject*).
  Task status vocabulary and pruning choices stay in the task-lifecycle spec.
  *(Growth note: `kudo-context`-style stores write many small state records;
  storage compaction/pruning of old state records is deferred until actual
  store size is measured.)*
- **Kinora GC waterline draft (`4b0c148a`)**: Stays separate. The index copes
  with pruning (tip-only edges, dangling targets kept and reported, backlinks
  available for advisory "still referenced?" checks) without ever deciding GC
  protection. *Tension noted*: `4b0c148a` / `commit.rs` cross-root retention
  must remain strictly driven by committed kinograph entries, never by the
  derived index.

## Rejected Alternatives

- **Latest-wins per-field metadata**: Rejected because timestamp-based field
  merging produces clock-skew winners and subtle silent forks across machines.
- **Typed values on disk**: Rejected because changing `BTreeMap<String, String>`
  on disk forces a format change and store migration for no storage benefit when
  types can be declared per key and parsed at index time.
- **Ad-hoc CSV/colon list syntax**: Rejected because it re-invents quoting and
  escaping rules that styx sequences already handle cleanly.
- **Every metadata value as a styx expression**: Rejected because it double-encodes
  plain strings and is hostile to CLI `-m key=value` authoring.
- **Hash or timestamp tiebreaks on concurrent state records**: Rejected because
  hash tiebreaks silently hide conflicts and timestamp tiebreaks depend on
  wall-clock skew; contested state must surface as multiple tips.
- **SurrealDB-on-moco via internal `Transactable` trait**: Rejected because
  SurrealDB's storage trait has no SemVer stability guarantee and its MVCC key
  layout fights moco's content-defined chunk sync.
- **Merged multi-store graph**: Rejected because merging heads and ids across
  independent stores blurs provenance, breaks per-store fingerprinting, and
  invents cross-store conflict semantics where per-store reporting with a thin
  federation layer is cleaner.

## Phased Delivery

1. **Phase 1 — Core + in-memory backend + `kudo-context` migration**:
   Implement `kinora-index` core types, backend trait, in-memory Rust backend,
   store fingerprinting (including legacy pointer fallback), and migrate
   `kudo-context` off `View::load` (replacing its ~43 per-call full rebuilds
   with a fingerprint-checked in-memory index).
2. **Phase 2 — CLI integration**: Wire `kinora` CLI lookups onto the index
   (`resolve` by name, filtered `list`, `links` / `backlinks`, and `check` for
   dangling references and parse diagnostics).
3. **Phase 3 — Schema kinos + metadata carry-forward**: Add the reserved
   `schema` kind and auto-provisioned `schemas` root, two-pass schema loading,
   make storing unchanged content a no-op (so consumer startup schema checks
   are idempotent), and add parent metadata carry-forward (with multi-parent
   disagreement refusal and explicit unset) on `kinora store --parents`.
4. **Phase 4 — Incremental and persisted index (only when measured)**: Add
   per-root incremental rebuilds and fingerprint-keyed persistence under
   `~/.cache/kinora/<shorthash>-<name>/` once cold-start measurements justify it
   (e.g. common CLI commands exceeding ~200 ms, or Kura at 100k+).

## Open Questions

1. **Cross-identity `parents` for write-once state records in `store_kino`**:
   State records are distinct write-once kinos that chain by naming the
   previous latest record as parent. In `kinora` today, `store_kino` rejects
   non-empty `parents` when `id` is omitted (`StoreKinoError::ParentsWithoutId`),
   requiring callers to pass an explicit `--id` (detach) or else use a declared
   metadata ref key (e.g. `kudo::prev`) instead of `Event::parents`. Phase 1
   needs to settle whether write-once state chains use `Event::parents` (by
   allowing birth-with-parents in `store_kino`) or a declared metadata ref key.
2. **Rendering visibility of the `schemas` root**: Like `commits` (which
   `kinora render` currently skips by hardcoded name), Phase 3 should decide
   whether `kinora render` hides `schemas` or renders schema kinos as
   reference pages.
