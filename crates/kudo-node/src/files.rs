//! The node's incoming-file connector (`files-0`).
//!
//! implements: 1f268cdc0602775b72ca557f158cd7338bf40cf78f707e946b63c1918dc13da0@8d66941eec57b50bdeda52cd42d000a0b2f7e5c752983efac305f926028c179c

use std::path::Path;

use hub_protocol::{Connector as ConnectorDescriptor, ConnectorKind, NodeError};
use kudo_files::{
    DEFAULT_MAX_BYTES, FILES_CONNECTOR, INCOMING_DIR_ENV, INCOMING_MAX_BYTES_ENV,
    INCOMING_MAX_SENDER_BYTES_ENV, INCOMING_MAX_SENDER_FILES_ENV, INCOMING_MAX_TOTAL_BYTES_ENV,
    IncomingStore, Quota, decode_frame,
};
use node::connector::Connector;

pub struct FilesConnector {
    store: IncomingStore,
}

impl FilesConnector {
    pub fn new(store: IncomingStore) -> Self {
        Self { store }
    }

    /// Configure the incoming store from the node's environment: defaults to
    /// `<state_dir>/incoming`, a 4 MiB file cap, and conservative quotas.
    pub fn from_env(state_dir: &Path) -> Result<Self, String> {
        let root = std::env::var_os(INCOMING_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| state_dir.join("incoming"));
        let defaults = Quota::default();
        let max_bytes = positive_u64_env(INCOMING_MAX_BYTES_ENV, DEFAULT_MAX_BYTES)?;
        let quota = Quota {
            max_sender_bytes: positive_u64_env(
                INCOMING_MAX_SENDER_BYTES_ENV,
                defaults.max_sender_bytes,
            )?,
            max_sender_files: usize::try_from(positive_u64_env(
                INCOMING_MAX_SENDER_FILES_ENV,
                defaults.max_sender_files as u64,
            )?)
            .map_err(|_| format!("{INCOMING_MAX_SENDER_FILES_ENV} is too large"))?,
            max_total_bytes: positive_u64_env(
                INCOMING_MAX_TOTAL_BYTES_ENV,
                defaults.max_total_bytes,
            )?,
        };
        Ok(Self::new(IncomingStore::with_quota(root, max_bytes, quota)))
    }
}

fn positive_u64_env(name: &str, default: u64) -> Result<u64, String> {
    match std::env::var(name) {
        Ok(value) => value
            .parse::<u64>()
            .ok()
            .filter(|limit| *limit > 0)
            .ok_or_else(|| format!("{name} {value:?} is not a positive integer")),
        Err(_) => Ok(default),
    }
}

impl Connector for FilesConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: FILES_CONNECTOR.into(),
            kind: ConnectorKind::Other("files".into()),
        }
    }

    fn call(&self, method: &str, payload: &[u8]) -> Result<Vec<u8>, NodeError> {
        match method {
            "receive" => {
                let (header, bytes) = decode_frame(payload, self.store.max_bytes)
                    .map_err(|error| NodeError::Rejected(error.to_string()))?;
                let receipt = self
                    .store
                    .receive(&header, bytes)
                    .map_err(|error| NodeError::Rejected(error.to_string()))?;
                facet_json::to_string(&receipt)
                    .map(String::into_bytes)
                    .map_err(|error| {
                        NodeError::Rejected(format!("could not encode file receipt: {error}"))
                    })
            }
            other => Err(NodeError::Rejected(format!(
                "unknown files method {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kudo_files::{FileHeader, encode_frame, sha256_hex};

    #[test]
    fn receive_method_stores_verified_bytes_and_refuses_collisions() {
        let dir = std::env::temp_dir().join(format!(
            "kudo-node-files-{}-{}",
            std::process::id(),
            kudo_worker::new_lease_id().unwrap()
        ));
        let connector = FilesConnector::new(IncomingStore::new(dir.clone(), 64));
        let bytes = b"hello from the connector";
        let header = FileHeader {
            transfer_id: "tx-1".into(),
            file_name: "hello.txt".into(),
            size: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            sender_session: "s1".into(),
            sender_node: "n1".into(),
            attestation: true,
        };
        let payload = encode_frame(&header, bytes).unwrap();
        let reply = connector.call("receive", &payload).unwrap();
        let receipt: kudo_files::FileReceipt =
            facet_json::from_str(std::str::from_utf8(&reply).unwrap()).unwrap();
        assert_eq!(std::fs::read(&receipt.path).unwrap(), bytes);

        let mut bad = header.clone();
        bad.sha256 = "f".repeat(64);
        assert!(
            connector
                .call("receive", &encode_frame(&bad, bytes).unwrap())
                .is_err()
        );
        assert!(connector.call("unknown", &[]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
