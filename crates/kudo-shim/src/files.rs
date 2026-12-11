//! Sending one file through the hub to a live session's node.
//!
//! implements: a928b72d7104fd45b5a63f27febfa3b0b5b5e3630473b833bca59eecb6e9c9ef@32cb81e596dcc82a0665348378e42b69856b263d1f9d0b9b85d43592bd659ed8
//! task: 6e4b387051d6339f44c1e77232b559d92bbdc0689b6d97de2317338664c08abd@3d3374f064850bd5d6464123137854c3a4213fde2efe9b0382346428e0e4eb7c

use std::io::Read;
use std::path::PathBuf;

use hub_protocol::routing::RoutedCall;
use kudo_files::{
    FILES_CONNECTOR, FileHeader, FileReceipt, SendPolicy, encode_frame, sanitize_file_name,
    sha256_hex,
};

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::route::Target;

#[derive(Debug, Clone)]
pub struct SendFileRequest {
    pub target: String,
    pub path: PathBuf,
    pub file_name: Option<String>,
    pub id: Option<String>,
    pub attestation: bool,
}

/// Send one file and notify the target session only after the receiving node
/// verifies and stores it. File bytes never enter a session message.
pub async fn send_file(
    hub: &HubClient,
    policy: &SendPolicy,
    request: SendFileRequest,
) -> Result<FileReceipt, ShimError> {
    policy.check_attestation(request.attestation)?;
    let source = policy.open_source(&request.path)?;
    let file_name = match &request.file_name {
        Some(name) => sanitize_file_name(name)?,
        None => {
            let name = source
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    ShimError::Hub(format!(
                        "{} has no valid UTF-8 file name; pass file_name",
                        source.path.display()
                    ))
                })?;
            sanitize_file_name(name)?
        }
    };
    let sender = hub.session_info().ok_or_else(|| {
        ShimError::Hub("session_send_file requires a registered session connection".into())
    })?;

    let sessions = hub.sessions().await?;
    let mut matches = sessions.into_iter().filter(|s| s.id == request.target);
    let target = matches
        .next()
        .ok_or_else(|| ShimError::Hub(format!("unknown session {:?}", request.target)))?;
    if matches.next().is_some() {
        return Err(ShimError::Hub(format!(
            "session id {:?} is ambiguous",
            request.target
        )));
    }
    policy.check_destination(&target.id, &target.node)?;

    let mut bytes = Vec::with_capacity(source.size as usize);
    std::io::Read::read_to_end(&mut source.file.take(source.size + 1), &mut bytes).map_err(
        |error| ShimError::Hub(format!("could not read {}: {error}", source.path.display())),
    )?;
    let size = bytes.len() as u64;
    if size != source.size || size > policy.max_bytes {
        return Err(ShimError::Hub(format!(
            "{} changed size while sending ({} -> {size}); refusing",
            source.path.display(),
            source.size
        )));
    }

    let transfer_id = match request.id {
        Some(id) => id,
        None => kudo_worker::new_lease_id().map_err(|error| ShimError::Hub(error.to_string()))?,
    };
    let header = FileHeader {
        transfer_id: transfer_id.clone(),
        file_name,
        size,
        sha256: sha256_hex(&bytes),
        sender_session: sender.id.clone(),
        sender_node: sender.node.clone(),
        attestation: request.attestation,
    };
    let payload = encode_frame(&header, &bytes)?;
    let reply = hub
        .route(
            Target::node(&target.node),
            RoutedCall {
                connector: FILES_CONNECTOR.into(),
                method: "receive".into(),
                payload,
            },
        )
        .await?;
    let receipt_text = String::from_utf8(reply.payload)
        .map_err(|error| ShimError::Hub(format!("file receipt is not UTF-8: {error}")))?;
    let receipt: FileReceipt = facet_json::from_str(&receipt_text)
        .map_err(|error| ShimError::Hub(format!("could not decode file receipt: {error}")))?;
    if receipt.size != header.size || receipt.sha256 != header.sha256 {
        return Err(ShimError::Hub(format!(
            "receiver reported sha256 {} ({} bytes), expected {} ({} bytes)",
            receipt.sha256, receipt.size, header.sha256, header.size
        )));
    }

    let notification = format!(
        "file received: {} ({} bytes, sha256 {}, transfer {}, from {} on {})",
        receipt.path, receipt.size, receipt.sha256, transfer_id, sender.id, sender.node
    );
    hub.send_session(target.id.clone(), transfer_id, notification)
        .await
        .map_err(|error| {
            ShimError::Hub(format!(
                "file stored at {} with verified sha256, but the notification to {} failed: {error}; \
                 retry with the same transfer id",
                receipt.path, target.id
            ))
        })?;
    Ok(receipt)
}
