//! Yolo-local, single-use warm puppet records.
//!
//! implements: 52ea99f9e841d4df56ef29946dbd814fc1b73f1f6b81547d0a91d0df78c12403

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PoolKey {
    pub node: String,
    pub variant: String,
    pub cwd: String,
    pub worktree: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PoolEntry {
    #[serde(flatten)]
    pub key: PoolKey,
    pub job: String,
    pub target: String,
    pub code: String,
    pub shim: String,
    pub config: String,
    pub owner: String,
    pub created_at: u64,
}

#[derive(Debug)]
pub struct Claimed {
    pub entry: PoolEntry,
    pub record: PathBuf,
}

pub fn claim_idle(
    _pool: &Path,
    _key: &PoolKey,
    _shim: &str,
    _config: &str,
    _now: u64,
) -> Result<Option<Claimed>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn write_idle(pool: &Path, target: &str) {
        let entry = PoolEntry {
            key: PoolKey {
                node: "yolo".into(),
                variant: "slack".into(),
                cwd: "/work".into(),
                worktree: true,
            },
            job: format!("job-{target}"),
            target: target.into(),
            code: "123456".into(),
            shim: "/current/shim".into(),
            config: "launcher-v1".into(),
            owner: pool.display().to_string(),
            created_at: 100,
        };
        let text = serde_json::to_vec(&entry).unwrap();
        std::fs::write(pool.join(format!("{target}.json")), text).unwrap();
    }

    #[test]
    fn concurrent_claims_take_different_entries_and_stale_entries_stay() {
        let pool = std::env::temp_dir().join(format!(
            "kudo-pool-{}",
            kudo_agent::new_lease_id().unwrap()
        ));
        std::fs::create_dir_all(&pool).unwrap();
        write_idle(&pool, "one");
        write_idle(&pool, "two");
        write_idle(&pool, "stale");
        let stale = pool.join("stale.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&stale).unwrap()).unwrap();
        value["shim"] = "/old/shim".into();
        std::fs::write(&stale, serde_json::to_vec(&value).unwrap()).unwrap();

        let key = PoolKey {
            node: "yolo".into(),
            variant: "slack".into(),
            cwd: "/work".into(),
            worktree: true,
        };
        let mut workers = Vec::new();
        for _ in 0..2 {
            let pool = pool.clone();
            let key = key.clone();
            workers.push(std::thread::spawn(move || {
                claim_idle(&pool, &key, "/current/shim", "launcher-v1", 101).unwrap()
            }));
        }
        let mut claimed: Vec<Claimed> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap().unwrap())
            .collect();
        claimed.sort_by(|a, b| a.entry.target.cmp(&b.entry.target));
        assert_eq!(claimed[0].entry.target, "one");
        assert_eq!(claimed[1].entry.target, "two");
        assert!(claimed.iter().all(|claim| claim.record.exists()));
        assert!(stale.exists());
        assert!(
            claim_idle(&pool, &key, "/current/shim", "launcher-v1", 101)
                .unwrap()
                .is_none()
        );
    }
}
