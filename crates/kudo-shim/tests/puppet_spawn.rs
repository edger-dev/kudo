#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use hub::{HubListener, ServedHub};
use hub_protocol::identity::{LinkLabel, NodeId};
use hub_protocol::{Connector, ConnectorKind, SessionInfo, SessionMessage};
use kudo_agent::SessionMailbox;
use kudo_node::JobConnector;
use kudo_node::puppet_gc::{CONTROLLER_FILE_ENV, GcConfig, PuppetGc};
use kudo_node::puppets::{PUPPETS_CONNECTOR, PUPPETS_FILE, PuppetsConnector};
use kudo_shim::jobs::DEFAULT_JOB_CONNECTOR;
use moco_job::{Caller, JobId, JobRegistry, NodePolicy, RuleSet, SeedConfig};
use node::Connectors;

async fn wait_for_node(addr: &str, node_name: &str) {
    let client = kudo_shim::HubClient::dial_consumer(addr).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(topo) = client.topology().await
            && topo.nodes.iter().any(|n| n.node.0 == node_name)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "node {node_name} never registered on hub {addr}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// implements: 53bec0e7e328968fe76a65c9c77c36cf5bbba241a5f14c9e6606fd8f1cec12d0
#[tokio::test(flavor = "multi_thread")]
async fn spawn_cli_starts_discovers_and_pairs_without_screen_scraping() {
    let listener = HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    tokio::spawn(listener.serve(ServedHub::new()));

    let registry = Arc::new(
        JobRegistry::with_policy(NodePolicy::new(
            RuleSet::from_seed(SeedConfig {
                allow: vec![vec!["sh".into(), "-c".into(), "sleep 30".into()]],
                deny: vec![],
            }),
            "/",
        ))
        .unwrap()
        .with_allowed_node_env([CONTROLLER_FILE_ENV]),
    );
    std::fs::write(
        registry.dir().join(PUPPETS_FILE),
        r#"recipes (
  {
    name puppet
    about "test"
    human_view @Terminal
    variants { ok (sh -c "sleep 30") }
    cwds ("/tmp")
  }
)
"#,
    )
    .unwrap();
    let gc = Arc::new(PuppetGc::new(
        registry.dir().join("gc"),
        GcConfig::default(),
    ));
    let mut connectors = Connectors::new();
    connectors.register(Box::new(JobConnector::new(
        DEFAULT_JOB_CONNECTOR,
        registry.clone(),
    )));
    connectors.register(Box::new(
        PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone()).with_gc(gc.clone()),
    ));
    let connectors = Arc::new(connectors);
    let config = node::NodeConfig::new(
        NodeId("alpha".into()),
        LinkLabel::stable(),
        Some(node::HubEndpoint(format!("tcp://{addr}"))),
        vec![
            Connector {
                id: DEFAULT_JOB_CONNECTOR.into(),
                kind: ConnectorKind::ProcessManager,
            },
            Connector {
                id: PUPPETS_CONNECTOR.into(),
                kind: ConnectorKind::Other("choice-recipes".into()),
            },
        ],
        "test".into(),
    )
    .unwrap();
    tokio::spawn({
        let config = config.clone();
        async move {
            node::reconnect::run_with(
                &config,
                connectors,
                &node::reconnect::Backoff {
                    initial: Duration::from_millis(20),
                    max: Duration::from_millis(100),
                },
                || {
                    let hub = config.hub.clone();
                    async move { node::tcp::dial(&hub).await.expect("valid address") }
                },
                tokio::time::sleep,
                |_: node::reconnect::DialOutcome| true,
            )
            .await;
        }
    });
    wait_for_node(&addr, "alpha").await;

    let store = std::env::temp_dir().join(format!(
        "kudo-spawn-{}",
        kudo_agent::new_lease_id().unwrap()
    ));
    std::fs::create_dir_all(&store).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "spawn",
            "--node",
            "alpha",
            "--variant",
            "ok",
            "--cwd",
            "/tmp",
            "--timeout-s",
            "10",
        ])
        .current_dir(&store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_SESSION_ID", "driver")
        .env("KUDO_HUB_ADDR", &addr)
        .env("KUDO_AGENT_HARNESS", "test")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let target_info = SessionInfo {
        id: "target".into(),
        node: "alpha".into(),
        harness: "test".into(),
        workspace: "/tmp".into(),
        context: None,
    };
    let target = kudo_shim::HubClient::dial_session_with_token(&addr, "", target_info)
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let entry = loop {
        if let Some(entry) = gc.tracked().into_iter().next() {
            break entry;
        }
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "spawn exited early: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(std::time::Instant::now() < deadline, "job never registered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    kudo_agent::puppet_ready::publish(
        &entry.controller_file,
        &kudo_agent::puppet_ready::ReadyRecord {
            session: "target".into(),
            code: "123456".into(),
            shim: "/test/shim".into(),
            config: "v1".into(),
            entered_at: 1,
        },
    )
    .unwrap();

    let hello = loop {
        let messages = target.take_session_messages().unwrap();
        if let Some(message) = messages.into_iter().next() {
            break message;
        }
        assert!(std::time::Instant::now() < deadline, "HELLO never arrived");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(hello.from.id, "driver");
    assert_eq!(hello.body, "PUPPET HELLO 123456 FROM driver");
    target
        .send_session(
            "driver".into(),
            format!("puppet-ok-{}", hello.id),
            "PUPPET OK".into(),
        )
        .await
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["target"], "target");
    assert_eq!(result["code"], "123456");
    assert_eq!(result["job"], entry.job_id);
    let state = kudo_shim::puppet::load(&store.join("leases"), "driver").unwrap();
    assert_eq!(state.peers[0].id, "target");
    assert_eq!(state.peers[0].job.as_deref(), Some(entry.job_id.as_str()));

    registry
        .kill(&JobId(entry.job_id), &Caller::Console)
        .unwrap();
}

async fn run_spawn_cli_scenario(
    seed_driver_as_target: bool,
) -> (serde_json::Value, kudo_shim::puppet::State, String) {
    let listener = HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    tokio::spawn(listener.serve(ServedHub::new()));

    let registry = Arc::new(
        JobRegistry::with_policy(NodePolicy::new(
            RuleSet::from_seed(SeedConfig {
                allow: vec![vec!["sh".into(), "-c".into(), "sleep 30".into()]],
                deny: vec![],
            }),
            "/",
        ))
        .unwrap()
        .with_allowed_node_env([CONTROLLER_FILE_ENV]),
    );
    std::fs::write(
        registry.dir().join(PUPPETS_FILE),
        r#"recipes (
  {
    name puppet
    about "test"
    human_view @Terminal
    variants { ok (sh -c "sleep 30") }
    cwds ("/tmp")
  }
)
"#,
    )
    .unwrap();
    let gc = Arc::new(PuppetGc::new(
        registry.dir().join("gc"),
        GcConfig::default(),
    ));
    let mut connectors = Connectors::new();
    connectors.register(Box::new(JobConnector::new(
        DEFAULT_JOB_CONNECTOR,
        registry.clone(),
    )));
    connectors.register(Box::new(
        PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone()).with_gc(gc.clone()),
    ));
    let connectors = Arc::new(connectors);
    let config = node::NodeConfig::new(
        NodeId("alpha".into()),
        LinkLabel::stable(),
        Some(node::HubEndpoint(format!("tcp://{addr}"))),
        vec![
            Connector {
                id: DEFAULT_JOB_CONNECTOR.into(),
                kind: ConnectorKind::ProcessManager,
            },
            Connector {
                id: PUPPETS_CONNECTOR.into(),
                kind: ConnectorKind::Other("choice-recipes".into()),
            },
        ],
        "test".into(),
    )
    .unwrap();
    tokio::spawn({
        let config = config.clone();
        async move {
            node::reconnect::run_with(
                &config,
                connectors,
                &node::reconnect::Backoff {
                    initial: Duration::from_millis(20),
                    max: Duration::from_millis(100),
                },
                || {
                    let hub = config.hub.clone();
                    async move { node::tcp::dial(&hub).await.expect("valid address") }
                },
                tokio::time::sleep,
                |_: node::reconnect::DialOutcome| true,
            )
            .await;
        }
    });
    wait_for_node(&addr, "alpha").await;

    let store = std::env::temp_dir().join(format!(
        "kudo-spawn-{}",
        kudo_agent::new_lease_id().unwrap()
    ));
    std::fs::create_dir_all(&store).unwrap();
    let controller = store.join("controller");
    if seed_driver_as_target {
        std::fs::write(&controller, "").unwrap();
        let entered = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
            .args([
                "puppet",
                "enter",
                "--session",
                "driver",
                "--harness",
                "agy",
                "--code",
                "654321",
            ])
            .current_dir(&store)
            .env("KUDO_CONTEXT_STORE", &store)
            .env("KUDO_PUPPET_CONTROLLER_FILE", &controller)
            .env("KUDO_PUPPET_CONFIG", "launcher-v1")
            .env_remove("KUDO_SESSION_ID")
            .output()
            .unwrap();
        assert!(entered.status.success(), "{entered:?}");
        let st = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
            .args([
                "puppet",
                "state",
                "--session",
                "driver",
                "--controller",
                "hub::upstream",
                "--seq",
                "2",
            ])
            .env("KUDO_CONTEXT_STORE", &store)
            .env_remove("KUDO_SESSION_ID")
            .output()
            .unwrap();
        assert!(st.status.success(), "{st:?}");
    }
    let mailbox_parent = store.join("leases");
    let mailbox = SessionMailbox::new(&mailbox_parent, "driver");
    let info = |id: &str| SessionInfo {
        id: id.into(),
        node: "alpha".into(),
        harness: "test".into(),
        workspace: "/tmp".into(),
        context: None,
    };
    let mut queued_files = Vec::new();
    for (index, (id, sender, body)) in [
        ("old-up", "hub::upstream", "PUPPET 654321 #3: upstream one"),
        ("old-peer", "other-peer", "PUPPET REPLY #1: lower reply"),
        ("new-up", "hub::upstream", "PUPPET 654321 #4: upstream two"),
    ]
    .into_iter()
    .enumerate()
    {
        mailbox
            .deliver(&SessionMessage {
                id: id.into(),
                from: info(sender),
                body: body.into(),
            })
            .unwrap();
        let dir = std::fs::read_dir(mailbox_parent.join("session-messages"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let path = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension().is_some_and(|ext| ext == "json")
                    && !queued_files.iter().any(|(queued, _)| queued == path)
            })
            .unwrap();
        let modified = std::time::UNIX_EPOCH + Duration::from_secs(1 + index as u64);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        queued_files.push((path, modified));
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "spawn",
            "--node",
            "alpha",
            "--variant",
            "ok",
            "--cwd",
            "/tmp",
            "--timeout-s",
            "10",
        ])
        .current_dir(&store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_SESSION_ID", "driver")
        .env("KUDO_HUB_ADDR", &addr)
        .env("KUDO_AGENT_HARNESS", "test")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let target_info = SessionInfo {
        id: "target".into(),
        node: "alpha".into(),
        harness: "test".into(),
        workspace: "/tmp".into(),
        context: None,
    };
    let target = kudo_shim::HubClient::dial_session_with_token(&addr, "", target_info)
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let entry = loop {
        if let Some(entry) = gc.tracked().into_iter().next() {
            break entry;
        }
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            panic!(
                "spawn exited early: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(std::time::Instant::now() < deadline, "job never registered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    kudo_agent::puppet_ready::publish(
        &entry.controller_file,
        &kudo_agent::puppet_ready::ReadyRecord {
            session: "target".into(),
            code: "123456".into(),
            shim: "/test/shim".into(),
            config: "v1".into(),
            entered_at: 1,
        },
    )
    .unwrap();

    let hello = loop {
        let messages = target.take_session_messages().unwrap();
        if let Some(message) = messages.into_iter().next() {
            break message;
        }
        assert!(std::time::Instant::now() < deadline, "HELLO never arrived");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(hello.from.id, "driver");
    assert_eq!(hello.body, "PUPPET HELLO 123456 FROM driver");
    let unrelated = kudo_shim::HubClient::dial_session_with_token(&addr, "", info("unrelated"))
        .await
        .unwrap();
    unrelated
        .send_session(
            "driver".into(),
            format!("puppet-denied-{}", hello.id),
            "PUPPET DENIED".into(),
        )
        .await
        .unwrap();
    target
        .send_session("driver".into(), "stale-ack".into(), "PUPPET OK".into())
        .await
        .unwrap();
    target
        .send_session(
            "driver".into(),
            format!("puppet-ok-{}", hello.id),
            "PUPPET OK".into(),
        )
        .await
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let state = kudo_shim::puppet::load(&store.join("leases"), "driver").unwrap();
    registry
        .kill(&JobId(entry.job_id), &Caller::Console)
        .unwrap();
    for (path, modified) in queued_files {
        assert_eq!(
            std::fs::metadata(path).unwrap().modified().unwrap(),
            modified,
            "synchronous pairing must not rewrite queued messages"
        );
    }
    let pending: Vec<_> = mailbox
        .take()
        .unwrap()
        .into_iter()
        .map(|message| message.id)
        .collect();
    assert_eq!(pending[..3], ["old-up", "old-peer", "new-up"]);
    assert_eq!(pending.len(), 5);
    assert!(pending.contains(&format!("puppet-denied-{}", hello.id)));
    assert!(pending.iter().any(|id| id == "stale-ack"));
    (
        result,
        state,
        std::fs::read_to_string(controller.with_extension("ready.json")).unwrap_or_default(),
    )
}

// implements: 37f37525776c90d0ba6c498def6b492d4305260f9345940a17443782d76b81a6@527b0dcda37800178b10277fd34304bb3e1500fabbae4047672a314297e65d9a
#[tokio::test(flavor = "multi_thread")]
async fn spawn_adds_drive_to_paired_target_and_keeps_inbound_state() {
    let (result, state, ready) = run_spawn_cli_scenario(true).await;
    assert_eq!(result["target"], "target");
    assert_eq!(state.role, Some(kudo_shim::puppet::Role::Both));
    assert_eq!(state.status_code(), Some("654321"));
    assert_eq!(state.controller.as_deref(), Some("hub::upstream"));
    assert_eq!(state.target_seq_value(), 2);
    assert_eq!(state.started_seq, 0);
    assert!(state.peers.iter().any(|peer| peer.id == "target"));
    assert!(!ready.is_empty(), "readiness record must remain");
}
