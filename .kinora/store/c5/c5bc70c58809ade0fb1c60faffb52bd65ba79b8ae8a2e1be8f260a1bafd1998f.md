# Task: Slice 4B — kudo-node embeds moco-hub and fleet cells

- **Specs**: kino://c0b74907959024be10a3eece9d08ceaf903cd55e1b2d1524f6d0d2b8b19abc2b
- **Plan**: kino://hub-fleet-slice-4-kudo-plan

## Goal
Let a dev/agent host run a single `kudo-node` daemon (one `node_id`, one `Arc<JobRegistry>`) that also serves the RFC-0008 fleet cells (`repo-0`, `nix-0`, optional `incus-0`) and publishes retained `fleet.<node>.<cell>` snapshots, opt-in via `KUDO_FLEET_CONFIG` or `KUDO_FLEET_ENABLED=1`. When neither is set, behaviour is unchanged.

## Done when
- [ ] `hub` deps at `786b9ed` and all `moco` deps at `ee9c073`; `Cargo.lock` has no `rc.7` of `vox`/`phon`/`facet`; `cargo check --workspace` clean.
- [ ] `kudo_node::fleet::FleetConfig::from_env()` returns `Ok(None)` when neither fleet env var is set; parses `KUDO_FLEET_CONFIG` Styx (repos, nix, incus, `status_interval_secs`, `proxy_env`) and `KUDO_FLEET_ENABLED=1` (Nix auto-detect, no repos/incus); rejects invalid Styx and zero interval.
- [ ] `kudo_node::fleet::mount_fleet` mounts `repo-0`/`nix-0`/`incus-0` into `Connectors` and registers them with `FleetStatusPublisher`, all sharing the caller's `Arc<JobRegistry>`.
- [ ] `main.rs` includes the mounted fleet descriptors in `NodeConfig.connectors` and, when mounted, drives the existing backoff/dial loop with `node::serve_and_register_with` + `moco_hub::run_connected_session`; the non-fleet path is unchanged.
- [ ] Integration test on a real `hub::ServedHub`: topology lists ONE node with `jobs-0`, `repo-0`, `nix-0`; late subscriber to `fleet.` gets retained `fleet.<node>.repo` and `fleet.<node>.nix`; `repo-0` `sync` runs a real `moco-job` on the shared `jobs-0` (tail-able via `jobs-0` `tail`) and republishes the new HEAD SHA.
- [ ] `cargo test -p kudo-node`, `cargo clippy -p kudo-node --all-targets -- -D warnings`, `cargo check --workspace`, `cargo fmt --all -- --check` all green.
