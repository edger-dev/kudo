# RFC-0008: Hub, Moco & Deterministic Fleet Management

- **Status**: Draft
- **Created**: 2026-12-23
- **Project**: Kudo (edger-dev/kudo)
- **Components**: Hub, Moco, Tsui, Kudo

## Summary

Routine fleet operations — reporting OS/home-manager generations and Git
revisions across hosts and Incus containers, syncing `main`-only repositories,
and applying guarded system updates — are deterministic tasks that belong in
composable Rust `moco` cells rather than ad hoc agentic workflows requiring
elevated diagnostic grants.

This RFC fixes the cross-repo architecture spanning `hub`, `moco`, `tsui`, and
`kudo` while extending RFC-0002 (`Moco / Tsui / App Boundary`) and RFC-0006
(`Component Boundaries and Cross-Repo Intent`):

1. **Strict one-way layering (`hub` ← `moco` ← `tsui`, and `hub` ← `moco` ← `kudo`)**
   with orthogonal transport (`hub`) and engine (`moco-core` + cells) layers,
   joined by a thin `moco-hub` connector adapter and `moco-node` composition
   root in `edger/moco`. `kudo-node` embeds `moco-hub` and the same fleet cells
   on dev/agent hosts so every machine runs one daemon and one `node_id`.
2. **Hybrid host/container boundary** — hosts own their local Incus layer
   (inventory, lifecycle, pre-update snapshots, and inspecting/updating
   lightweight service containers without running a daemon inside them), while
   dev/agent containers already running a node daemon self-report and are
   correlated client-side.
3. **Offline/last-seen state via MQTT-style opaque `retain: true` on `hub`** —
   preserving `the-hub-carries-events-it-never-reads` with zero aggregator
   daemon or UI-side persistence, plus optional passive retained-store mirrors
   on always-on hosts.
4. **Capability-split cells (`moco-repo`, `moco-nix`, `moco-incus`)** executing
   fast read-only queries in-cell and delegating long-running mutations to
   `moco-job`, presented through a standalone `hub-console` built as `tsui`'s
   v0 web backend in `edger/tsui`.
5. **Two-tier remote update safety** — starting with Tier 1 (clean fast-forward
   repo guard, explicit SHA pinning, `build` before `switch`, service-level
   proxy env, Incus pre-update snapshots, manual canary / per-node auto-update
   toggles), followed by Tier 2 dead-man's-switch rollback before enabling
   unattended or critical remote host switches.

## Motivation

Managing a personal fleet of Linux servers, macOS workstations, and Incus
containers through agents works, but exposes four structural frictions:

1. **Deterministic work masquerading as agentic work.** Checking flake
   revisions, NixOS / `nix-darwin` / `home-manager` generations, container
   versions, or triggering a guarded rebuild should not require spinning up an
   agent session or granting temporary diagnostic privileges.
2. **No fleet-wide visibility for online and sleeping machines.** Workstations
   sleep and remote hosts reboot; a fleet view needs both live status and the
   last-seen snapshot of offline nodes without introducing custom polling or
   stateful domain logic into `hub`.
3. **Release coupling to `kudo`.** Minimal servers, the hub host itself, and
   utility machines do not need agentic `kudo` capabilities and should not depend
   on `kudo`'s release cadence or dependency graph.
4. **Safe remote updates without a heavy CI/CD system.** Pulling `main`
   uncritically can knock a remote host — or the hub host itself — offline.
   Fleet updates need simple, deterministic safety rails starting with manual
   triggers and explicit revision pins.

## Design

### Layering and Composition Roots (RFC-0002 & RFC-0006)

```text
edger/hub (transport — opaque bytes, presence, MQTT-style retain:true pub/sub)
   ├── hub-protocol
   ├── hub (stores topic → latest opaque bytes+ts when retain=true)
   └── node (client SDK)
         ▲
         │
edger/moco (engines + hub adapter + minimal infra composition root)
   ├── moco-core (Cell/Func + Facet/Styx schemas)
   ├── cells: moco-job, moco-repo, moco-nix, moco-incus
   ├── moco-hub (mounts Cells as hub connectors + retained state publisher)
   └── moco-node (thin infra daemon for non-kudo hosts)
         ▲                              ▲
         │                              │
edger/tsui (environment + app)       edger/kudo (agentic faces + composition root)
   ├── tsui-core + v0 web backend       └── kudo-node (embeds moco-hub + fleet cells)
   └── hub-console (thin fleet app)
```

This preserves every invariant from RFC-0006:

- **`hub` and `moco-core`/cells remain strictly orthogonal.** Neither depends on
  the other. Cells stay transport- and UI-agnostic (`moco-core` and cell crates
  have zero `hub` dependency), so they run equally well in-process in a local
  CLI, tests, or a local `tsui` app.
- **`moco-hub` is the thin transport adapter** living in `edger/moco` (alongside
  `moco-styx` and `moco-tty`). It depends only on `hub`'s published client/protocol
  surface (`hub-protocol` / `node` SDK), never `hub` server internals. It mounts
  any `Cell` as a `hub` connector via the established engine-owned byte-dispatch
  pattern (`job-connector-is-engine-owned-byte-dispatch`) and runs an optional
  status publisher loop calling `status()` and publishing serialized bytes to
  `fleet.<node_id>.<cell>` with `retain: true`.
- **Two composition roots, one daemon per host.**
  - `moco-node` (in `edger/moco`, a leaf binary nothing depends on) runs on
    infra-only hosts (minimal servers, the hub host itself) with zero `kudo`
    dependency.
  - `kudo-node` (in `edger/kudo`) embeds `moco-hub` and the same fleet cell
    crates on dev/agent hosts, honoring RFC-0006's rule to host new capabilities
    on the daemon that already exists so each host keeps one daemon and one
    `node_id`.
- **Standalone `hub-console` in `edger/tsui`.** Rather than expanding
  `kudo-console` or building a throwaway web frontend, `hub-console` is built
  directly as `tsui`'s v0 web backend inside `edger/tsui`. The entire infra
  stack (`hub` + `moco-node` + `hub-console`) has zero dependency on `kudo`, and
  the repo dependency graph stays strictly acyclic (`hub` ← `moco` ← `tsui`).

### Host vs. Container Boundary (Hybrid Model)

Containers fall into two operational classes that do not want the same daemon
footprint:

- **Lightweight service containers** (proxies, search, single-service
  appliances): **no node daemon inside.** The parent host's `moco-incus` cell
  reports their lifecycle state, IPs, snapshots, and (for NixOS containers)
  host-probed generation info, and performs snapshot-guarded updates from the
  host side. This works even when a container is stopped, wedged, or
  network-isolated, and requires no hub credentials inside tiny containers.
- **Dev/agent containers** that already run `kudo-node`: connect directly to
  `hub` and report their own repos and OS/home-manager state via the normal
  cells. The parent host's `moco-incus` entry records `self_node_id` (and the
  container node carries a `host` tag), allowing `hub-console` to correlate the
  host-level Incus entry (lifecycle, snapshots) with the container's live node
  state client-side.

### Offline & Last-Seen State: Opaque Retained Events in `hub`

To display sleeping workstations or rebooting servers without breaking
`the-hub-carries-events-it-never-reads` or running a separate fleet aggregator
daemon:

- **`hub-protocol`:** add an opt-in `retain: bool` (default `false`) flag on
  event publish, and deliver `retained: bool` + `ts` metadata on received events.
- **MQTT-style semantics in `hub`:**
  - `retain: true` with non-empty payload → store
    `(topic → latest opaque Vec<u8> + ts + publisher_node)` and fan out to live
    subscribers as usual.
  - `retain: true` with empty payload → delete the retained entry for that
    topic (clean removal for decommissioned nodes or containers).
  - New `Subscribe(prefix)` → immediately replay all matching retained entries,
    then stream live events.
- **Persistence:** `hub` persists the retained map to a small local store on
  disk so sleeping nodes survive `hub` restarts. `hub` still never decodes or
  validates payload bytes.
- **Passive mirrors (nice-to-have):** because `hub` already fans out retained
  events to subscribers, any always-on machine can run a tiny passive subscriber
  mirroring `fleet.*` (or `*`) to its own local snapshot file — keeping backup
  copies of last-seen state across always-on hosts with zero protocol additions.

### Capability Cells and `moco-job` Execution

Every cell keeps a strict data-first contract so `tsui` can consume it without
rewrites: typed `Facet`/`Styx` schemas, an explicit read vs. mutating-action
distinction, structured data (never pre-formatted UI strings), and retained
state snapshots published on connect, post-mutation, and periodic heartbeat.

Fast read-only queries execute directly in-cell. Long-running or risky mutations
execute through the existing `moco-job` cell (`cells/moco-job`), reusing live
log streaming, durable log history, single-flight locking, cancellation, and
audit.

Cells are split by host capability so each host enables only what applies to it
(e.g. macOS enables `moco-repo` + `moco-nix` without `moco-incus`; minimal Linux
servers enable `moco-repo` + `moco-nix`; Incus hosts add `moco-incus`):

1. **`moco-repo`** (retained topic: `fleet.<node>.repo`)
   - Manages tracked `main`-only repositories (including the host's `.flakes`
     checkout and personal/desktop repos, so `moco-nix` does not duplicate Git
     inspection). Dev repos frequently on feature branches or dirty trees are
     excluded in v1.
   - `status()` *(read)* → `Vec<RepoStatus>`: `name`, `path`, `branch`,
     `head_sha`, `head_subject`, `head_ts`, `dirty`, `ahead`, `behind`,
     `auto_sync`, `last_error`.
   - `fetch(name?)` *(read/refresh)* → `git fetch` (honoring service-unit proxy
     env) and republish retained status.
   - `sync(name, target_sha?)` *(mutate → `moco-job`)* → refuse unless on
     configured branch (`main`), clean working tree, and fast-forwardable
     (`--ff-only` to `target_sha` or `origin/main`). Never creates merge commits
     or hard-resets.

2. **`moco-nix`** (retained topic: `fleet.<node>.nix`)
   - Covers NixOS, `nix-darwin`, and `home-manager` (including macOS hosts
     running both `nix-darwin` and `home-manager`).
   - `status()` *(read)* → `NixStatus`: `platform`
     (`NixOS | Darwin | StandaloneHM`), `system: Option<GenInfo>` (`generation`,
     `version/label`, `store_path`, `activated_at`, `rev?`),
     `home_manager: Option<GenInfo>`, `auto_update`, `active_job_id`.
   - `update(target_sha?, scope: System | HomeManager | Both, dry_build_only: bool)`
     *(mutate → `moco-job`)*:
     1. Verify flake repo is clean and at `target_sha` (fast-forward guard).
     2. Run `build` first (`nixos-rebuild build` / `darwin-rebuild build` /
        `home-manager build`). Stop cleanly if `dry_build_only` or build fails,
        leaving the live system untouched.
     3. Activate (`switch`), then republish retained status.

3. **`moco-incus`** (retained topic: `fleet.<node>.incus`)
   - Host-side container visibility, snapshots, and service-container updates.
   - `status()` *(read)* → `Vec<ContainerStatus>`: `name`, `state`
     (`Running | Stopped | Frozen`), `ips`, `kind` (`NixOS | OCI | Other`),
     `self_node_id: Option<String>`, `nixos_gen: Option<GenInfo>`, `snapshots`.
   - `snapshot(name, label)` / `restore(name, snapshot)` *(mutate → `moco-job`)*.
   - `update(name, target_sha?)` *(mutate → `moco-job`)*: create
     `pre-update-<ts>` snapshot → run container rebuild → basic health check →
     auto-restore snapshot on failure → republish status.

### Safe Remote Update Rollout (Tier 1 → Tier 2)

- **Tier 1 (v1):**
  - Clean-tree + `--ff-only` repo guard (`moco-repo`).
  - Explicit target SHA pinning when triggering updates from `hub-console`/CLI
    so remote hosts update to a revision already verified on a canary host.
  - Always `build` before `switch`.
  - Explicit optional proxy environment variables in the `moco-node` service
    unit configuration (since systemd units do not inherit interactive shell
    proxy settings needed by `git fetch` on proxy-constrained hosts).
  - Incus pre-update snapshot + automatic restore on failure for containers.
  - Per-node and per-cell `auto_sync` / `auto_update` toggles, kept manual-only
    on critical remote servers and the hub host itself.
- **Tier 2 (follow-up, required before unattended or critical remote host switches):**
  - Dead-man's-switch rollback modeled on `deploy-rs` magic rollback:
    1. `build` new system closure and record `/run/current-system`.
    2. Arm a transient rollback timer (`systemd-run --on-active=120s
       <prev>/bin/switch-to-configuration switch`) **outside** `moco-node`'s
       cgroup so it survives daemon restarts or crashes.
    3. Activate with `switch-to-configuration test` (leaving bootloader
       untouched).
    4. Require confirmation: for normal nodes, `moco-node` reconnects to `hub`
       and receives ack; for the **hub host itself**, require an explicit
       `confirm(token)` RPC from the external caller/console proving external
       reachability and TLS remain intact.
    5. On confirm → cancel rollback timer and run `switch-to-configuration boot`.
       On timeout → timer reverts to the previous generation automatically.

### `hub-console` (`edger/tsui` v0 Web Backend)

- **v0 (read-only):** connects to `hub` as a client, subscribes to `fleet.*` +
  presence, joins `repo`, `nix`, and `incus` retained snapshots per host
  (nesting container nodes under their parent host via `self_node_id`), and
  renders a live + offline (`last seen`) Fleet Overview.
- **v0.1 (actions):** exposes `Fetch`, `Dry Build`, `Update to SHA`, `Snapshot`,
  and auto-update toggles backed by `moco` `Func` calls over `hub`, plus a live
  `moco-job` log stream drawer.

## Implementation Plan (Vertical Slices)

1. **Slice 0 (`edger/hub`):** Opaque `retain: true` pub/sub, local persistence,
   empty-payload delete, and optional passive mirror subscriber.
2. **Slice 1 (`edger/moco`, read-only):** `moco-hub` adapter + retained status
   publisher, `moco-node` binary, and read-only `status()` for `moco-repo`,
   `moco-nix`, and `moco-incus`.
3. **Slice 2 (`edger/tsui`, read-only `hub-console`):** `tsui` v0 web backend
   rendering live + offline Fleet Overview from retained `fleet.*` events.
4. **Slice 3 (`edger/moco` + `edger/tsui`, Tier 1 mutations):** Wire `moco-job`
   for `sync`, `update`, and Incus snapshot-update, plus live job log streaming
   in `hub-console`.
5. **Slice 4 (`edger/kudo` + packaging + Tier 2):** Embed `moco-hub` + fleet
   cells into `kudo-node`, deploy `moco-node` to infra-only hosts, and add Tier
   2 dead-man's-switch rollback to `moco-nix`.

## Open Questions & Contracts to Carve

- **Generation & container inspection details:** verify exact commands/paths for
  reading NixOS, `nix-darwin`, and `home-manager` generations and rebuilding
  Incus service containers before carving Slice 1 specs.
- **`hub-console` deployment & auth:** confirm reverse-proxy/auth configuration
  on the hub host versus local client mode.
- **Spec carving (per RFC-0006):** once implementation begins, carve atomic spec
  kinos into the owning ledgers:
  - `edger/hub`: opaque retained events (`retain: true`, empty-payload delete,
    replay-on-subscribe, local persistence).
  - `edger/moco`: `moco-hub` adapter contract, `moco-node` composition root,
    and per-cell contracts (`moco-repo`, `moco-nix`, `moco-incus`, Tier 2
    rollback).
  - `edger/tsui`: v0 web backend + `hub-console` client-side container join.
  - `edger/kudo`: embedding `moco-hub` + fleet cells in `kudo-node`.
