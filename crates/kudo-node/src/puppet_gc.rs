//! Node-side garbage collection for spawned puppets whose controller session
//! has disappeared past a configurable grace period (or never paired).
//!
//! implements: 325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf@325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf
//! implements: b8d444e65d9c4437c5daf25d3fb0af669c87423744a4cea6aea416371964d56a@b8d444e65d9c4437c5daf25d3fb0af669c87423744a4cea6aea416371964d56a

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use hub_protocol::SessionInfo;
use hub_protocol::discovery::TopologySnapshot;
use moco_job::JobRegistry;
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

/// Default grace period for a paired controller disappearing (30 minutes).
pub const DEFAULT_GC_GRACE_SECS: u64 = 1800;

/// Default grace period for a spawned puppet that never pairs (10 minutes).
pub const DEFAULT_UNPAIRED_GRACE_SECS: u64 = 600;

/// Polling cadence for puppet GC in the supervisor loop.
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 30;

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
    pub fn from_hub(_sessions: &[SessionInfo], _topology: &TopologySnapshot) -> Self {
        Self::Unavailable
    }
}

impl SessionLiveness for HubSnapshot {
    fn check(&self, _controller_id: &str) -> Liveness {
        Liveness::Unknown
    }
}

/// Configuration for puppet controller GC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcConfig {
    pub grace_secs: u64,
    pub unpaired_grace_secs: u64,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            grace_secs: DEFAULT_GC_GRACE_SECS,
            unpaired_grace_secs: DEFAULT_UNPAIRED_GRACE_SECS,
        }
    }
}

impl GcConfig {
    pub fn from_env() -> Self {
        Self::default()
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
}

/// Read-only view of puppet GC state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GcStatusReply {
    pub grace_secs: u64,
    pub unpaired_grace_secs: u64,
    pub tracked: Vec<GcEntry>,
}

/// Record of one GC kill performed on a tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcKill {
    pub job_id: String,
    pub controller: Option<String>,
    pub absent_secs: u64,
}

/// Tracks spawned puppet jobs and kills abandoned ones after grace expires.
pub struct PuppetGc {
    _state_dir: PathBuf,
    config: GcConfig,
    _entries: Mutex<Vec<GcEntry>>,
}

impl PuppetGc {
    pub fn new(state_dir: PathBuf, config: GcConfig) -> Self {
        Self {
            _state_dir: state_dir,
            config,
            _entries: Mutex::new(Vec::new()),
        }
    }

    pub fn from_env(state_dir: PathBuf) -> Self {
        Self::new(state_dir, GcConfig::from_env())
    }

    pub fn config(&self) -> GcConfig {
        self.config
    }

    pub fn allocate_controller_file(&self) -> Result<PathBuf, String> {
        Err("not implemented".to_owned())
    }

    pub fn register_at(
        &self,
        _job_id: String,
        _controller_file: PathBuf,
        _now: u64,
    ) -> Result<(), String> {
        Err("not implemented".to_owned())
    }

    pub fn register(&self, job_id: String, controller_file: PathBuf) -> Result<(), String> {
        self.register_at(job_id, controller_file, 0)
    }

    pub fn tracked(&self) -> Vec<GcEntry> {
        Vec::new()
    }

    pub fn status(&self) -> GcStatusReply {
        GcStatusReply {
            grace_secs: self.config.grace_secs,
            unpaired_grace_secs: self.config.unpaired_grace_secs,
            tracked: self.tracked(),
        }
    }

    pub fn has_live_tracked(&self, _registry: &JobRegistry) -> bool {
        false
    }

    pub fn tick_at(
        &self,
        _registry: &JobRegistry,
        _liveness: &dyn SessionLiveness,
        _now: u64,
    ) -> Vec<GcKill> {
        Vec::new()
    }

    pub fn tick(&self, registry: &JobRegistry, liveness: &dyn SessionLiveness) -> Vec<GcKill> {
        self.tick_at(registry, liveness, 0)
    }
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

    #[test]
    fn unknown_never_advances_timer_or_kills() {
        let reg = make_registry();
        let gc = PuppetGc::new(
            reg.dir(),
            GcConfig {
                grace_secs: 1800,
                unpaired_grace_secs: 600,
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

        assert_eq!(HubSnapshot::Unavailable.check("local-gone"), Liveness::Unknown);
    }
}
