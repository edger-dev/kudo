//! Yolo-local, single-use warm puppet records.
//!
//! implements: 52ea99f9e841d4df56ef29946dbd814fc1b73f1f6b81547d0a91d0df78c12403

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Hash)]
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
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug)]
pub struct Claimed {
    pub entry: PoolEntry,
    pub record: PathBuf,
}

pub const MAX_IDLE_SECS: u64 = 20 * 60 * 60;

pub fn claim_idle(
    pool: &Path,
    key: &PoolKey,
    shim: &str,
    config: &str,
    now: u64,
) -> Result<Option<Claimed>, String> {
    let entries = match std::fs::read_dir(pool) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", pool.display())),
    };
    for item in entries {
        let path = item
            .map_err(|error| format!("cannot read {}: {error}", pool.display()))?
            .path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            // A concurrent claimant renamed or removed the entry between
            // `read_dir` and `read`; skip it and keep scanning the pool.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let entry: PoolEntry = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid pool record {}: {error}", path.display()))?;
        if &entry.key != key
            || entry.shim != shim
            || entry.config != config
            || now.saturating_sub(entry.created_at) >= MAX_IDLE_SECS
        {
            continue;
        }
        let claimed = path.with_extension(format!(
            "{}.claimed",
            kudo_agent::new_lease_id().map_err(|error| error.to_string())?
        ));
        match std::fs::rename(&path, &claimed) {
            Ok(()) => {
                return Ok(Some(Claimed {
                    entry,
                    record: claimed,
                }));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot claim {}: {error}", path.display())),
        }
    }
    Ok(None)
}

pub fn publish_idle(pool: &Path, entry: &PoolEntry) -> Result<PathBuf, String> {
    std::fs::create_dir_all(pool).map_err(|error| error.to_string())?;
    let id = kudo_agent::new_lease_id().map_err(|error| error.to_string())?;
    let path = pool.join(format!("{id}.json"));
    let tmp = pool.join(format!(".{id}.tmp"));
    let text = serde_json::to_vec(entry).map_err(|error| error.to_string())?;
    std::fs::write(&tmp, text).map_err(|error| error.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|error| error.to_string())?;
    Ok(path)
}

pub fn discard(claimed: &Claimed) {
    let _ = std::fs::remove_file(&claimed.record);
}

pub fn default_dir() -> PathBuf {
    std::env::var_os("KUDO_PUPPET_POOL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    std::env::var("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|_| std::env::temp_dir())
                        .join(".local/state")
                })
                .join("kudo/puppet-pool")
        })
}

pub fn current_shim() -> String {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("kudo-shim"))
                .find(|path| path.is_file())
        })
        .and_then(|path| std::fs::canonicalize(&path).ok())
        .or_else(|| std::env::current_exe().ok())
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn request_for(key: &PoolKey, pool: &Path, timeout: std::time::Duration) -> crate::puppet_spawn::SpawnRequest {
    crate::puppet_spawn::SpawnRequest {
        node: key.node.clone(),
        variant: key.variant.clone(),
        cwd: key.cwd.clone(),
        worktree: key.worktree,
        timeout,
        owner: Some(pool.display().to_string()),
        pooled: true,
    }
}

async fn expected_config(
    hub: &crate::HubClient,
    key: &PoolKey,
) -> Result<String, crate::ShimError> {
    let recipes = crate::puppets::list_best_effort(
        hub,
        crate::Target::node(&key.node),
        crate::puppets::DEFAULT_PUPPETS_CONNECTOR,
    )
    .await?;
    recipes
        .recipes
        .iter()
        .find(|recipe| recipe.name == "puppet")
        .and_then(|recipe| recipe.variants.get(&key.variant))
        .map(|argv| argv.join(" "))
        .ok_or_else(|| crate::ShimError::Hub("unknown puppet variant".into()))
}

pub async fn claim(
    hub: &crate::HubClient,
    parent: &Path,
    pool: &Path,
    key: &PoolKey,
    timeout: std::time::Duration,
) -> Result<crate::puppet_spawn::Spawned, crate::ShimError> {
    std::fs::create_dir_all(pool)
        .map_err(|error| crate::ShimError::Hub(format!("cannot create pool: {error}")))?;
    let request = request_for(key, pool, timeout);
    let config = expected_config(hub, key).await?;
    if let Some(claimed) = claim_idle(pool, key, &current_shim(), &config, now())
        .map_err(crate::ShimError::Hub)?
    {
        let live = hub
            .sessions()
            .await?
            .into_iter()
            .any(|session| session.id == claimed.entry.target);
        let ready_now = crate::puppets::ready(
            hub,
            crate::Target::node(&key.node),
            crate::puppets::DEFAULT_PUPPETS_CONNECTOR,
            claimed.entry.job.clone(),
        )
        .await?
        .ready;
        let still_ready = ready_now.is_some_and(|ready| {
            ready.session == claimed.entry.target
                && ready.code == claimed.entry.code
                && ready.shim == claimed.entry.shim
                && ready.config == claimed.entry.config
        });
        if live && still_ready {
            let started = crate::jobs::Started {
                id: claimed.entry.job.clone(),
                waiting: false,
                status: moco_job::JobStatus::Running,
                worktree: claimed.entry.worktree_path.clone(),
                branch: claimed.entry.branch.clone(),
            };
            let ready = kudo_agent::puppet_ready::ReadyRecord {
                session: claimed.entry.target.clone(),
                code: claimed.entry.code.clone(),
                shim: claimed.entry.shim.clone(),
                config: claimed.entry.config.clone(),
                entered_at: claimed.entry.created_at,
            };
            match crate::puppet_spawn::pair_existing(
                hub,
                parent,
                &request,
                &started,
                ready,
                claimed.entry.target.clone(),
            )
            .await
            {
                Ok(spawned) => {
                    discard(&claimed);
                    return Ok(spawned);
                }
                Err(error) => {
                    crate::puppet_spawn::kill_with_owner(
                        hub,
                        &key.node,
                        &claimed.entry.job,
                        Some(&claimed.entry.owner),
                    )
                    .await?;
                    discard(&claimed);
                    return Err(error);
                }
            }
        }
        crate::puppet_spawn::kill_with_owner(
            hub,
            &key.node,
            &claimed.entry.job,
            Some(&claimed.entry.owner),
        )
        .await?;
        discard(&claimed);
    }
    crate::puppet_spawn::spawn(hub, parent, request).await
}

struct FillGuard {
    _file: std::fs::File,
}

fn fill_guard(pool: &Path, key: &PoolKey) -> Result<FillGuard, String> {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hash);
    current_shim().hash(&mut hash);
    let path = pool.join(format!(".{:016x}.fill", hash.finish()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.try_lock().map_err(|error| error.to_string())?;
    Ok(FillGuard { _file: file })
}

fn has_idle(pool: &Path, key: &PoolKey, shim: &str, config: &str) -> bool {
    std::fs::read_dir(pool).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|item| {
            let path = item.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                return false;
            }
            std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<PoolEntry>(&bytes).ok())
                .is_some_and(|entry| {
                    &entry.key == key
                        && entry.shim == shim
                        && entry.config == config
                        && now().saturating_sub(entry.created_at) < MAX_IDLE_SECS
                })
        })
    })
}

pub async fn fill(
    hub: &crate::HubClient,
    pool: &Path,
    key: &PoolKey,
    timeout: std::time::Duration,
) -> Result<bool, crate::ShimError> {
    std::fs::create_dir_all(pool)
        .map_err(|error| crate::ShimError::Hub(error.to_string()))?;
    let _guard = match fill_guard(pool, key) {
        Ok(guard) => guard,
        Err(_) => return Ok(false),
    };
    let config = expected_config(hub, key).await?;
    if has_idle(pool, key, &current_shim(), &config) {
        return Ok(false);
    }
    let request = request_for(key, pool, timeout);
    let started = crate::puppet_spawn::start(hub, &request).await?;
    match crate::puppet_spawn::wait_ready(hub, &request, &started).await {
        Ok((ready, target)) => {
            if ready.shim != current_shim() || ready.config != config {
                crate::puppet_spawn::kill_with_owner(
                    hub,
                    &key.node,
                    &started.id,
                    request.owner.as_deref(),
                )
                .await?;
                return Err(crate::ShimError::Hub(
                    "ready record does not match the current shim and launcher configuration".into(),
                ));
            }
            let entry = PoolEntry {
                key: key.clone(),
                job: started.id,
                target,
                code: ready.code,
                shim: ready.shim,
                config: ready.config,
                owner: pool.display().to_string(),
                created_at: now(),
                worktree_path: started.worktree,
                branch: started.branch,
            };
            if let Err(error) = publish_idle(pool, &entry) {
                crate::puppet_spawn::kill_with_owner(
                    hub,
                    &key.node,
                    &entry.job,
                    request.owner.as_deref(),
                )
                .await?;
                return Err(crate::ShimError::Hub(error));
            }
            Ok(true)
        }
        Err(error) => {
            crate::puppet_spawn::kill_with_owner(
                hub,
                &key.node,
                &started.id,
                request.owner.as_deref(),
            )
            .await?;
            Err(error)
        }
    }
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
            worktree_path: None,
            branch: None,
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

    /// Regression: `claim_idle` must tolerate another claimant renaming a pool
    /// entry away between `read_dir` and `read`. With four threads racing on
    /// two entries per round, one thread can list the directory, another can
    /// claim and rename an entry, and the first thread's `read` hits
    /// `NotFound`. That must be skipped, not fail the claim.
    #[test]
    fn concurrent_claim_idle_read_race_is_ignored() {
        let key = PoolKey {
            node: "yolo".into(),
            variant: "slack".into(),
            cwd: "/work".into(),
            worktree: true,
        };
        for _round in 0..40 {
            let pool = std::env::temp_dir().join(format!(
                "kudo-pool-race-{}",
                kudo_agent::new_lease_id().unwrap()
            ));
            std::fs::create_dir_all(&pool).unwrap();
            write_idle(&pool, "one");
            write_idle(&pool, "two");

            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let mut workers = Vec::new();
            for _ in 0..4 {
                let pool = pool.clone();
                let key = key.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                workers.push(std::thread::spawn(move || {
                    barrier.wait();
                    let result =
                        claim_idle(&pool, &key, "/current/shim", "launcher-v1", 101);
                    let target = match &result {
                        Ok(Some(claimed)) => Some(claimed.entry.target.clone()),
                        Ok(None) => None,
                        Err(_) => None,
                    };
                    (result, target)
                }));
            }
            let results: Vec<_> = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect();
            let _ = std::fs::remove_dir_all(&pool);
            for (result, _) in &results {
                result
                    .as_ref()
                    .unwrap_or_else(|error| panic!("claim_idle failed: {error}"));
            }
            let mut targets: Vec<String> = results
                .iter()
                .filter_map(|(_, target)| target.clone())
                .collect();
            assert_eq!(targets.len(), 2, "both entries must be claimed");
            targets.sort();
            targets.dedup();
            assert_eq!(targets.len(), 2, "claims must take different entries");
        }
    }
}
