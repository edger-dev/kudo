# RFC-0007: Kinora Index

- **Status**: Draft
- **Created**: 2026-12-14
- **Review**: Independently reviewed 2026-12-14 against `edger-dev/kinora`, kinora's spec kinos, `kudo-context`, and RFCs 0003/0005/0006; review findings applied below.
- **Project**: Kudo (edger-dev/kudo)
- **Components**: Kinora, Moco, Kudo, Kura

## Summary

Kinora's files in Git (or in a `moco-place` store) remain the only source of
truth (RFC-0003). Everything needed to query a store — metadata predicates,
forward and reverse edges, unsuperseded tips, name resolution, and filtered
graph walks — belongs in a **derived, rebuildable index** (`kinora-index`,
living at `edger-dev/kinora/crates/kinora-index`).

This RFC settles the query surface, event-level indexing model, metadata and
typing semantics, unified edge model, freshness mechanism, single-store scope
with thin federation, and the backend choice. Backed by a spike comparing plain
in-memory Rust maps against embedded SurrealDB 4.1.0 across real stores and a
100k-kino synthetic dataset, the first version uses **in-memory Rust maps behind
a backend trait** — leaving persisted or full-text backends as optional crates
later once measured need justifies them.

## Motivation

Kinora's storage layer (`staged/` events + append-only `roots/` streams) is
deliberately optimized for append-only writes, conflict-free merges, and
verifiable history — not for ad-hoc queries. Today every consumer either scans
all identities linearly or builds its own ad-hoc map:

- **First consumer — `kudo-context`**: `ContextStore` currently rebuilds a
  full `View` (`Resolver::load` + `HashMap<String, Vec<Event>>`) on every
  operation (43 `self.view()` call sites in `kudo-context/src/store.rs`), then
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

The index must answer five core queries, plus direct event/version access for
consumers like `kudo-context`:

1. **Metadata predicate** — evaluates the expression grammar decided in kinora's
   `a-dynamic-collection-stores-a-predicate` (`3b5a71c6`) as refined below:
   `eq`, `range`, `prefix`, `has`, combined with `and`, `or`, `not`. Every
   predicate query takes a **scope**: `tip` (default), `birth`, or `any`
   version. On a forked identity (`MultipleHeads`), a `tip`-scoped predicate is
   evaluated per tip: the identity matches if any tip matches, and the result
   reports which tip(s) matched.
2. **Edges in both directions** — forward links and reverse backlinks,
   filterable by `(source, edge_type)`.
3. **Tips / latest per subject** — unsuperseded versions of a kino identity
   (for `MultipleHeads` and `kudo-context` head chains), and latest write-once
   state record(s) per subject via the reserved `supersedes` metadata ref list
   (returning a set of unsuperseded records, plus a `latest_one()` helper that
   flags contested state).
4. **`name → id` and ID-prefix lookup** — resolving a `metadata.name` value from
   tip versions to its matching kino id(s), and resolving a hex `KinoId` prefix
   to matching identities (used by `kudo-context::resolve_context`).
5. **Filtered recursive walk** — starting from one or more seed nodes, follow
   `(source, edge_type)` pairs in chosen direction(s) to arbitrary depth, with
   per-node predicates and stop conditions (e.g., cycle guard, max depth,
   stop-at-match). *(This query is new and was not benchmarked in the backend
   spike.)*

**Event/version accessors**: Because the index covers every event (not only
tips), it also exposes `birth(id)`, `versions(id)`, and `version(id, hash)`
(each returning event `ts` and metadata), plus all-version-hash membership
(`contains_version(hash)`).

**Deferred**: Full-text search and vector similarity search are explicitly out
of scope for v1.

## Design

### Event-Level Indexing Model

The index covers **every event**, not only tip versions:

- **Keyed by `event_hash` (`Event::event_hash()`).** All versions of all
  identities are kept, including multiple staged birth events that share the
  same `(id, hash)` with different metadata. `kudo-context`'s lock-free claim
  race (`claim_birth` in `kudo-context/src/store.rs`, where two racing pulls for
  `(item, attempt)` write identical content bytes and therefore identical
  `(id, hash)` with different `kudo::lease` metadata, and readers pick the
  smallest lease) relies on preserving every such birth event.
- **Why birth and historical events must be indexed.** `kudo-context` stores
  `kudo::kind = "context"` and `kudo::worktree = "lease"` on a context's
  superseded birth event while tip versions carry only `kudo::kind = "head"`,
  looks up arbitrary historical head versions by hash in `provenance()`, walks
  all head versions in `head_chain()`, and checks all held version hashes in
  `known()` / `cache_cited()`. Indexing all events with scoped predicates
  (`tip` / `birth` / `any`) and `birth(id)` / `versions(id)` / `version(id, hash)`
  accessors lets `kudo-context` replace `View` completely without keeping a
  parallel event map.
- **Load path and disputes.** Phase 1 reads `Ledger` + `kinora::roots::*`
  directly (or extends `Resolver`) rather than wrapping today's `Resolver::load`
  unchanged, because `Resolver::load` currently discards per-root ownership and
  `fold_heads`'s `disputed` map.
  - **`MultipleHeads` stays as multiple tips.** `tips(id)` returns every
    unsuperseded tip per identity, newest first. Forks are first-class data,
    never collapsed by a tiebreaker.
  - **Disputed root entries are kept as data.** When `kinora::roots::fold_heads`
    reports disputed entries across concurrent root heads
    (`BTreeMap<String, Vec<String>>`), the index stores them explicitly per
    `(root, kino_id)` so callers can surface or inspect disputes without failing
    the whole index load.
  - **Missing root history is non-fatal per root.** If `RootHistory::walk`
    returns `RootsError::MissingVersions` for a forked root, the index marks
    that root **incomplete** with a diagnostic and still loads all other roots.

### Metadata Semantics

- **Each version carries its full metadata map.** This matches what Kinora's
  code already does (`Event::metadata` and `RootEntry::metadata` are complete
  per-version `BTreeMap<String, String>` maps). Current metadata for a kino is
  the tip version's map (or each tip's map when forked).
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
  winners and subtle silent forks across machines. *(Follow-up: retire the
  unused `merge_metadata` helper in `kinora/crates/kinora/src/value.rs`.)*
- **Changing state uses write-once records chained by `metadata.supersedes`.**
  Mutable-feeling domain state (task status, due dates, whose move,
  settlements) is modeled as small write-once kinos that reference their
  subject, following `kudo-context`'s pattern. Each new state record names the
  previous latest record(s) for the same subject in a new reserved bare metadata
  key **`supersedes`** (`list<ref>`, a styx sequence of 64-hex kino ids).
  - **Tips per subject** = records of that subject that nothing supersedes — a
    single reverse-edge lookup (`source = metadata, edge_type = "supersedes"`),
    with **no sequence numbers** and no wall-clock ordering.
  - `latest_per_subject` returns a **set** of unsuperseded records (usually of
    size one). Multiple unsuperseded records represent **contested state**,
    surfaced explicitly and never silently resolved; a subsequent record naming
    all contested records in `supersedes` resolves the contest.
  - A convenience helper `latest_one()` returns the single tip or flags the
    subject as contested.
  - **Content uniqueness invariant**: A write-once state record's **content
    bytes** must include its subject id and the id/hash(es) it supersedes (plus
    a random nonce where needed, e.g. for an initial record or repeatable event),
    so its content hash — and therefore its kino identity — is unique by
    construction. This prevents content-hash collisions across transitions such
    as `open → decided → open`, matching `kudo-context`'s existing practice of
    embedding a `<!-- kudo … <nonce> -->` / marker line in record bodies.
  - **Kinora core stays unchanged**: `Event::parents` remains strictly for
    same-identity version DAGs; `store_kino`'s `ParentsWithoutId` guard,
    `validate_event_shape`, and `Event::is_birth` do not need to change.

### Typed Values, Predicates, and Schema Kinos

- **Values stay strings on disk.** No change to `Event::metadata` or
  `RootEntry::metadata` on disk, and no store migration.
- **Wire grammar for typed string values**:
  - **Canonical scalars**:
    - `string`: plain UTF-8 string (default).
    - `time`: UTC RFC 3339 at fixed precision (so values sort lexicographically
      even when untyped).
    - `int`: base-10 signed 64-bit decimal.
    - `bool`: `true` / `false`.
    - `ref`: 64-char lowercase hex kino id.
  - **Lists**: styx sequences, e.g. `(idea kinora)`. Parameterized as
    `list<string>`, `list<ref>`, etc. Allowing `list<ref>` for extension keys
    covers multi-reference fields such as `kudo::after`, `kudo::blocked_on`, and
    `kudo::evidence`.
  - **Legacy CSV fallback**: Readers of list-typed keys accept the legacy
    comma-separated form (e.g. `tags=one,two`, `kudo::after=a,b`) so existing
    kinos and `kudo-context` records remain readable, and report a diagnostic so
    callers know the value is unmigrated.
  - **`links`**: a styx sequence of `type:id` items, e.g.
    `(spec:<id> plan:<id>)`; a bare `<id>` defaults to type `ref`.
    - **Ids only at store time**: `links` values carry 64-hex ids, never names;
      no name resolution happens inside `links` at store time (a CLI may resolve
      a name to an id before writing).
    - **Reserved edge types cannot be used as `links` item types**: `ref`,
      `entry`, `parent`, and `supersedes` are forbidden as explicit `type:`
      prefixes in `links` (bare `<id>` still defaults to `ref`).
  - **No structured values in metadata.** A link that needs `name`, `pin`, or
    `note` becomes a link kino (the planned extension) rather than an embedded
    object in metadata. (This supersedes RFC-0003's `metadata.links: [{type, id, name?, pin?, note?}]`
    sketch.) Kinograph entries keep their own `{id, name?, pin?, note?}` format
    because kinographs are content, not metadata.
- **Predicate semantics (refining kinora spec `3b5a71c6`)**:
  - `has(key)` tests **key existence** on the target event's metadata map.
  - `eq(key, val)` tests scalar equality; on a **list-typed key**, `eq` tests
    **list membership** (whether `val` is an element of the list).
  - `range(key, lo?, hi?)` uses an **inclusive lower bound** and an **exclusive
    upper bound** (`[lo, hi)`), and either bound may be open (`None`).
  - `prefix(key, s)` tests string prefix match.
  - **Parse-fallback safety**: A typed comparison (`eq`, `range`, etc.) **never**
    matches a value that failed to parse into the key's declared type and fell
    back to a plain string; such failures are reported as diagnostics.
- **Types are declared per key via code declarations (Phase 1) and schema kinos
  (Phase 3)**:
  - Kinora's reserved bare keys are fixed in code and cannot be overridden:
    `tags` (`list<string>`), `links` (`links`), `supersedes` (`list<ref>`),
    `draft` (`bool`), `inline` (`bool`), and `string` defaults for `name`,
    `title`, `description`, `entry_notes`.
  - **Phase 1 (before schema kinos)**: Callers pass extension key-type
    declarations in code via `IndexOptions` (an in-memory type registry), so
    `kudo-context` and early consumers can use typed predicates and extension
    ref edges immediately in Phase 1.
  - **Phase 3 (persisted schema kinos)**: Extension namespaces (e.g. `kudo::*`,
    `kura::*`) declare their key types in code **and** persist those
    declarations into the store as a kino of a new reserved bare kind
    **`schema`** (styx content declaring that namespace's key types). Because
    declarations live in the store, every reader — the plain `kinora` CLI, Kura,
    or a future explorer — sees the same typed fields and edge graph without
    linking the extension's crate.
  - **Schema kino styx format**:
    ```styx
    namespace kudo
    keys {
      kind        string
      context     ref
      subject     ref
      origin_id   ref
      supports    list<ref>
      blocks      list<ref>
      after       list<ref>
      blocked_on  list<ref>
      evidence    list<ref>
      due         time
      attempt     int
      check       bool
    }
    ```
  - **`schemas` root and rendering**: Schema kinos live in an auto-provisioned
    root **`schemas`** with policy `never` (parallel to `inbox` and `commits`).
    `kinora commit` automatically routes unassigned `kind == "schema"` kinos to
    `schemas` (never `inbox`). `kinora render` hides them by skipping
    `kind == "schema"` in the library renderer (`render.rs`, alongside `"root"`
    and `"commit-archive"`) as well as filtering the `"schemas"` root name in
    the non-git fallback (`build_owners_map`). Each store carries its own
    schemas.
  - **One schema identity per namespace**; its tip is in force. Consumer startup
    uses an explicit **idempotent update helper** (e.g. `store_if_changed`) that
    compares content hash and metadata against the identity's sole current head
    and writes only when they differ — avoiding both `SelfParenting` errors on
    unchanged version updates and leaking duplicate staged birth events with a
    fresh `ts` on every process start.
  - **Two-pass index load**: pass 1 picks out `kind == "schema"` kinos through
    `kinora`'s root-entry reader API (plus staged events) — never by scanning
    raw `.styxl` lines directly, so it survives `5ed885fa`'s move to moco trees
    — to assemble the active type map; pass 2 parses and indexes everything else
    against it.
  - **Conflicts and evolution**: if a schema kino is forked (`MultipleHeads`)
    or two identities claim the same namespace, keys where they agree are
    typed, while keys where they disagree fall back to plain strings and are
    reported — loading never blocks. Absent schema means plain strings (unless
    supplied via `IndexOptions`). A schema change reinterprets existing data on
    the next rebuild (accepted because the index is derived); values that fail
    to parse stay strings and are reported as diagnostics, never dropped.

### Unified Edge Model

All graph relationships are normalized into one edge record shape:

```text
EdgeTarget = Identity(KinoId) | Version(VersionHash) | Unresolved(Hash)

Edge {
  from_id:      KinoId,
  from_version: VersionHash,
  edge_type:    String,
  target:       EdgeTarget,
  to_version:   Option<VersionHash>, // set for pinned kinograph refs
  source:       content | kinograph | metadata | parent,
}
```

- **Edge types by source**:
  - `kino://<64hex>` links in markdown content → `edge_type = "ref"`,
    `source = content`, `target = Identity(id)` (or `Unresolved(hash)` if not
    held in this store).
  - Kinograph entries (`{id, pin?, …}`) → `edge_type = "entry"`,
    `source = kinograph`, `target = Identity(id)` (or `Unresolved(hash)`),
    `to_version = pin` when pinned.
  - Version `parents[]` → `edge_type = "parent"`, `source = parent`,
    `target = Version(parent_hash)` (or `Unresolved(parent_hash)` if absent).
    Parent edges target **versions**, not identities, matching `Event::parents`.
  - Metadata keys declared as `ref` or `list<ref>` → `edge_type = <key>`,
    `source = metadata`, `target = Identity(id)` (or `Unresolved(hash)`). This
    includes `supersedes` (`edge_type = "supersedes"`), `links` (per-item
    `edge_type`, defaulting to `"ref"` for bare ids), and declared extension ref
    keys such as `kudo::context`, `kudo::origin_id`, `kudo::supports`, and
    `kudo::after`.
- **All-event vs tip-only edges**:
  - **Metadata, kinograph, and `parent` edges** are indexed from **all events**,
    with `from_version` recorded on every edge. (Default queries can filter to
    tips or inspect any version.)
  - **Content (`kino://`) edges** are extracted from **tip versions only**, and
    are **lazy or opt-in** via `IndexOptions` (e.g., `index_content_refs: bool`,
    default `false` or computed on first `content`-edge query) so consumers like
    `kudo-context` that never read content blobs during view load pay zero blob
    I/O. Searching content edges in historical (non-tip) versions remains an
    on-demand scan over older versions, which root prune policy may have removed
    (intended).
- **Dangling targets are preserved and reported.** An edge whose target is not
  held in this store is indexed with `EdgeTarget::Unresolved(hash)` and surfaced
  by a `check` command so typos and broken references are caught.
- **Planned extension — "link kinos as edges".** A declared link kino kind with
  explicit `from`/`to` fields projected into the graph as a direct edge is a
  named future extension, not required for v1.
- **GC boundary.** The index **never** decides GC protection. `kinora commit`'s
  retention rules remain purely a deterministic function of committed roots and
  staged events; backlinks from the index may inform human or tooling checks
  ("still referenced?") without coupling commit semantics to the derived index.

### Freshness and Rebuild Lifecycle

- **Store fingerprint.** A store's indexable state is identified using
  `kinora::roots`'s own discovery rules plus staged events:
  - all stream entry filenames under `.kinora/roots/<name>/<ts>-<hash>.styxl`
    (every entry in each root stream directory),
  - the 64-byte bodies of all legacy pointer files discovered by
    `kinora::roots`: `.kinora/roots/<name>`, interrupted-migration aside copies
    (`.kinora/roots/.<name>.legacy`), and git merge-conflict copies
    (`.kinora/roots/<name>~<branch>`), and
  - all staged event filenames from a sharded directory walk of
    `.kinora/staged/<ab>/<event-hash>.jsonl`.
  *(Follow-up: migrate the `edger-dev/kinora` repo's remaining legacy `inbox`
  and `rules` pointer files to streams via `kinora commit`.)*
- **Incomplete index tracking.** If an index build encounters a missing blob
  (e.g., a kinograph, schema, or opted-in content blob absent from
  `.kinora/store/`, or `RootsError::MissingVersions` on a forked root), the
  index is marked **incomplete** along with the missing blob paths / root names
  and re-checks those paths on subsequent queries even if the fingerprint is
  unchanged.
- **CLI processes**: build the index once per process invocation.
- **Long-running processes** (e.g. `kudo-node` / `ContextStore`): keep the index
  in memory, re-check the store fingerprint before each query, and rebuild when
  the fingerprint changes.
  - **`ContextStore` sync & lock ordering**: `ContextStore` holds a cached index
    behind its own lock, separate from `sync_state`. Every operation that calls
    `sync()` **must complete `sync()` and release `sync_state` before acquiring
    the index lock** (never holding both locks across network I/O), and then
    re-checks the store fingerprint so any staged events pulled from the mirror
    invalidate the cached index immediately.
- **Deferred optimizations** — built only when measured as needed (for example,
  if a common command's cold start exceeds ~200 ms):
  1. Incremental rebuild scoped to changed roots / newly staged events (and
     in-process `apply_event` on local writes).
  2. A persisted index cache under `~/.cache/kinora/<shorthash>-<name>/`
     (RFC-0003's cache path convention), keyed by the store fingerprint.

### Store Scope and Multi-Store Federation

- **One store = one index and one fingerprint.** The core index never merges
  multiple stores into a single undifferentiated graph.
- **Thin federation layer.** Querying across several open stores runs against
  each store's index and tags every result with its owning store (`repo-url`).
- **Cross-store resolution.** `Unresolved` edges in store A can resolve against
  other open stores in the federation layer.
- **No cross-store head merging.** If the same kino id exists in two stores, it
  is reported per store; heads are never merged across store boundaries.
- **Remote queries** travel through `kudo`/`hub`, not `kinora` (preserving
  RFC-0006's layering rule: `kinora` is an engine and links no transport).

### Backend Architecture and Spike Evidence

`kinora-index` ships as a workspace crate at
`edger-dev/kinora/crates/kinora-index` with **in-memory Rust maps**
(`HashMap`/`BTreeMap`/`HashSet`) behind a **backend trait**, so a persisted or
full-text backend can be added as an optional crate later without changing
callers. In accordance with RFC-0006's cross-component crate boundary rule
(given divergent `facet` versions across `moco`, `kinora`, and `hub`),
`kinora-index`'s public API exposes plain Rust types and **no `facet` types**.

#### Spike Evidence: Plain Rust vs Embedded SurrealDB 4.1.0

A throwaway spike (`kinora-index-spike`) extracted identical `Facts` structs via
`kinora`'s library (`Resolver::load`, `identities()`, `ContentStore`,
`Kinograph::parse`) across three real local stores (`kinora`, `kudo`,
`kudo-context`) plus an in-memory 100k-kino synthetic dataset (121k versions,
250k edges, 1k forks) and ran 6 representative queries (`of_kind_in`, `tips_of`,
`cited_elsewhere`, `backlinks`, 2-hop backlinks, `name → id`) on both backends
with 100% result parity.

*Measurement caveat*: The `build` rows below timed **only in-memory index
construction from pre-extracted `Facts` structs** (`MemIndex::build` vs
`SurrealIndex::build_mem`), **excluding disk I/O** (reading staged `.jsonl`
files, root `.styxl` streams, and content blobs). Phase 1 must therefore
benchmark end-to-end load from disk against a real, populated `kudo-context`
store (including staged-file reads) to verify real cold-start and rebuild
latency.

| Metric | (A) Plain Rust | (A)+(B) SurrealDB 4.1.0 (`kv-mem`) | Delta |
|---|---:|---:|---:|
| Clean release build | 70.49 s | 1,609 s (26m 49s) | 22.8× |
| Incremental release build | 1.80 s | 8.31 s | 4.6× |
| Stripped release binary (`strip = true`) | 3.12 MiB | 112.01 MiB | +108.9 MiB (35.9×) |
| Backend LOC | 144 | 333 | 2.3× |
| `kinora` (181 kinos, 281 edges) in-mem build | 0.49 ms | 157.85 ms | 322× |
| `kudo` (437 kinos, 213 edges) in-mem build | 0.80 ms | 152.30 ms | 190× |
| `kudo-context` (238 kinos, 265 vers) in-mem build | 0.56 ms | 101.72 ms | 182× |
| `synthetic-100k` (100k kinos, 250k edges) in-mem build | 850.76 ms | 52,799.01 ms | 62× |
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
- **Rebuild & query floor**: Rebuilding 100k kinos in memory took 52.8 s (62×
  slower than plain Rust's 0.85 s), and every query pays a ~0.1–1.8 ms async +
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

### Worked Example: Case Map with Current Status

The kudo decision map itself is out of scope here and gets its own kudo RFC.
To validate that the five core queries are sufficient, here is how "the map of
case `C` with current status" expresses against the planned `kinora-index` API
(with `kudo::supports` and `kudo::blocks` declared via `IndexOptions` in Phase 1
and persisted as a `schema` kino in Phase 3):

- **Data shape**:
  - Case root, decision nodes, claims, and evidence are write-once kinos with
    `kudo::case = C` and `kudo::kind ∈ {case, decision, claim, evidence}`.
  - Relations between nodes are `content` `ref` edges (from `kino://` links,
    with content-ref indexing enabled) or declared metadata reference edges
    (`kudo::supports`, `kudo::blocks`).
  - Status updates are write-once kinos with `kudo::kind = status`,
    `kudo::subject = <node-id>`, `kudo::state = open|decided|superseded`, and
    the previous latest status record(s) for that subject listed in
    `supersedes = (<prev-id> …)` (no sequence numbers; content body embeds
    subject id + superseded ids so each transition has a unique hash).
- **Query plan**:
  1. **Walk the case graph (Query 5 — filtered recursive walk)**:
     ```text
     nodes = index.walk(Walk {
       seeds:      [C],
       edges:      [
         (EdgeSource::Content,  "ref",            Both),
         (EdgeSource::Metadata, "kudo::supports", Both),
         (EdgeSource::Metadata, "kudo::blocks",   Both),
       ],
       node_where: Pred::eq("kudo::case", C), // scope: Tip; reports matching tip(s) on forks
       stop_when:  Stop::visited_or_depth(16),
     })
     ```
  2. **Fetch current status for each node (Query 1 + Query 3 — latest per subject)**:
     ```text
     // Reverse-edge lookup on (Metadata, "supersedes"): returns unsuperseded
     // status records per subject; >1 record = contested state.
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
       .filter(|e| matches!(e.target, EdgeTarget::Unresolved(_)))
     ```
     In a federated view (e.g. `kudo-context` + `kudo` repo), the federation
     layer resolves those `Unresolved` edges against the other open stores and
     tags each resolved node with its `repo-url`.

### Relationship to Existing Kinora Drafts and RFCs

- **RFC-0003 (Kinora Bootstrap)**: Settles the metadata open question raised in
  RFC-0003's Dec 2026 refresh (rejecting latest-wins-per-field in favor of
  per-version full maps + write-once state records) and revisits RFC-0003's
  "backlinks indexed in the cache layer post-bootstrap" intent.
- **RFC-0005 (Storage Layering and Kura)**: Provides the query engine for
  Kura's dynamic collections and backup rules (`a-dynamic-collection-stores-a-predicate`),
  keeping bytes in Moco and metadata/graph queries in Kinora.
- **RFC-0006 (Component Boundaries)**: `kinora-index` lives in the `kinora`
  engine layer (`edger-dev/kinora/crates/kinora-index`, no transport, no UI, no
  `facet` types in its public API); remote cross-store queries stay in
  `kudo`/`hub`.
- **Supersedes kinora typed-links draft (`e298936a`)**: This RFC supersedes
  "Typed non-composition links between kinos + reverse lookup" by unifying
  `links` metadata, `supersedes`, `kino://` content refs, kinograph entries,
  declared metadata ref keys, and `parent` links into one edge model and index.
  Updating or retiring `e298936a` in `edger-dev/kinora` is a follow-up task.
- **Kinora task-lifecycle draft (`617c9ea4`)**: Task status maps onto write-once
  status records chained by `metadata.supersedes` (Core Query #3) and
  epic/parent relationships map onto typed metadata/ref edges (Core Query #2).
  "Sinking" a done task is split in two:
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
  with pruning (lazy tip-only content edges, `Unresolved` targets kept and
  reported, backlinks available for advisory "still referenced?" checks) without
  ever deciding GC protection. *Tension noted*: `4b0c148a` / `commit.rs`
  cross-root retention must remain strictly driven by committed kinograph
  entries, never by the derived index.

## Rejected Alternatives

- **Latest-wins per-field metadata**: Rejected because timestamp-based field
  merging produces clock-skew winners and subtle silent forks across machines.
- **`Event::parents` across identities for state-record chains**: Rejected
  because birthing a new kino with non-empty `parents` collides with
  content-hash identity (identical state bodies such as `open → decided → open`
  produce `SelfParenting` or parent-DAG cycles) and conflicts with existing
  birth-event validation in `validate.rs` (`VersionEventIdMustDiffer`),
  `event.rs` (`Event::is_birth`), and `commit.rs` (`pick_head`). Using the
  reserved `supersedes` metadata ref list keeps `kinora` core untouched and
  makes state-record tips a plain reverse-edge lookup.
- **Typed values on disk**: Rejected because changing `BTreeMap<String, String>`
  on disk forces a format change and store migration for no storage benefit when
  types can be declared per key and parsed at index time.
- **Ad-hoc CSV/colon list syntax**: Rejected as the canonical format because it
  re-invents quoting and escaping rules that styx sequences already handle
  cleanly (legacy CSV values remain readable with a diagnostic).
- **Every metadata value as a styx expression**: Rejected because it double-encodes
  plain strings and is hostile to CLI `-m key=value` authoring.
- **Hash or timestamp tiebreaks on concurrent state records**: Rejected because
  hash tiebreaks silently hide conflicts and timestamp tiebreaks depend on
  wall-clock skew; contested state must surface as multiple unsuperseded
  records.
- **SurrealDB-on-moco via internal `Transactable` trait**: Rejected because
  SurrealDB's storage trait has no SemVer stability guarantee and its MVCC key
  layout fights moco's content-defined chunk sync.
- **Merged multi-store graph**: Rejected because merging heads and ids across
  independent stores blurs provenance, breaks per-store fingerprinting, and
  invents cross-store conflict semantics where per-store reporting with a thin
  federation layer is cleaner.

## Phased Delivery

1. **Phase 1 — Core + in-memory backend + `kudo-context` migration**:
   Create `edger-dev/kinora/crates/kinora-index` (public API free of `facet`
   types) with event-hash-keyed indexing, `birth`/`versions`/`version`/
   `id_prefix`/`contains_version` accessors, scoped predicates (`tip`/`birth`/
   `any`), `EdgeTarget` + `(source, edge_type)` walks, lazy/opt-in content-ref
   extraction, programmatic key-type declarations (`IndexOptions`), reserved
   `supersedes` bare metadata key, direct `Ledger` + `roots::*` loading (keeping
   root ownership, `fold_heads` disputes, and non-fatal `MissingVersions`
   diagnostics), and exact store fingerprinting (covering stream entries, legacy
   pointers, `.legacy` asides, `~<branch>` conflict copies, and incomplete-blob
   tracking). Migrate `kudo-context` off `View::load` (replacing its 43 per-call
   full rebuilds with a fingerprint-checked in-memory index, invalidating after
   `sync()` with `sync_state` released before locking the index; `kudo::seq`
   stays as a legacy field until it migrates onto `supersedes` /
   `latest_per_subject`). Benchmark end-to-end disk load (including staged-file
   reads) against a real, populated `kudo-context` store.
2. **Phase 2 — CLI integration**: Wire `kinora` CLI lookups onto the index
   (`resolve` by name, filtered `list`, `links` / `backlinks`, and `check` for
   `Unresolved` references, legacy CSV values, and parse diagnostics). Retire
   unused `merge_metadata` in `kinora/crates/kinora/src/value.rs`.
3. **Phase 3 — Schema kinos + metadata carry-forward**: Add the reserved
   `schema` kind and auto-provisioned `schemas` root (auto-routed by
   `kinora commit`, hidden in `kinora render` by `kind == "schema"` in
   `render.rs` and by root name in `build_owners_map`), two-pass schema loading
   via `kinora`'s root-entry reader, an explicit idempotent update helper
   (`store_if_changed`, comparing content hash + metadata against the sole head
   so startup schema checks never leak staged births), and parent metadata
   carry-forward (with multi-parent disagreement refusal and explicit unset) on
   `kinora store --parents`.
4. **Phase 4 — Incremental and persisted index (only when measured)**: Add
   per-root / in-process incremental rebuilds and fingerprint-keyed persistence
   under `~/.cache/kinora/<shorthash>-<name>/` once end-to-end disk measurements
   justify it (e.g. common CLI commands exceeding ~200 ms, or Kura at 100k+).
