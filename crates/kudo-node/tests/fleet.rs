#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `kudo-node` embeds `moco-hub` and the fleet cells: one node, one `node_id`,
//! one `Arc<JobRegistry>`.
//!
//! Every layer is the real one — a real `ServedHub`, a real `node::Connector`
//! dispatch, a real `moco-job` registry running a real `git merge --ff-only`,
//! and the real retained publisher over the node's own connection.
//!
//! implements: kudo-node-embeds-fleet-cells
//! task: hub-fleet-slice-4-kudo

use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use hub::{HubListener, ServedHub};
use hub_protocol::identity::{LinkLabel, NodeId};
use hub_protocol::service::ConsumerApiClient;
use hub_protocol::{HubEvent, LinkSelector, RoutedCall};
use moco_hub::fleet_topic;
use node::Connectors;

use kudo_node::JobConnector;
use kudo_node::fleet::{FleetConfig, mount_fleet};

fn run_git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A temp bare remote + a local checkout on `main` with one commit.
fn init_repo(dir: &Path) -> (PathBuf, PathBuf) {
    let bare = dir.join("remote.git");
    let local = dir.join("fleet-repo");
    std::fs::create_dir(&bare).expect("mkdir bare");
    run_git(&bare, &["init", "--bare", "--initial-branch=main"]);
    run_git(
        dir,
        &[
            "clone",
            bare.to_str().expect("utf8"),
            local.to_str().expect("utf8"),
        ],
    );
    run_git(&local, &["checkout", "-B", "main"]);
    std::fs::write(local.join("README.md"), "fleet\n").expect("write readme");
    run_git(&local, &["add", "README.md"]);
    run_git(&local, &["commit", "-m", "init repo"]);
    run_git(&local, &["push", "-u", "origin", "main"]);
    (bare, local)
}

/// A NixOS-looking profile symlink tree (no real nix required — only `readlink`).
fn init_nix_tree(dir: &Path) -> (PathBuf, PathBuf) {
    let store_path =
        "/nix/store/wygfia4srpscy67q3ih1dn5n1b4gbqwl-nixos-system-yolo-lxc-27.05.20261209.a349d4b";
    let current_system = dir.join("current-system");
    symlink(store_path, &current_system).expect("symlink current-system");
    let profiles = dir.join("nix-profiles");
    std::fs::create_dir(&profiles).expect("mkdir profiles");
    symlink(store_path, profiles.join("system-36-link")).expect("symlink gen 36");
    (current_system, profiles)
}

fn fleet_config(local_repo: &Path, current_system: &Path, profiles: &Path) -> FleetConfig {
    let styx = format!(
        r#"
repos (
  {{ name "fleet-repo", path "{}", branch "main", auto_sync true }}
)
nix {{
  enabled true
  platform "nixos"
  current_system "{}"
  system_profiles_dir "{}"
  auto_update false
}}
status_interval_secs 60
"#,
        local_repo.display(),
        current_system.display(),
        profiles.display(),
    );
    FleetConfig::from_styx(&styx).expect("parse fleet config")
}

async fn consumer_for(addr: &str) -> ConsumerApiClient {
    let socket = tokio::net::TcpStream::connect(addr).await.expect("connect");
    vox::initiator_on(vox::transport::tcp::StreamLink::tcp(socket))
        .establish_connection()
        .await
        .expect("establish")
        .open_lane()
        .await
        .expect("open lane")
}

fn owned(got: vox::SelfRef<HubEvent>) -> HubEvent {
    let mut out = None;
    let _ = got.map(|e| out = Some(e));
    out.expect("event")
}

async fn recv_event(rx: &mut vox::Rx<HubEvent>) -> HubEvent {
    owned(
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("event arrived in time")
            .expect("vox rx ok")
            .expect("stream still open"),
    )
}

/// One `kudo-node` serves `jobs-0` **and** the embedded fleet cells under one
/// node id, sharing one `JobRegistry`; a late subscriber replays both retained
/// snapshots; and `repo-0` `sync` runs a real `moco-job` visible on `jobs-0`
/// and republishes the new HEAD.
#[tokio::test(flavor = "multi_thread")]
async fn kudo_node_serves_fleet_cells_and_jobs_on_one_node_and_one_registry() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let (bare, local) = init_repo(dir.path());
    let (current_system, profiles) = init_nix_tree(dir.path());
    let config = fleet_config(&local, &current_system, &profiles);

    // The hub: real, in-process, TCP.
    let hub_state: ServedHub = ServedHub::new();
    let listener = HubListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().to_string();
    let hub_task = tokio::spawn({
        let hub_state = hub_state.clone();
        async move { listener.serve(hub_state).await }
    });

    // The node: kudo-node's own registry + `jobs-0`, plus the mounted fleet.
    let node_id = "alpha";
    let policy = moco_job::NodePolicy::new(
        moco_job::RuleSet::from_seed(moco_job::SeedConfig::default()),
        dir.path(),
    );
    let registry =
        Arc::new(kudo_node::open_registry(policy, dir.path(), node_id).expect("registry"));
    let mut connectors = Connectors::new();
    connectors.register(Box::new(JobConnector::new("jobs-0", registry.clone())));
    let mut mounted =
        mount_fleet(&config, node_id, registry.clone(), &mut connectors).expect("mount fleet");
    let descriptors = connectors.descriptors();
    let connectors = Arc::new(connectors);

    let node_cfg = node::NodeConfig::new(
        NodeId(node_id.to_string()),
        LinkLabel::stable(),
        Some(node::HubEndpoint(format!("tcp://{addr}"))),
        descriptors,
        "test".to_string(),
    )
    .expect("node config");

    // The governed registry confines every job to its allowed root; `RepoEngine`
    // falls back to the registry's default cwd (its `with_dir`) when the repo
    // path is outside that root, so point `with_dir` at the fixture.
    let endpoint = node_cfg.hub.clone();
    let link = node::tcp::dial(&endpoint)
        .await
        .expect("dial ok")
        .expect("tcp connected");
    let connection = node::serve_and_register_with(link, &node_cfg, Arc::clone(&connectors))
        .await
        .expect("serve and register");

    // Drive the retained publisher on the node's own connection.
    let session_conn = connection.clone();
    let session_cfg = node_cfg.clone();
    let session_task = tokio::spawn(async move {
        moco_hub::run_connected_session(
            &session_conn,
            &session_cfg,
            &mounted.publisher,
            mounted.interval,
            &mut mounted.trigger_rx,
        )
        .await
    });

    let consumer = consumer_for(&addr).await;
    let target = LinkSelector::node(NodeId(node_id.to_string()));

    // ── topology: ONE node, offering jobs-0, repo-0, nix-0 ───────────────────
    let mut topology_nodes = Vec::new();
    for _ in 0..200 {
        let topo = consumer.topology().await.expect("topology");
        topology_nodes = topo.nodes;
        if topology_nodes.len() == 1
            && topology_nodes[0]
                .links
                .iter()
                .any(|l| l.connectors.len() >= 3)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(topology_nodes.len(), 1, "one node id, not two");
    let offered: Vec<&str> = topology_nodes[0]
        .links
        .iter()
        .flat_map(|l| l.connectors.iter().map(|c| c.id.as_str()))
        .collect();
    let offered_ids = offered;
    for want in ["jobs-0", "repo-0", "nix-0"] {
        assert!(
            offered_ids.contains(&want),
            "topology must list `{want}` for {node_id}; got {offered_ids:?}"
        );
    }

    // ── repo-0 sync runs a real moco-job on the shared jobs-0 registry ───────
    // Move upstream forward, fetch so the local checkout sees the new commit.
    let peer = dir.path().join("peer");
    run_git(
        dir.path(),
        &[
            "clone",
            bare.to_str().expect("utf8"),
            peer.to_str().expect("utf8"),
        ],
    );
    std::fs::write(peer.join("fleet.txt"), "one\n").expect("write");
    run_git(&peer, &["add", "fleet.txt"]);
    run_git(&peer, &["commit", "-m", "upstream fleet change"]);
    run_git(&peer, &["push", "origin", "main"]);

    let fetch_payload = moco_repo::wire::encode(&moco_repo::wire::FetchRequest { name: None })
        .expect("encode fetch");
    consumer
        .route(
            target.clone(),
            RoutedCall {
                connector: "repo-0".into(),
                method: "fetch".into(),
                payload: fetch_payload,
            },
        )
        .await
        .expect("fetch should route");

    let sync_payload = moco_repo::wire::encode(&moco_repo::wire::SyncRequest {
        name: "fleet-repo".into(),
        target_sha: Some("origin/main".into()),
    })
    .expect("encode sync");
    let sync_reply = consumer
        .route(
            target.clone(),
            RoutedCall {
                connector: "repo-0".into(),
                method: "sync".into(),
                payload: sync_payload,
            },
        )
        .await
        .expect("sync should route");
    let sync: moco_repo::wire::SyncReply =
        moco_repo::wire::decode(&sync_reply.payload).expect("decode sync reply");
    assert!(!sync.job_id.is_empty(), "sync returns a real moco-job id");

    // Wait for the sync job on the shared registry (jobs-0 `tail` sees it).
    let tail_payload = moco_job::wire::encode(&moco_job::wire::TailRequest {
        id: sync.job_id.clone(),
        offset: 0,
    })
    .expect("encode tail");
    let mut tail = None;
    for _ in 0..200 {
        let reply = consumer
            .route(
                target.clone(),
                RoutedCall {
                    connector: "jobs-0".into(),
                    method: "tail".into(),
                    payload: tail_payload.clone(),
                },
            )
            .await
            .expect("tail should route to jobs-0");
        let t: moco_job::wire::TailReply =
            moco_job::wire::decode(&reply.payload).expect("decode tail");
        if t.status.is_terminal() {
            tail = Some(t);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let tail = tail.expect("sync job reached a terminal state");
    assert_eq!(
        tail.status,
        moco_job::JobStatus::Done { code: 0 },
        "git merge --ff-only through the shared jobs-0 job must succeed"
    );

    // The local checkout really moved to the upstream commit.
    let upstream_sha = run_git(&peer, &["rev-parse", "HEAD"]);
    let local_sha = run_git(&local, &["rev-parse", "HEAD"]);
    assert_eq!(local_sha, upstream_sha);

    // The repo cell republishes the new HEAD SHA to fleet.<node>.repo. The
    // post-sync trigger fires once the job is terminal, so the retained payload
    // arrives on a live subscription without waiting for the 60s interval.
    let (tx, mut rx) = vox::channel::<HubEvent>();
    let sub_client = consumer.clone();
    tokio::spawn(async move {
        let _ = sub_client.subscribe_events("fleet.".to_string(), tx).await;
    });
    let hello = recv_event(&mut rx).await;
    assert_eq!(hello.topic, hub_protocol::SUBSCRIBED_TOPIC);
    assert!(!hello.retained);

    let mut live_repo_sha: Option<String> = None;
    for _ in 0..60 {
        let ev = recv_event(&mut rx).await;
        if ev.topic != fleet_topic(node_id, "repo") {
            continue;
        }
        let snap: moco_repo::wire::StatusReply =
            moco_repo::wire::decode(&ev.payload).expect("decode repo snapshot");
        if snap.repos.iter().any(|r| r.head_sha == upstream_sha) {
            live_repo_sha = Some(snap.repos[0].head_sha.clone());
            break;
        }
    }
    assert_eq!(
        live_repo_sha.as_deref(),
        Some(upstream_sha.as_str()),
        "fleet.<node>.repo must republish the updated HEAD SHA after sync"
    );

    // ── a late subscriber replays retained repo + nix snapshots ──────────────
    // Disconnect the node first so this is a pure retained replay.
    let _ = connection.shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(3), session_task)
        .await
        .expect("publisher task exited cleanly");

    let late = consumer_for(&addr).await;
    let (tx2, mut rx2) = vox::channel::<HubEvent>();
    let late_sub = late.clone();
    tokio::spawn(async move {
        let _ = late_sub.subscribe_events("fleet.".to_string(), tx2).await;
    });
    let hello2 = recv_event(&mut rx2).await;
    assert_eq!(hello2.topic, hub_protocol::SUBSCRIBED_TOPIC);

    let mut by_topic: BTreeMap<String, HubEvent> = BTreeMap::new();
    for _ in 0..2 {
        let ev = recv_event(&mut rx2).await;
        assert!(
            ev.retained,
            "a replay-on-subscribe snapshot has retained == true"
        );
        assert_eq!(ev.publisher.as_deref(), Some(node_id));
        by_topic.insert(ev.topic.clone(), ev);
    }
    let repo_ev = by_topic
        .get(&fleet_topic(node_id, "repo"))
        .expect("retained repo snapshot");
    let repo_snap: moco_repo::wire::StatusReply =
        moco_repo::wire::decode(&repo_ev.payload).expect("decode retained repo");
    assert_eq!(repo_snap.repos.len(), 1);
    assert_eq!(repo_snap.repos[0].head_sha, upstream_sha);

    let nix_ev = by_topic
        .get(&fleet_topic(node_id, "nix"))
        .expect("retained nix snapshot");
    let nix_snap: moco_nix::NixStatus =
        moco_nix::wire::decode(&nix_ev.payload).expect("decode retained nix");
    assert_eq!(nix_snap.platform, moco_nix::Platform::NixOS);
    assert_eq!(nix_snap.system.expect("system gen").generation, 36);

    hub_task.abort();
}
