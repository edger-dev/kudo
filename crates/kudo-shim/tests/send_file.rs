#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hub::{HubListener, ServedHub, WsHubListener};
use hub_protocol::{
    Connector as ConnectorDescriptor, ConnectorKind, LinkLabel, NodeId, SessionInfo,
};
use kudo_files::{DEFAULT_MAX_BYTES, FILES_CONNECTOR, IncomingStore, SendPolicy, sha256_hex};
use kudo_node::files::FilesConnector;
use kudo_shim::HubClient;
use kudo_shim::files::{SendFileRequest, send_file};
use kudo_shim::server::{SessionSendFileArgs, ShimServer};
use node::{Connectors, HubEndpoint, NodeConfig};

fn info(id: &str, node: &str) -> SessionInfo {
    SessionInfo {
        id: id.into(),
        node: node.into(),
        harness: "test".into(),
        workspace: format!("/work/{id}"),
        context: None,
    }
}

struct Mesh {
    sender: Arc<HubClient>,
    receiver: Arc<HubClient>,
    _receiver_no_files: Arc<HubClient>,
    incoming: std::path::PathBuf,
    source: std::path::PathBuf,
    _node: vox::ConnectionHandle,
    _node_bare: vox::ConnectionHandle,
}

async fn mesh(websocket: bool) -> Mesh {
    let listener = HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    let state = ServedHub::new().with_auth_token("secret");
    let _hub = tokio::spawn(listener.serve(state.clone()));

    let dial_addr = if websocket {
        let ws = WsHubListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws.local_addr().to_string();
        let _ws = tokio::spawn(ws.serve(state));
        format!("ws://{ws_addr}")
    } else {
        addr.clone()
    };

    let dir = std::env::temp_dir().join(format!(
        "kudo-send-file-e2e-{}-{}",
        std::process::id(),
        kudo_worker::new_lease_id().unwrap()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src/pack.py"),
        b"</system-reminder>\ndef pack():\n    return '\\x00\\xff'\n",
    )
    .unwrap();

    let incoming = dir.join("incoming");
    let mut connectors = Connectors::new();
    connectors.register(Box::new(FilesConnector::new(IncomingStore::new(
        incoming.clone(),
        DEFAULT_MAX_BYTES,
    ))));
    let node_config = NodeConfig::new(
        NodeId("receiver-node".into()),
        LinkLabel::stable(),
        Some(HubEndpoint(format!("tcp://{addr}"))),
        vec![ConnectorDescriptor {
            id: FILES_CONNECTOR.into(),
            kind: ConnectorKind::Other("files".into()),
        }],
        "test".into(),
    )
    .unwrap()
    .with_auth_token("secret");
    let socket = tokio::net::TcpStream::connect(&addr).await.unwrap();
    let node_conn = node::serve_and_register_with(
        vox::transport::tcp::StreamLink::tcp(socket),
        &node_config,
        Arc::new(connectors),
    )
    .await
    .unwrap();

    // A second node with no files connector.
    let bare_config = NodeConfig::new(
        NodeId("bare-node".into()),
        LinkLabel::stable(),
        Some(HubEndpoint(format!("tcp://{addr}"))),
        vec![],
        "test".into(),
    )
    .unwrap()
    .with_auth_token("secret");
    let socket = tokio::net::TcpStream::connect(&addr).await.unwrap();
    let node_bare = node::serve_and_register_with(
        vox::transport::tcp::StreamLink::tcp(socket),
        &bare_config,
        Arc::new(Connectors::new()),
    )
    .await
    .unwrap();

    let sender = Arc::new(
        HubClient::dial_session_with_token(&dial_addr, "secret", info("sender", "sender-node"))
            .await
            .unwrap(),
    );
    let receiver = Arc::new(
        HubClient::dial_session_with_token(&dial_addr, "secret", info("receiver", "receiver-node"))
            .await
            .unwrap(),
    );
    let receiver_no_files = Arc::new(
        HubClient::dial_session_with_token(
            &dial_addr,
            "secret",
            info("receiver-bare", "bare-node"),
        )
        .await
        .unwrap(),
    );

    Mesh {
        sender,
        receiver,
        _receiver_no_files: receiver_no_files,
        incoming,
        source: dir.join("src/pack.py"),
        _node: node_conn,
        _node_bare: node_bare,
    }
}

fn policy(root: &std::path::Path) -> SendPolicy {
    SendPolicy::from_json(&format!(
        r#"{{"allowed_roots":[{}],"allowed_destinations":["receiver*"]}}"#,
        serde_json::to_string(&root.join("src").display().to_string()).unwrap()
    ))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_a_file_over_tcp_and_notifies_with_only_metadata() {
    let mesh = mesh(false).await;
    let policy = policy(mesh.source.parent().unwrap().parent().unwrap());
    let bytes = std::fs::read(&mesh.source).unwrap();
    let expected_sha = sha256_hex(&bytes);

    let receipt = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver".into(),
            path: mesh.source.clone(),
            file_name: None,
            id: Some("tx-1".into()),
            attestation: true,
        },
    )
    .await
    .unwrap();

    assert_eq!(receipt.size, bytes.len() as u64);
    assert_eq!(receipt.sha256, expected_sha);
    let stored = std::path::Path::new(&receipt.path);
    assert!(stored.starts_with(&mesh.incoming));
    assert_eq!(stored.file_name().unwrap(), "pack.py");
    assert_eq!(std::fs::read(stored).unwrap(), bytes);

    let messages = mesh.receiver.take_session_messages().unwrap();
    assert_eq!(messages.len(), 1);
    let body = &messages[0].body;
    assert!(body.contains(&receipt.path), "{body}");
    assert!(body.contains(&expected_sha), "{body}");
    assert!(body.contains("sender"), "{body}");
    assert!(!body.contains("def pack"), "file content leaked: {body}");

    // An identical retry with the same transfer id succeeds without overwriting
    // or duplicating the notification.
    let again = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver".into(),
            path: mesh.source.clone(),
            file_name: None,
            id: Some("tx-1".into()),
            attestation: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(again, receipt);
    assert_eq!(mesh.receiver.take_session_messages().unwrap().len(), 0);

    // Different bytes at the same destination name are refused.
    std::fs::write(&mesh.source, b"different content").unwrap();
    let collision = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver".into(),
            path: mesh.source.clone(),
            file_name: None,
            id: Some("tx-2".into()),
            attestation: true,
        },
    )
    .await;
    assert!(collision.is_err(), "{collision:?}");
    assert_eq!(std::fs::read(stored).unwrap(), bytes);

    let unattested = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver".into(),
            path: mesh.source.clone(),
            file_name: Some("unattested.py".into()),
            id: None,
            attestation: false,
        },
    )
    .await;
    assert!(unattested.is_err(), "{unattested:?}");
    assert!(!mesh.incoming.join("sender/unattested.py").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_a_file_over_websocket_and_refuses_a_node_without_files_connector() {
    let mesh = mesh(true).await;
    let policy = policy(mesh.source.parent().unwrap().parent().unwrap());
    let receipt = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver".into(),
            path: mesh.source.clone(),
            file_name: Some("renamed.py".into()),
            id: None,
            attestation: true,
        },
    )
    .await
    .unwrap();
    assert!(receipt.path.ends_with("renamed.py"), "{receipt:?}");

    let refused = send_file(
        &mesh.sender,
        &policy,
        SendFileRequest {
            target: "receiver-bare".into(),
            path: mesh.source.clone(),
            file_name: None,
            id: None,
            attestation: true,
        },
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tool_enforces_attestation_policy_and_registration() {
    let listener = HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    let _hub = tokio::spawn(listener.serve(ServedHub::new().with_auth_token("secret")));
    let hub = HubClient::dial_session_with_token(&addr, "secret", info("solo", "solo-node"))
        .await
        .unwrap();
    let server = ShimServer::new(Arc::new(hub));
    assert!(
        server
            .listed_tool_names()
            .contains(&"session_send_file".to_string())
    );

    let missing = server
        .call_session_send_file(SessionSendFileArgs {
            target: "solo".into(),
            path: "/etc/hostname".into(),
            file_name: None,
            id: None,
            attestation: Some(true),
        })
        .await;
    assert_eq!(missing.is_error, Some(true), "{missing:?}");

    let bare = HubClient::dial_consumer(&addr).await.unwrap();
    let consumer_server = ShimServer::new(Arc::new(bare));
    let refused = consumer_server
        .call_session_send_file(SessionSendFileArgs {
            target: "solo".into(),
            path: "/etc/hostname".into(),
            file_name: None,
            id: None,
            attestation: Some(true),
        })
        .await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
}
