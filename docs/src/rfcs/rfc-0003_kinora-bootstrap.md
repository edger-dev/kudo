# RFC-0003: Kinora Bootstrap

- **Status**: Accepted
- **Created**: 2026-04-10
- **Updated**: 2026-12-14
- **Project**: Kudo (edger-dev/kudo)
- **Components**: Kinora
- **Implementation**: [edger-dev/kinora](https://github.com/edger-dev/kinora) — bootstrap tracked in bean `kinora-w7w0`; decisions in `kinora-fhw1`; post-bootstrap architecture in `kinora-xi21`

## Summary

Kinora can be bootstrapped as files in a Git repository before any application code exists. Since Kinora's design positions files in Git as the source of truth — with all other representations (indices, rendered views, search) as derived tooling — there is nothing preventing the system from operating as a manually-managed file structure with minimal CLI tooling. This RFC describes the bootstrap approach: a content-addressed file store, an append-only ledger, and a small CLI that enforces the invariants.

Kinora lives as a `.kinora/` directory within the project repository. Its lifecycle states map directly to Git's own state machine, and a separate cache layer (outside the repo) provides cross-branch visibility through rendered output.

## Motivation

The Kudo project is generating design knowledge through exploratory discussions — conversations about data models, architectural boundaries, filtering strategies, and system principles. This knowledge needs to be captured in a way that:

- Preserves the append-only, versioned nature of evolving ideas (an early design note is not "wrong" when thinking evolves — it is a historical version)
- Supports composition (assembling related kinos into coherent topic views without folder hierarchies)
- Tests Kinora's own design principles before any Kinora application code is written
- Remains useful as plain files in Git even if tooling changes completely

The bootstrap approach treats the documentation process itself as a tracer bullet for Kinora's knowledge management design.

## Design

### Repository Layout

Kinora data lives inside the project repository as a `.kinora/` directory:

```
.kinora/
  store/
    ab/
      ab3f7c...  (content blob)
    d1/
      d1e92a...  (content blob)
  ledger
```

This eliminates the need for a separate repository. Each Git branch carries its own `.kinora/` state, and cross-branch visibility is handled by the CLI's rendering layer (see Rendering below).

### Kino Lifecycle

A kino's lifecycle maps directly to Git's state machine:

| Git state   | Kinora state   | What it means |
|-------------|----------------|---------------|
| untracked   | **sketch**     | Content exists as a file on disk, not yet processed by Kinora. The user is still writing. |
| staged      | **staged**     | `store` has hashed the content, placed it in the content store, and appended a ledger entry. The changes are in the working tree (and may be `git add`'d) but not yet git-committed. |
| committed   | **committed**  | Git-committed. The content hash, ledger entry, and provenance are immutable in history. |

By tying Kinora's states to Git's, there is no separate commit mechanism to learn or maintain. The `store` CLI command is the only Kinora-specific action; after that, normal `git add` and `git commit` complete the lifecycle.

**Draft is a separate dimension.** A committed kino can carry a `draft` flag in its ledger metadata, indicating the content is still evolving and not yet authoritative. Draft is orthogonal to lifecycle state — a kino can be committed (immutable in Git history) while still being a draft (not yet the final word on its topic). Superseding a draft means appending a new ledger entry for the next version.

### Content Store

All content is stored by hash. When a kino is created, its content is hashed, and the file is stored at a path derived from that hash.

The path structure uses the first two characters of the hash as a directory prefix (following Git's convention) to avoid filesystem performance issues with large flat directories.

Content files are pure content — no metadata, no frontmatter, no headers added by the system. The content you put in is exactly the content stored. This means the hash is deterministic and verifiable: anyone can hash the file and confirm it matches its path.

A human never directly creates or names a file in the content store. Content enters only through a tool that hashes and places it.

### Ledger

The ledger is an append-only file (or set of files) that records every meaningful event:

- A new kino version was created (name, hash, author, provenance, timestamp, draft flag)
- A kinograph was created or updated (name, list of kino references, author, timestamp)

The ledger is how you answer questions like "what is the latest version of the filtering-boundary kino?" or "who authored this content and where did it come from?" The content store alone cannot answer these questions — it only knows hashes and content.

The ledger is append-only: entries are never modified or deleted. To supersede a kino version, you append a new entry pointing to new content. The old entry and old content remain.

### Kinographs

A kinograph is a composition — a file that references specific content hashes to assemble a coherent view of a topic. A kinograph about "Moco Data Model" might reference the content hashes of kinos about content addressing, the reference layer, deduplication, and derived data.

Kinographs are themselves stored in the content store (they are content, after all) and tracked in the ledger. Updating a kinograph means creating a new version with updated references.

### Provenance

Every ledger entry includes provenance: who created this content and where it came from. For the bootstrap phase, provenance is simple text — "derived from Claude conversation on 2026-04-10" or "authored by YJ after prototype experiment." This tests Kinora's mandatory provenance principle with zero tooling complexity.

### Rendering

The `render` command scans all local branches and worktrees, reads each branch's `.kinora/` ledger and store, and produces a merged mdbook site. The output includes:

- A `SUMMARY.md` file assembling kinographs into a readable structure, organized by branch
- Rendered markdown pages with source path markers showing the original content-addressed file path and originating branch
- Kino versions from all branches, so the reader can see what's happening across parallel work streams

The rendered output lives outside the repository at `~/.cache/kinora/<project>/`, keeping it cleanly separated from source data. This cache is rebuilt on demand — run `render` and it regenerates everything from scratch. No watchers or incremental updates in the bootstrap phase.

This rendering cache is the prototype for Kinora's future persistent cache layer. The structure and content of the rendered output define what the cache will eventually maintain incrementally. By building it as a full rebuild first, the design of the cache emerges from actual usage rather than upfront speculation.

### Beans Sync

Actionable items identified in kinographs can be exported to beans task specs. A generator reads kinographs, identifies items tagged or structured as tasks, and produces a spec file that beans can consume. The kinograph remains the source of truth; the beans spec is a derived artifact, regenerated on demand.

This follows the same pattern as mdbook rendering: Kinora data is the source, everything else is a view.

## Minimal CLI

The bootstrap requires a small CLI that enforces content addressing and ledger invariants. Three commands are sufficient to start:

### `store`

Takes content (from stdin or a file path), hashes it, writes it to the content store at the hash-derived path, and appends a ledger entry with metadata (kino name, author, provenance, draft flag, timestamp). This is the single transition from sketch to staged — after this, normal Git workflow (`git add`, `git commit`) completes the lifecycle.

If the content already exists in the store (same hash), the store is not modified, but a new ledger entry is still appended (because a new version of a named kino might point to previously-existing content).

### `resolve`

Given a kino name, reads the ledger to find the latest entry for that name and returns the content from the store. Can also resolve a specific version (by timestamp or version number) rather than latest.

### `render`

Scans all local branches and worktrees, resolves all referenced hashes from each branch's `.kinora/`, and produces mdbook-compatible output at `~/.cache/kinora/<project>/` — SUMMARY.md and assembled markdown files with source markers and branch annotations.

## Bootstrap Sequence

1. Create the `.kinora/` directory in the kudo repository with the content store and ledger structure
2. Implement the minimal CLI (store, resolve, render)
3. Migrate the RFC documents into the content store as the first kinos
4. Create kinographs that compose these kinos into topic views
5. Set up mdbook rendering to `~/.cache/kinora/kudo/` as the first derived view
6. Use the system going forward for all Kudo design documentation

The RFCs themselves (including this one) become the first content managed by the system they describe.

## Design Principles

1. **Files in Git are the source of truth** — All other representations (rendered sites, search indices, task specs) are derived and regeneratable. If the tooling breaks, the data survives as plain files in Git.

2. **Content addressing is enforced, not conventional** — The CLI enforces that content enters the store by hash. This is not a convention that humans maintain — it is a mechanical invariant.

3. **Append-only by structure** — The ledger only grows. Kino versions are never overwritten. This property is enforced by the data layout, not by discipline.

4. **Provenance is mandatory** — Every ledger entry records who created the content and where it came from. There is no anonymous content.

5. **Rendering is always derived** — mdbook output, beans specs, and any future views are generated from the source data. They are never edited directly.

6. **Lifecycle mirrors Git** — Kinora does not invent its own commit mechanism. The kino lifecycle (sketch → staged → committed) maps directly to Git's state machine (untracked → staged → committed), and draft status is an orthogonal metadata dimension.

## Post-Bootstrap Evolution

The bootstrap design described above (per-lineage JSONL ledger, three-command CLI) is explicitly transitional. Once the bootstrap is solid and dogfooded, the architecture evolves along the lines captured in kinora bean [`kinora-xi21`](https://github.com/edger-dev/kinora). Core principles (files-in-git as truth, content addressing, append-only, mandatory provenance, derived rendering) carry through unchanged; the storage and history shape evolves.

### Four-concept model

- **Kino** — identity (birth hash) + content versions. Never carries bookkeeping metadata about where it "belongs."
- **Root** — a named, `root`-kinded kinograph whose lineage enumerates kinos under one GC/prune policy. May be Merkle-structured.
- **Assign** — an explicit hot-ledger operation placing a kino in a root, consumed by compaction.
- **Compaction** — promotes hot events into new root-kinograph versions and prunes aged events per root policy. Runs only on `main`.

> **Current state (Dec 2026):** The hot ledger is named `staged/` (not `hot/`), and compaction is now `kinora commit` — supplemented by `kinora clone` (hash-preserving rebuild that drops unreachable blobs and canonicalizes filenames) and `kinora repack` (`commit` + `clone` + atomic swap). `kinora commit` is **no longer main-only**: because roots are now append-only streams rather than overwritten pointer files, concurrent commits on branches or separate machines never conflict in git; readers fold multiple root heads on read (`fold_heads`), and the next commit folds them into a multi-parent root version. Before pruning consumed staged events, `commit` archives them into per-root `commit-archive` kinos in an auto-provisioned `commits` root.

### File layout (evolved)

```
.kinora/
  config.styx                     # named roots + policies
  hot/<ab>/<event-hash>.jsonl     # one event per file; immutable; merge-safe
  store/<ab>/<hash>.<ext>         # global content-addressed blobs
  roots/<name>                    # pointer to current head of each root's lineage
```

The per-lineage `ledger/<shorthash>.jsonl` form from the bootstrap is replaced by `hot/<ab>/<event-hash>.jsonl` — one event per file. Merges of branches become set-union of files (zero JSONL conflicts by construction; no branch-name coupling). The "cold" half of the ledger is not a new file format — it is the chain of root-kinograph versions themselves, which is self-hosted in kinora's own data model.

> **Current state (Dec 2026):** The on-disk layout as built is:
>
> ```
> .kinora/
>   config.styx                                # repo-url + named roots and policies
>   staged/<ab>/<event-hash>.jsonl             # one canonical JSON line per file (no trailing newline); put-once via moco-place
>   store/<ab>/<hash>.<ext>                    # content-addressed blobs (kind-derived ext; extensionless for binary; reads extension-agnostic)
>   roots/<name>/<ts>-<hash>.styxl             # append-only moco stream of root-kinograph versions
> ```
>
> Legacy `roots/<name>` pointer files (including interrupted-migration aside copies and git conflict copies) are still read and migrated into the stream on the next `kinora commit`. Legacy `ledger/` code has been removed.

### Key shifts from bootstrap

1. **History is self-hosted.** Canonical history = chain of root-kinograph snapshots. Each version references its parent(s) and enumerates its kinos. Structurally parallels git: root kinograph ≈ commit, kino blob ≈ blob, sub-kinograph ≈ tree.

2. **Only `main` compacts.** Branches accumulate hot events as speculative proposals; only commits on `main` promote them into root-kinograph snapshots. Compaction aligns with git commit discipline. *(Superseded, Dec 2026: `kinora commit` is no longer main-only. Because root versions are now append-only stream entries under `.kinora/roots/<name>/<ts>-<hash>.styxl`, concurrent commits on branches or machines leave multiple heads without file conflicts; readers fold them via `fold_heads` and the next commit merges them.)*

3. **Multiple named roots with per-root policy.** Heterogeneous data (RFCs, discussions, inbox) gets per-root GC. `inbox` is the default for unassigned kinos, with an aggressive default policy to nudge triage discipline. Each root has its own lineage and its own versioning. *(Current state, Dec 2026: both `inbox` — default `30d` — and `commits` — default `never`, holding `commit-archive` kinos — are auto-provisioned on config load.)*

4. **Metadata ownership is structural.** A kino's "metadata home" is its leaf position in its owning root's Merkle tree (inlined entry with name, title, etc.). Kinographs outside any root tree (user-composed views) carry pure `{id, version}` pointers. Composition is preserved — a kino can appear in many kinographs; only ownership is exclusive. *(Current state, Dec 2026: root kinographs are currently flat `styxl` documents — a header line `{kind root, id, parents, ts, author, provenance}` followed by `{id, version, kind, metadata, note, pin, head_ts, parents}` entry lines. Decided in kinora's own specs but not yet built: root versions and large kinographs will store their entries in moco's content-defined sorted map keyed by kino id (`root-entries-live-in-mocos-tree`), and dynamic collections will store a styx metadata predicate (`a-dynamic-collection-stores-a-predicate`).)*

5. **Kinos never declare root membership.** Identity is the sole stable property of a kino. Relationship flows owner→owned: roots claim kinos, not the other way around. Moving between roots is a pure root-level operation, never a kino-level rewrite.

6. **`root` is a reserved kind.** Joins `markdown`, `text`, `binary`, `kinograph` as a core kind; enables type-level invariant enforcement. *(Current state, Dec 2026: `commit-archive` is also a reserved core kind.)*

### Post-bootstrap principles

These emerge alongside the bootstrap principles and apply to the evolved architecture:

7. **Self-hosting** — kinora's own history is expressed in kinora's data model. No parallel "ledger format" to maintain; the snapshot chain is itself a chain of kinographs.

8. **Ownership flows owner → owned** — roots claim kinos; kinos do not declare roots. This keeps identity pure and makes reassignment a root-level operation rather than a kino rewrite.

9. **Composition is exclusive in ownership, open in reference** — a kino has exactly one metadata home (its root's tree), but can be referenced from any number of kinographs. This preserves the "composition over folders" principle while giving metadata a canonical source.

10. **Canonical history is a social convention on main** — like git, there is no protocol-level consensus; the sequence of root-kinograph versions reachable from `main` is the "canonical chain." Branches are proposals until merged. *(Note, Dec 2026: committing is no longer restricted to `main` thanks to append-only root streams, though `main` remains the git integration branch.)*

### Phased delivery

1. Hot ledger: one-file-per-event (prerequisite; independent of root model)
2. `root` kind + single flat root + `kinora compact`
3. Multiple named roots + `assign` event + per-root GC
4. Merkle sub-kinographs inside roots

> **Current state (Dec 2026):** Phases 1–3 have landed as `.kinora/staged/`, `kinora commit`/`clone`/`repack`, multiple named roots with `assign`, per-root GC, and append-only root streams. Phase 4 is now decided as moco's content-defined sorted map (`root-entries-live-in-mocos-tree`), not yet implemented.

### What the bootstrap RFC still defines

The bootstrap design (per-lineage ledger, content-addressed store, three-command CLI) remains a valid starting point — it ships first and gets dogfooded. The evolution above describes where the architecture goes *after* bootstrap proves the core model. The `Resolved Decisions` section below records what was decided at the time of the bootstrap; several items (ledger file layout, conflict handling) are superseded by the post-bootstrap evolution but remain in effect until the corresponding phase lands.

## Resolved Decisions

The open questions raised during drafting were resolved through a collaborative brainstorming session. Each decision is recorded below in summary; the full rationale lives in the kinora repo as bean [`kinora-fhw1`](https://github.com/edger-dev/kinora).

### Hash algorithm

**BLAKE3**, plain hash mode (unkeyed), 32-byte output encoded as 64-char lowercase hex. Content store path shards by first 2 hex chars: `.kinora/store/aa/aabb…`.

*Why:* Stable public spec, first-class Rust support, WASM/no-std friendly, optimized for tree hashing. Since Kinora ships its own CLI, `sha256sum` ubiquity is less critical.

### Ledger format

**JSONL** on disk — one JSON event per line, append-only. **facet** (not serde) for internal serialization.

File layout is a directory of per-lineage files under `.kinora/ledger/`, with content-addressed filenames (`<shorthash>.jsonl` = first 8 hex of BLAKE3 of that lineage's first event). No privileged trunk. First `store` on a new git branch mints a new lineage file; `.kinora/HEAD` tracks the current lineage.

*Why:* Line-oriented format fits append-only and is universally recoverable. Per-lineage files make git merges structurally conflict-free (all merges are additive file changes). Content-addressed filenames match Kinora's ethos and avoid branch-name coupling.

> **Current state (Dec 2026):** Superseded by one-file-per-event staging under `.kinora/staged/<ab>/<event-hash>.jsonl` (one canonical JSON line per file, no trailing newline, written via `moco-place`). Per-lineage `.kinora/ledger/` files and `.kinora/HEAD` have been retired.

### Kinograph format and kino model

A kino is a triple: **identity** (immutable BLAKE3 of first content version), **version** (content hash), **metadata** (latest-wins per field). Name is metadata, not identity — no uniqueness enforcement.

The version DAG uses `parents[]` that may cross identities, unifying linear history, forks, detach (new id with cross-identity parent), and combine (new id with multiple cross-identity parents) without new event kinds.

Kinographs are styx documents with an `entries[]` list; each entry is `{id, name?, pin?, note?}` — id authoritative, name a non-authoritative hint, pin optionally freezes to a specific version.

A namespace convention applies to metadata keys, ledger event `kind`, and kinograph entry kinds: bare names are Kinora-reserved; extensions use `prefix::name` (e.g. `kudo::diagram`). Writes are strict (reject unknown bare names); reads are permissive (preserve unknown namespaced names).

> **Current state (Dec 2026):**
> - **Metadata (open question for the index design):** The original decision above specified latest-wins per-field metadata. In the code today, each version event carries its own full `metadata` map (`BTreeMap<String, String>`) and nothing is inherited or merged across ancestor versions — re-versioning requires re-passing `--name` and any `-m` fields. Whether metadata should stay per-version or adopt field-level inheritance/merging is **not settled here**; it is an open question for the upcoming index design.
> - **Kinograph and root formats:** Composition kinographs now serialize as `styxl` (one `{id, name, pin, note}` entry per line; the legacy `entries (…)` wrapper still parses and `kinora reformat` migrates it). Root kinographs are `styxl` with a header line `{kind root, id, parents, ts, author, provenance}` and entry lines `{id, version, kind, metadata, note, pin, head_ts, parents}`.
> - **Decided specs not yet implemented:** `root-entries-live-in-mocos-tree` puts root entries (and large kinographs) into moco's content-defined sorted map; `a-dynamic-collection-stores-a-predicate` allows a kinograph to store a styx metadata predicate (`eq`, `range`, `prefix`, `has`, combined with `and`, `or`, `not`) instead of or beside listed entries.

### Conflict handling

Ledger file merges are structurally conflict-free by construction (per-lineage files). Version DAG forks are detected at `resolve` time: branch-aware resolution picks the head whose lineage descends from HEAD; otherwise the tool refuses and reports both heads with reconcile options.

Reconciliation is just a regular version event with multiple `parents[]` — no new `kind`. Metadata merges per-field with timestamp-latest wins; events carry only changed fields; `null` removes a field. Timestamps are RFC3339 UTC; no clock-skew handling in MVP.

Out of scope for MVP: CRDT-style per-element merging, logical clocks, interactive reconcile UX.

> **Current state (Dec 2026):**
> - Both staged events (`.kinora/staged/<ab>/<event-hash>.jsonl`) and root versions (`.kinora/roots/<name>/<ts>-<hash>.styxl`) are conflict-free by construction.
> - `.kinora/HEAD` and branch-aware tiebreaking were retired with per-lineage ledgers: kino forks always surface as `MultipleHeads` at resolve time.
> - Multi-head roots (from concurrent commits) are folded on read (`fold_heads`) against their common base version from the content store (refusing if intermediate history is missing), and merged into a multi-parent root version on the next `kinora commit`.
> - Per-field timestamp-latest metadata merging and `null` field removal were never implemented (each version carries its own full metadata map; see open question above).

### CLI packaging

Two-crate workspace: `kinora` (library — store, ledger, kinograph, resolve, render logic) and `kinora-cli` (thin binary wrapper; binary named `kinora` via `[[bin]] name`).

*Why:* Clean library boundary from day one; CLI-only dependencies don't pollute library consumers. Finer-grained splits remain possible later as mechanical, non-breaking refactors.

> **Current state (Dec 2026):** The `edger-dev/kinora` workspace now also includes `kinora-remote` (S3 mirror), `stencil`, and `stencil-cli`, and `kinora` depends on `moco-place` for put-once storage and streams.

### Link format

Two link venues by authoring intent:

- **In-content (strong) links** are part of the content hash and parsed by the kind-specific renderer. Kinograph `entries[]` for composition; markdown uses native reference-link syntax with `kino://<id>/` URLs — no Kinora-specific syntax invented.
- **In-metadata (weak) links** live at `metadata.links: [{type, id, name?, pin?, note?}]`; queryable and backlinkable.

The ledger event `kind` names the content type directly. Bare kinds are Kinora core (`markdown`, `text`, `binary`, `kinograph`); extensions are namespaced (`kudo::diagram`, `user::sketch`). MVP implements renderers for `markdown` and `kinograph`; `text`/`binary` are storeable but opaque. *(Current state, Dec 2026: reserved bare kinds also include `root` and `commit-archive`.)*

Backlinks are derived (ledger scan + content parse), indexed in the cache layer post-bootstrap. *(Intent retained as of Dec 2026; will be revisited in the upcoming index RFC.)*

### Cache path convention

`~/.cache/kinora/<shorthash>-<name>/` where `shorthash` = first 8 hex of `BLAKE3(normalized-repo-url)` and `name` = last path segment of the normalized URL, sanitized to `[a-z0-9_-]`.

The project's `.kinora/config.styx` has a single required field: `repo-url`. URL normalization strips scheme, user-info, `.git`, and trailing slash; converts SSH `:` to `/`; lowercases host (path preserved). `kinora init` auto-fills `repo-url` from `git remote get-url origin` when available. *(Current state, Dec 2026: `config.styx` also holds the optional `roots { ... }` policy block, with `inbox` and `commits` auto-provisioned.)*

*Why:* Repo URL is the canonical project identity — multiple clones share cache, different projects with the same basename don't collide. Nix-style `<hash>-<name>` gives a readable-but-unambiguous path.
