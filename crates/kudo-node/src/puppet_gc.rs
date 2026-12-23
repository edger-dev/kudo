//! Node-side garbage collection for spawned puppets whose controller session
//! has disappeared past a configurable grace period (or never paired).
//!
//! implements: 325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf@325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf
//! implements: b8d444e65d9c4437c5daf25d3fb0af669c87423744a4cea6aea416371964d56a@3871035e6bae0f0ba1cb08e0245397211f8695ed6c9a1ad555546d82a3533416

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hub_protocol::SessionInfo;
use hub_protocol::discovery::TopologySnapshot;
use hub_protocol::service::ConsumerApiClient;
use moco_job::{Caller, JobId, JobRegistry};
use node::HubEndpoint;
use serde::{Deserialize, Serialize};

/// Env var passed to spawned puppets pointing at their per-job controller file.
pub const CONTROLLER_FILE_ENV: &str = "KUDO_PUPPET_CONTROLLER_FILE";

/// Directory under `<MOCO_DIR>` holding per-job controller id files.
pub const CONTROLLERS_DIR: &str = "puppet-controllers";

/// Atomic state file under `<MOCO_DIR>` persisting tracked puppet GC entries.
pub const GC_STATE_FILE: &str = "puppet-gc.json";

/// Env var for paired controller absence grace period in seconds (`0` disables).
pub const GC_GRACE_ENV: &str = "KUDO_PUPPET_GC_GRACE_SECS";

/// Env var for never-paired puppet grace period in seconds (`0` disables).
pub const UNPAIRED_GRACE_ENV: &str = "KUDO_PUPPET_UNPAIRED_GRACE_SECS";
/// Env var for pooled idle puppet replacement age in seconds (`0` disables).
pub const POOL_IDLE_GRACE_ENV: &str = "KUDO_PUPPET_POOL_IDLE_GRACE_SECS";

/// Default grace period for a paired controller disappearing (30 minutes).
pub const DEFAULT_GC_GRACE_SECS: u64 = 1800;

/// Default grace period for a spawned puppet that never pairs (10 minutes).
pub const DEFAULT_UNPAIRED_GRACE_SECS: u64 = 600;

/// Polling cadence for puppet GC in the supervisor loop.
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 30;

/// Timeout for hub liveness queries so a wedged hub never stalls the supervisor.
const HUB_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Observed liveness of a controller session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Live,
    Absent,
    Unknown,
}

/// Source of controller session liveness.
pub trait SessionLiveness: Send + Sync {
    fn check(&self, controller_id: &str) -> Liveness;
}

/// Point-in-time hub session and topology view used to classify liveness.
#[derive(Debug, Clone)]
pub enum HubSnapshot {
    Unavailable,
    Loaded {
        sessions: BTreeSet<String>,
        reachable_peers: BTreeSet<String>,
    },
}

impl HubSnapshot {
    /// Build a liveness snapshot from one `sessions()` + `topology()` pair.
    ///
    /// `hub/src/peers.rs` silently drops peers whose link is down, so we record
    /// every peer visibly present in either `sessions` or `topology.nodes`.
    pub fn from_hub(sessions: &[SessionInfo], topology: &TopologySnapshot) -> Self {
        let mut session_ids = BTreeSet::new();
        let mut reachable_peers = BTreeSet::new();

        for session in sessions {
            session_ids.insert(session.id.clone());
            if let Some((peer, _)) = session.id.split_once("::") {
                reachable_peers.insert(peer.to_owned());
            }
        }
        for node in &topology.nodes {
            if let Some((peer, _)) = node.node.0.split_once("::") {
                reachable_peers.insert(peer.to_owned());
            }
        }

        Self::Loaded {
            sessions: session_ids,
            reachable_peers,
        }
    }
}

impl SessionLiveness for HubSnapshot {
    fn check(&self, controller_id: &str) -> Liveness {
        let Self::Loaded {
            sessions,
            reachable_peers,
        } = self
        else {
            return Liveness::Unknown;
        };

        if sessions.contains(controller_id) {
            return Liveness::Live;
        }
        if let Some((peer, _)) = controller_id.split_once("::") {
            if reachable_peers.contains(peer) {
                Liveness::Absent
            } else {
                Liveness::Unknown
            }
        } else {
            Liveness::Absent
        }
    }
}

struct ConsumerLane {
    connection: vox::ConnectionHandle,
    client: ConsumerApiClient,
}

impl Drop for ConsumerLane {
    fn drop(&mut self) {
        let _ = self.connection.shutdown();
    }
}

/// Lazy hub consumer client for puppet GC liveness polling.
///
/// Dials only when [`fetch_snapshot`] is called, caches the lane across polls,
/// and drops it on any transport or call error so the next poll reconnects.
pub struct HubLivenessClient {
    hub: HubEndpoint,
    auth_token: Option<String>,
    timeout: Duration,
    lane: tokio::sync::Mutex<Option<ConsumerLane>>,
}

impl HubLivenessClient {
    pub fn new(hub: HubEndpoint, auth_token: Option<String>) -> Self {
        Self {
            hub,
            auth_token,
            timeout: HUB_QUERY_TIMEOUT,
            lane: tokio::sync::Mutex::new(None),
        }
    }

    async fn dial(&self) -> Result<ConsumerLane, String> {
        let connection = if matches!(self.hub.0.split_once("://"), Some(("ws" | "wss", _))) {
            let link = node::websocket::dial(&self.hub)
                .await
                .map_err(|e| format!("invalid hub websocket endpoint: {e}"))?
                .ok_or_else(|| "hub websocket unreachable".to_owned())?;
            vox::initiator_on(link)
                .establish_connection()
                .await
                .map_err(|e| format!("hub websocket handshake failed: {e}"))?
        } else {
            let link = node::tcp::dial(&self.hub)
                .await
                .map_err(|e| format!("invalid hub tcp endpoint: {e}"))?
                .ok_or_else(|| "hub tcp unreachable".to_owned())?;
            vox::initiator_on(link)
                .establish_connection()
                .await
                .map_err(|e| format!("hub tcp handshake failed: {e}"))?
        };

        let client: ConsumerApiClient = match connection.open_lane().await {
            Ok(client) => client,
            Err(e) => {
                let _ = connection.shutdown();
                return Err(format!("open consumer lane failed: {e}"));
            }
        };

        if let Some(token) = &self.auth_token
            && let Err(e) = client.authenticate(token.clone()).await
        {
            let _ = connection.shutdown();
            return Err(format!("consumer auth failed: {e:?}"));
        }

        Ok(ConsumerLane { connection, client })
    }

    /// Fetch `sessions()` and `topology()` from the hub. Any error yields
    /// [`HubSnapshot::Unavailable`] (all controllers `Unknown`).
    pub async fn fetch_snapshot(&self) -> HubSnapshot {
        let mut guard = self.lane.lock().await;
        if guard.is_none() {
            match tokio::time::timeout(self.timeout, self.dial()).await {
                Ok(Ok(lane)) => *guard = Some(lane),
                Ok(Err(e)) => {
                    eprintln!("puppet-gc: hub dial failed (treating liveness as Unknown): {e}");
                    return HubSnapshot::Unavailable;
                }
                Err(_) => {
                    eprintln!("puppet-gc: hub dial timed out (treating liveness as Unknown)");
                    return HubSnapshot::Unavailable;
                }
            }
        }

        let Some(lane) = guard.as_ref() else {
            return HubSnapshot::Unavailable;
        };

        let query = async {
            let sessions = lane
                .client
                .sessions()
                .await
                .map_err(|e| format!("sessions(): {e:?}"))?;
            let topology = lane
                .client
                .topology()
                .await
                .map_err(|e| format!("topology(): {e:?}"))?;
            Ok::<_, String>((sessions, topology))
        };

        match tokio::time::timeout(self.timeout, query).await {
            Ok(Ok((sessions, topology))) => HubSnapshot::from_hub(&sessions, &topology),
            Ok(Err(e)) => {
                eprintln!("puppet-gc: hub query failed (treating liveness as Unknown): {e}");
                *guard = None;
                HubSnapshot::Unavailable
            }
            Err(_) => {
                eprintln!("puppet-gc: hub query timed out (treating liveness as Unknown)");
                *guard = None;
                HubSnapshot::Unavailable
            }
        }
    }
}

/// Configuration for puppet controller GC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcConfig {
    pub grace_secs: u64,
    pub unpaired_grace_secs: u64,
    pub pool_idle_grace_secs: u64,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            grace_secs: DEFAULT_GC_GRACE_SECS,
            unpaired_grace_secs: DEFAULT_UNPAIRED_GRACE_SECS,
            pool_idle_grace_secs: 20 * 60 * 60,
        }
    }
}

impl GcConfig {
    pub fn from_env() -> Self {
        Self {
            grace_secs: parse_env_u64(GC_GRACE_ENV, DEFAULT_GC_GRACE_SECS),
            unpaired_grace_secs: parse_env_u64(UNPAIRED_GRACE_ENV, DEFAULT_UNPAIRED_GRACE_SECS),
            pool_idle_grace_secs: parse_env_u64(POOL_IDLE_GRACE_ENV, 20 * 60 * 60),
        }
    }
}

fn parse_env_u64(var: &str, default: u64) -> u64 {
    match std::env::var(var) {
        Ok(raw) => match raw.trim().parse::<u64>() {
            Ok(v) => v,
            Err(_) => {
                eprintln!("puppet-gc: invalid {var}={raw:?}, using default {default}s");
                default
            }
        },
        Err(_) => default,
    }
}

/// One tracked puppet job persisted in `<MOCO_DIR>/puppet-gc.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GcEntry {
    pub job_id: String,
    pub controller_file: PathBuf,
    pub controller: Option<String>,
    pub spawned_at: u64,
    pub missing_since: Option<u64>,
    #[serde(default)]
    pub pooled: bool,
}

/// Read-only view of puppet GC state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GcStatusReply {
    pub grace_secs: u64,
    pub unpaired_grace_secs: u64,
    pub pool_idle_grace_secs: u64,
    pub tracked: Vec<GcEntry>,
}

/// Record of one GC kill performed on a tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcKill {
    pub job_id: String,
    pub controller: Option<String>,
    pub absent_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedState {
    #[serde(default)]
    entries: Vec<GcEntry>,
}

/// Tracks spawned puppet jobs and kills abandoned ones after grace expires.
pub struct PuppetGc {
    state_dir: PathBuf,
    config: GcConfig,
    entries: Mutex<Vec<GcEntry>>,
}

impl PuppetGc {
    pub fn new(state_dir: PathBuf, config: GcConfig) -> Self {
        let initial = load_state(&state_dir).unwrap_or_default();
        Self {
            state_dir,
            config,
            entries: Mutex::new(initial.entries),
        }
    }

    pub fn from_env(state_dir: PathBuf) -> Self {
        Self::new(state_dir, GcConfig::from_env())
    }

    pub fn config(&self) -> GcConfig {
        self.config
    }

    /// Create an empty per-job controller file under `<MOCO_DIR>/puppet-controllers/<token>`.
    pub fn allocate_controller_file(&self) -> Result<PathBuf, String> {
        let dir = self.state_dir.join(CONTROLLERS_DIR);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let token = kudo_agent::new_lease_id()
            .map_err(|e| format!("cannot generate controller file token: {e}"))?;
        let path = dir.join(token);
        std::fs::write(&path, "")
            .map_err(|e| format!("cannot create controller file {}: {e}", path.display()))?;
        Ok(path)
    }

    /// Record a newly spawned puppet job and persist atomically.
    pub fn register_at(
        &self,
        job_id: String,
        controller_file: PathBuf,
        now: u64,
    ) -> Result<(), String> {
        self.register_kind_at(job_id, controller_file, now, false)
    }

    pub fn register_pooled_at(
        &self,
        job_id: String,
        controller_file: PathBuf,
        now: u64,
    ) -> Result<(), String> {
        self.register_kind_at(job_id, controller_file, now, true)
    }

    fn register_kind_at(
        &self,
        job_id: String,
        controller_file: PathBuf,
        now: u64,
        pooled: bool,
    ) -> Result<(), String> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push(GcEntry {
            job_id,
            controller_file,
            controller: None,
            spawned_at: now,
            missing_since: None,
            pooled,
        });
        save_state_atomic(&self.state_dir, &guard)
    }

    /// Record a newly spawned puppet job at the current wall-clock time.
    pub fn register(&self, job_id: String, controller_file: PathBuf) -> Result<(), String> {
        self.register_at(job_id, controller_file, unix_now())
    }

    pub fn register_pooled(
        &self,
        job_id: String,
        controller_file: PathBuf,
    ) -> Result<(), String> {
        self.register_pooled_at(job_id, controller_file, unix_now())
    }

    /// Snapshot of currently tracked GC entries.
    pub fn tracked(&self) -> Vec<GcEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Read-only GC status summary.
    pub fn status(&self) -> GcStatusReply {
        GcStatusReply {
            grace_secs: self.config.grace_secs,
            unpaired_grace_secs: self.config.unpaired_grace_secs,
            pool_idle_grace_secs: self.config.pool_idle_grace_secs,
            tracked: self.tracked(),
        }
    }

    /// True if at least one tracked puppet job is still live in `registry`.
    pub fn has_live_tracked(&self, registry: &JobRegistry) -> bool {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .iter()
            .any(|entry| is_job_live(registry, &entry.job_id))
    }

    /// True if any entries (live or recently exited) are currently tracked.
    pub fn has_any_tracked(&self) -> bool {
        !self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }

    /// Advance GC state at timestamp `now`, killing any puppet past grace.
    pub fn tick_at(
        &self,
        registry: &JobRegistry,
        liveness: &dyn SessionLiveness,
        now: u64,
    ) -> Vec<GcKill> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_entries = std::mem::take(&mut *guard);
        let mut remaining = Vec::with_capacity(old_entries.len());
        let mut kills = Vec::new();
        let mut changed = false;

        for mut entry in old_entries {
            // Exited or manually released job drops out of tracking cleanly.
            if !is_job_live(registry, &entry.job_id) {
                let _ = std::fs::remove_file(&entry.controller_file);
                changed = true;
                continue;
            }

            // Refresh controller id from the per-job file; a change resets missing_since.
            if let Some(file_ctrl) = read_controller_file(&entry.controller_file)
                && entry.controller.as_deref() != Some(file_ctrl.as_str())
            {
                entry.controller = Some(file_ctrl);
                entry.missing_since = None;
                changed = true;
            }

            match entry.controller.clone() {
                None => {
                    let grace = if entry.pooled {
                        self.config.pool_idle_grace_secs
                    } else {
                        self.config.unpaired_grace_secs
                    };
                    if grace > 0 {
                        let elapsed = now.saturating_sub(entry.spawned_at);
                        if elapsed >= grace {
                            match registry.kill(&JobId(entry.job_id.clone()), &Caller::Console) {
                                Ok(()) => {
                                    eprintln!(
                                        "puppet-gc: killed job {} (controller=<unpaired>, absent={}s)",
                                        entry.job_id, elapsed
                                    );
                                    let _ = std::fs::remove_file(&entry.controller_file);
                                    kills.push(GcKill {
                                        job_id: entry.job_id,
                                        controller: None,
                                        absent_secs: elapsed,
                                    });
                                    changed = true;
                                }
                                Err(e) => {
                                    eprintln!(
                                        "puppet-gc: failed to kill unpaired job {}: {e}",
                                        entry.job_id
                                    );
                                    remaining.push(entry);
                                }
                            }
                            continue;
                        }
                    }
                    remaining.push(entry);
                }
                Some(ctrl) => {
                    if self.config.grace_secs == 0 {
                        remaining.push(entry);
                        continue;
                    }
                    match liveness.check(&ctrl) {
                        Liveness::Live => {
                            if entry.missing_since.take().is_some() {
                                changed = true;
                            }
                            remaining.push(entry);
                        }
                        Liveness::Unknown => {
                            // Unknown never advances missing_since and never kills.
                            remaining.push(entry);
                        }
                        Liveness::Absent => {
                            let since = match entry.missing_since {
                                Some(t) => t,
                                None => {
                                    entry.missing_since = Some(now);
                                    changed = true;
                                    now
                                }
                            };
                            let absent_secs = now.saturating_sub(since);
                            if absent_secs >= self.config.grace_secs {
                                match registry.kill(&JobId(entry.job_id.clone()), &Caller::Console)
                                {
                                    Ok(()) => {
                                        eprintln!(
                                            "puppet-gc: killed job {} (controller={}, absent={}s)",
                                            entry.job_id, ctrl, absent_secs
                                        );
                                        let _ = std::fs::remove_file(&entry.controller_file);
                                        kills.push(GcKill {
                                            job_id: entry.job_id,
                                            controller: Some(ctrl),
                                            absent_secs,
                                        });
                                        changed = true;
                                    }
                                    Err(e) => {
                                        eprintln!(
                                            "puppet-gc: failed to kill job {} (controller={}): {e}",
                                            entry.job_id, ctrl
                                        );
                                        remaining.push(entry);
                                    }
                                }
                                continue;
                            }
                            remaining.push(entry);
                        }
                    }
                }
            }
        }

        *guard = remaining;
        if changed && let Err(e) = save_state_atomic(&self.state_dir, &guard) {
            eprintln!("puppet-gc: failed to persist {GC_STATE_FILE}: {e}");
        }
        kills
    }

    /// Advance GC state at the current wall-clock time.
    pub fn tick(&self, registry: &JobRegistry, liveness: &dyn SessionLiveness) -> Vec<GcKill> {
        self.tick_at(registry, liveness, unix_now())
    }
}

fn is_job_live(registry: &JobRegistry, job_id: &str) -> bool {
    registry
        .status_of(&JobId(job_id.to_owned()))
        .is_some_and(|status| !status.is_terminal())
}

fn read_controller_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn load_state(state_dir: &Path) -> Option<PersistedState> {
    let path = state_dir.join(GC_STATE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Some(PersistedState::default());
        }
        Err(e) => {
            eprintln!("puppet-gc: cannot read {}: {e}", path.display());
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(state) => Some(state),
        Err(e) => {
            eprintln!("puppet-gc: corrupted {}: {e}", path.display());
            None
        }
    }
}

fn save_state_atomic(state_dir: &Path, entries: &[GcEntry]) -> Result<(), String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
    let payload = serde_json::to_vec_pretty(&PersistedState {
        entries: entries.to_vec(),
    })
    .map_err(|e| format!("cannot encode {GC_STATE_FILE}: {e}"))?;
    let nonce =
        kudo_agent::new_lease_id().map_err(|e| format!("cannot generate temp file nonce: {e}"))?;
    let tmp = state_dir.join(format!(".{GC_STATE_FILE}.{nonce}.tmp"));
    let target = state_dir.join(GC_STATE_FILE);
    std::fs::write(&tmp, payload).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "cannot rename {} -> {}: {e}",
            tmp.display(),
            target.display()
        ));
    }
    Ok(())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;

    use hub_protocol::discovery::{LinkInfo, NodeInfo};
    use hub_protocol::{LinkLabel, NodeId};
    use moco_job::{Caller, JobId, JobRequest, JobStatus, NodePolicy, RuleSet, SeedConfig};

    use super::*;
    use crate::worktree::{ReapOutcome, WorktreeManager};

    struct MockLiveness {
        default: Liveness,
        overrides: BTreeMap<String, Liveness>,
    }

    impl MockLiveness {
        fn all(default: Liveness) -> Self {
            Self {
                default,
                overrides: BTreeMap::new(),
            }
        }

        fn with(mut self, id: &str, liveness: Liveness) -> Self {
            self.overrides.insert(id.to_owned(), liveness);
            self
        }
    }

    impl SessionLiveness for MockLiveness {
        fn check(&self, controller_id: &str) -> Liveness {
            self.overrides
                .get(controller_id)
                .copied()
                .unwrap_or(self.default)
        }
    }

    fn make_registry() -> Arc<JobRegistry> {
        let seed = RuleSet::from_seed(SeedConfig {
            allow: vec![vec!["sleep".into(), "60".into()]],
            deny: vec![],
        });
        Arc::new(JobRegistry::with_policy(NodePolicy::new(seed, "/")).unwrap())
    }

    fn spawn_sleeper(registry: &JobRegistry, cwd: &Path) -> JobId {
        registry
            .start(JobRequest::new(["sleep", "60"], cwd.to_path_buf()))
            .unwrap()
    }

    fn init_git_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
    }

    fn make_session(id: &str, node: &str) -> SessionInfo {
        SessionInfo {
            id: id.to_owned(),
            node: node.to_owned(),
            harness: "claude".to_owned(),
            workspace: "/tmp".to_owned(),
            context: None,
        }
    }

    #[test]
    fn live_controller_stays_alive() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "ctrl-1").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file, 1000).unwrap();

        let liveness = MockLiveness::all(Liveness::Live);
        let kills = gc.tick_at(&reg, &liveness, 5000);
        assert!(kills.is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));
        let tracked = gc.tracked();
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].controller.as_deref(), Some("ctrl-1"));
        assert_eq!(tracked[0].missing_since, None);

        let _ = reg.kill(&job_id, &Caller::Console);
    }

    #[test]
    fn absent_below_grace_then_returns_resets_missing_since() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "ctrl-1").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file, 1000).unwrap();

        // First absence at t=2000 sets missing_since=Some(2000).
        let absent = MockLiveness::all(Liveness::Absent);
        assert!(gc.tick_at(&reg, &absent, 2000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, Some(2000));

        // Still below grace at t=3799 (1799s < 1800s).
        assert!(gc.tick_at(&reg, &absent, 3799).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        // Controller returns at t=3799 -> resets missing_since to None.
        let live = MockLiveness::all(Liveness::Live);
        assert!(gc.tick_at(&reg, &live, 3799).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, None);

        // Absent again at t=4000 -> starts fresh timer at 4000, not 2000.
        assert!(gc.tick_at(&reg, &absent, 4000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, Some(4000));
        assert!(gc.tick_at(&reg, &absent, 5799).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        let _ = reg.kill(&job_id, &Caller::Console);
    }

    #[test]
    fn absent_past_grace_kills_and_dirty_worktree_survives() {
        let reg = make_registry();
        let base = reg.dir();
        let repo = base.join("repo");
        let wt_root = base.join("wt-root");
        init_git_repo(&repo);

        let worktrees = WorktreeManager::new(base.clone(), Some(wt_root), base.clone());
        let created = worktrees.create(&repo, "claude").unwrap();
        let wt_path = created.worktree_path.clone();

        // Dirty the worktree so the reaper must preserve it after GC kills the job.
        std::fs::write(wt_path.join("wip.txt"), "uncommitted work\n").unwrap();

        let job_id = spawn_sleeper(&reg, &wt_path);
        worktrees.register(job_id.0.clone(), created).unwrap();

        let gc = PuppetGc::new(
            base,
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "hub::ctrl-gone").unwrap();
        gc.register_at(job_id.0.clone(), ctrl_file.clone(), 1000)
            .unwrap();

        let absent = MockLiveness::all(Liveness::Absent);
        assert!(gc.tick_at(&reg, &absent, 2000).is_empty());
        let kills = gc.tick_at(&reg, &absent, 3800);
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].job_id, job_id.0);
        assert_eq!(kills[0].controller.as_deref(), Some("hub::ctrl-gone"));
        assert_eq!(kills[0].absent_secs, 1800);
        assert!(gc.tracked().is_empty());
        assert!(!ctrl_file.exists());

        let _ = reg.wait(&job_id);
        assert_ne!(reg.status_of(&job_id), Some(JobStatus::Running));

        // Worktree reaper preserves dirty worktree.
        let outcomes = worktrees.reap(&reg);
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], ReapOutcome::Kept(_)));
        assert!(wt_path.join("wip.txt").exists());
    }

    #[test]
    fn controller_takeover_resets_missing_since() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "ctrl-old").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file.clone(), 1000)
            .unwrap();

        let liveness = MockLiveness::all(Liveness::Absent).with("ctrl-new", Liveness::Live);
        assert!(gc.tick_at(&reg, &liveness, 2000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, Some(2000));

        // Takeover: controller file now names ctrl-new.
        std::fs::write(&ctrl_file, "ctrl-new").unwrap();
        assert!(gc.tick_at(&reg, &liveness, 3900).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));
        let tracked = gc.tracked();
        assert_eq!(tracked[0].controller.as_deref(), Some("ctrl-new"));
        assert_eq!(tracked[0].missing_since, None);

        // Even if ctrl-new is also Absent immediately, timer resets to the new tick time.
        std::fs::write(&ctrl_file, "ctrl-third").unwrap();
        let all_absent = MockLiveness::all(Liveness::Absent);
        assert!(gc.tick_at(&reg, &all_absent, 4000).is_empty());
        assert_eq!(gc.tracked()[0].controller.as_deref(), Some("ctrl-third"));
        assert_eq!(gc.tracked()[0].missing_since, Some(4000));

        let _ = reg.kill(&job_id, &Caller::Console);
    }

    #[test]
    fn never_paired_killed_after_unpaired_grace() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file, 1000).unwrap();

        let liveness = MockLiveness::all(Liveness::Unknown);
        assert!(gc.tick_at(&reg, &liveness, 1599).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        let kills = gc.tick_at(&reg, &liveness, 1600);
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].job_id, job_id.0);
        assert_eq!(kills[0].controller, None);
        assert_eq!(kills[0].absent_secs, 600);
        assert!(gc.tracked().is_empty());
        let _ = reg.wait(&job_id);
        assert_ne!(reg.status_of(&job_id), Some(JobStatus::Running));
    }

    /// implements: 0d505789e49721bb84971f8439603433d16efe380c372c7f271c39fed640338f
    #[test]
    fn pooled_unpaired_survives_normal_grace_but_expires_at_twenty_hours() {
        let reg = make_registry();
        let gc = PuppetGc::new(reg.dir(), GcConfig::default());
        let ctrl_file = gc.allocate_controller_file().unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_pooled_at(job_id.0.clone(), ctrl_file, 1000)
            .unwrap();

        let liveness = MockLiveness::all(Liveness::Unknown);
        assert!(gc.tick_at(&reg, &liveness, 1600).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));
        assert!(gc.tick_at(&reg, &liveness, 72_999).is_empty());
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        let kills = gc.tick_at(&reg, &liveness, 73_000);
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].job_id, job_id.0);
        assert!(gc.tracked().is_empty());
    }

    #[test]
    fn unknown_never_advances_timer_or_kills() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
            },
        );
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "hub::ctrl-1").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file, 1000).unwrap();

        // Unknown while missing_since is None -> stays None, never kills.
        let unknown = MockLiveness::all(Liveness::Unknown);
        assert!(gc.tick_at(&reg, &unknown, 10_000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, None);
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        // Absent sets missing_since=10_000, then Unknown far past grace -> still never kills.
        let absent = MockLiveness::all(Liveness::Absent);
        assert!(gc.tick_at(&reg, &absent, 10_000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, Some(10_000));
        assert!(gc.tick_at(&reg, &unknown, 50_000).is_empty());
        assert_eq!(gc.tracked()[0].missing_since, Some(10_000));
        assert_eq!(reg.status_of(&job_id), Some(JobStatus::Running));

        let _ = reg.kill(&job_id, &Caller::Console);
    }

    #[test]
    fn reload_persists_state_across_restart() {
        let reg = make_registry();
        let config = GcConfig {
            grace_secs: 1800,
            unpaired_grace_secs: 600,
                pool_idle_grace_secs: 20 * 60 * 60,
        };
        let gc1 = PuppetGc::new(reg.dir(), config);
        let ctrl_file = gc1.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "ctrl-persisted").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc1.register_at(job_id.0.clone(), ctrl_file.clone(), 1000)
            .unwrap();

        let absent = MockLiveness::all(Liveness::Absent);
        assert!(gc1.tick_at(&reg, &absent, 2500).is_empty());

        // Fresh PuppetGc instance reloads puppet-gc.json.
        let gc2 = PuppetGc::new(reg.dir(), config);
        let tracked = gc2.tracked();
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].job_id, job_id.0);
        assert_eq!(tracked[0].controller_file, ctrl_file);
        assert_eq!(tracked[0].controller.as_deref(), Some("ctrl-persisted"));
        assert_eq!(tracked[0].spawned_at, 1000);
        assert_eq!(tracked[0].missing_since, Some(2500));

        // Past grace on the reloaded instance kills cleanly.
        let kills = gc2.tick_at(&reg, &absent, 4300);
        assert_eq!(kills.len(), 1);
        assert!(gc2.tracked().is_empty());
        let _ = reg.wait(&job_id);
    }

    #[test]
    fn manual_release_drops_out_of_tracking_cleanly() {
        let reg = make_registry();
        let gc = PuppetGc::new(reg.dir(), GcConfig::default());
        let ctrl_file = gc.allocate_controller_file().unwrap();
        std::fs::write(&ctrl_file, "ctrl-1").unwrap();
        let job_id = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(job_id.0.clone(), ctrl_file.clone(), 1000)
            .unwrap();
        assert!(gc.has_live_tracked(&reg));

        // Simulate /kudo-puppet-release -> job_kill.
        reg.kill(&job_id, &Caller::Console).unwrap();
        let _ = reg.wait(&job_id);
        assert!(!gc.has_live_tracked(&reg));

        let kills = gc.tick_at(&reg, &MockLiveness::all(Liveness::Absent), 5000);
        assert!(kills.is_empty());
        assert!(gc.tracked().is_empty());
        assert!(!ctrl_file.exists());
    }

    #[test]
    fn zero_grace_disables_gc_kills() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 0,
                unpaired_grace_secs: 0,
                pool_idle_grace_secs: 0,
            },
        );
        let f_unpaired = gc.allocate_controller_file().unwrap();
        let j_unpaired = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(j_unpaired.0.clone(), f_unpaired, 1000)
            .unwrap();

        let f_paired = gc.allocate_controller_file().unwrap();
        std::fs::write(&f_paired, "ctrl-gone").unwrap();
        let j_paired = spawn_sleeper(&reg, &reg.dir());
        gc.register_at(j_paired.0.clone(), f_paired, 1000).unwrap();

        let absent = MockLiveness::all(Liveness::Absent);
        assert!(gc.tick_at(&reg, &absent, 100_000).is_empty());
        assert_eq!(reg.status_of(&j_unpaired), Some(JobStatus::Running));
        assert_eq!(reg.status_of(&j_paired), Some(JobStatus::Running));

        let _ = reg.kill(&j_unpaired, &Caller::Console);
        let _ = reg.kill(&j_paired, &Caller::Console);
    }

    #[test]
    fn hub_snapshot_handles_local_and_peer_reachability() {
        let sessions = vec![
            make_session("local-live", "yolo"),
            make_session("hub::peer-live", "hub::mbp"),
        ];
        let topology = TopologySnapshot {
            nodes: vec![
                NodeInfo {
                    node: NodeId("yolo".into()),
                    links: vec![LinkInfo {
                        link: LinkLabel::stable(),
                        connectors: vec![],
                    }],
                },
                NodeInfo {
                    node: NodeId("hub::mbp".into()),
                    links: vec![LinkInfo {
                        link: LinkLabel::stable(),
                        connectors: vec![],
                    }],
                },
                NodeInfo {
                    node: NodeId("office::workstation".into()),
                    links: vec![LinkInfo {
                        link: LinkLabel::stable(),
                        connectors: vec![],
                    }],
                },
            ],
        };
        let snap = HubSnapshot::from_hub(&sessions, &topology);
        assert_eq!(snap.check("local-live"), Liveness::Live);
        assert_eq!(snap.check("local-gone"), Liveness::Absent);
        assert_eq!(snap.check("hub::peer-live"), Liveness::Live);
        assert_eq!(snap.check("hub::peer-gone"), Liveness::Absent);
        assert_eq!(snap.check("office::other-gone"), Liveness::Absent);
        // Peer `downpeer` has neither nodes nor sessions -> Unknown, not Absent.
        assert_eq!(snap.check("downpeer::ctrl-1"), Liveness::Unknown);

        assert_eq!(
            HubSnapshot::Unavailable.check("local-gone"),
            Liveness::Unknown
        );
    }
}
