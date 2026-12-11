//! The node's incoming-file connector (`files-0`).
//!
//! implements: 1f268cdc0602775b72ca557f158cd7338bf40cf78f707e946b63c1918dc13da0@9c1f91ef34c7f23b9a08518ceacb551735690514ecce369822d857784c682b2b

use std::path::Path;

use hub_protocol::{Connector as ConnectorDescriptor, ConnectorKind, NodeError};
use kudo_files::{
    DEFAULT_MAX_BYTES, FILES_CONNECTOR, INCOMING_DIR_ENV, INCOMING_MAX_BYTES_ENV, IncomingStore,
    decode_frame,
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
    /// `<state_dir>/incoming` and a 4 MiB cap.
    pub fn from_env(state_dir: &Path) -> Result<Self, String> {
        let root = std::env::var_os(INCOMING_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| state_dir.join("incoming"));
        let max_bytes = match std::env::var(INCOMING_MAX_BYTES_ENV) {
            Ok(value) => value
                .parse::<u64>()
                .ok()
                .filter(|limit| *limit > 0)
                .ok_or_else(|| {
                    format!("{INCOMING_MAX_BYTES_ENV} {value:?} is not a positive integer")
                })?,
            Err(_) => DEFAULT_MAX_BYTES,
        };
        Ok(Self::new(IncomingStore::new(root, max_bytes)))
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
