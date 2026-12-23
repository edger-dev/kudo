//! Structured launcher readiness shared by the target shim and spawning node.
//!
//! implements: 535549be98266c055385281f0aff1911fcc3da7131229923650f348ca2325be5

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ReadyRecord {
    pub session: String,
    pub code: String,
    pub shim: String,
    pub config: String,
    pub entered_at: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ReadyRequest {
    pub job_id: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ReadyReply {
    pub ready: Option<ReadyRecord>,
}

pub fn ready_path(controller_file: &Path) -> PathBuf {
    controller_file.with_extension("ready.json")
}

pub fn read(controller_file: &Path) -> std::io::Result<Option<ReadyRecord>> {
    let path = ready_path(controller_file);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub fn publish(controller_file: &Path, record: &ReadyRecord) -> std::io::Result<()> {
    let path = ready_path(controller_file);
    let mut text = serde_json::to_string_pretty(record)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    text.push('\n');
    let tmp = path.with_extension(format!("{}.tmp", crate::new_lease_id()?));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}
