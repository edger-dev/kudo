//! Worktree-isolated puppet spawning, exit reaping, and report-only orphan scanning.
//!
//! implements: 94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e@94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e
//! implements: 7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97@7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use moco_job::JobRegistry;
use serde::{Deserialize, Serialize};

/// Environment variable naming the directory under which puppet worktrees are created.
pub const WORKTREE_ROOT_ENV: &str = "KUDO_NODE_WORKTREE_ROOT";

/// File inside `<MOCO_DIR>` persisting tracked puppet worktrees.
pub const TRACKER_FILE: &str = "puppet-worktrees.json";

/// The sole untracked file ignored during cleanliness checks (written by Claude Code puppet hooks).
pub const CLAUDE_LOCAL_SETTINGS_REL: &str = ".claude/settings.local.json";

/// A newly created worktree before it is bound to a started job id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub source_cwd: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_sha: String,
}

/// Active worktree tracked for a spawned puppet job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeRecord {
    pub job_id: String,
    pub source_cwd: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_sha: String,
}

/// A worktree intentionally preserved on job exit (dirty, committed, or unclear check).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeptWorktree {
    pub job_id: String,
    pub source_cwd: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub reason: String,
}

/// Outcome of reaping one exited worktree job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReapOutcome {
    Removed {
        job_id: String,
        worktree_path: PathBuf,
        branch: String,
    },
    Kept(KeptWorktree),
}

/// One directory under `KUDO_NODE_WORKTREE_ROOT` with no live tracked job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OrphanWorktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub dirty: bool,
    pub reason: String,
}

/// Report-only orphan scan reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct OrphansReply {
    pub root: Option<PathBuf>,
    pub orphans: Vec<OrphanWorktree>,
    pub kept: Vec<KeptWorktree>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct TrackerState {
    #[serde(default)]
    active: Vec<WorktreeRecord>,
    #[serde(default)]
    kept: Vec<KeptWorktree>,
}

/// Manages puppet worktrees under `root`, persisted in `<state_dir>/puppet-worktrees.json`.
pub struct WorktreeManager {
    state_dir: PathBuf,
    root: Option<PathBuf>,
    allowed_root: PathBuf,
    tracker: Mutex<TrackerState>,
}

impl WorktreeManager {
    pub fn new(state_dir: PathBuf, root: Option<PathBuf>, allowed_root: PathBuf) -> Self {
        Self {
            state_dir,
            root,
            allowed_root,
            tracker: Mutex::new(TrackerState::default()),
        }
    }

    pub fn from_env(state_dir: PathBuf, allowed_root: PathBuf) -> Self {
        let root = std::env::var(WORKTREE_ROOT_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from);
        Self::new(state_dir, root, allowed_root)
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn create(&self, _source_cwd: &Path, _variant: &str) -> Result<CreatedWorktree, String> {
        let _ = (&self.state_dir, &self.root, &self.allowed_root, &self.tracker);
        Err("worktree creation not implemented".to_owned())
    }

    pub fn register(&self, _job_id: String, _created: CreatedWorktree) -> Result<(), String> {
        Err("worktree registration not implemented".to_owned())
    }

    pub fn rollback_unstarted(&self, _created: &CreatedWorktree) {}

    pub fn reap(&self, _registry: &JobRegistry) -> Vec<ReapOutcome> {
        Vec::new()
    }

    pub fn orphans(&self, _registry: &JobRegistry, _extra_repos: &[PathBuf]) -> Result<OrphansReply, String> {
        Ok(OrphansReply::default())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use std::process::Command;

    use moco_job::{JobRequest, NodePolicy, RuleSet, SeedConfig};

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {:?} in {} failed: {}",
            args,
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.email", "test@kudo.dev"]);
        git(dir, &["config", "user.name", "Kudo Test"]);
        std::fs::write(dir.join("README.md"), "initial\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", "init"]);
    }

    fn test_registry(allowed_root: &Path) -> JobRegistry {
        let seed = RuleSet::from_seed(SeedConfig {
            allow: vec![vec!["true".into()], vec!["sleep".into(), "30".into()]],
            deny: vec![],
        });
        JobRegistry::with_policy(NodePolicy::new(seed, allowed_root)).unwrap()
    }

    #[test]
    fn refuses_when_worktree_root_is_unset_or_outside_allowed_root() {
        let reg = test_registry(Path::new("/"));
        let base = reg.dir();
        let repo = base.join("repo");
        init_repo(&repo);

        let unset = WorktreeManager::new(base.clone(), None, base.clone());
        let err = unset.create(&repo, "codex").unwrap_err();
        assert!(err.contains(WORKTREE_ROOT_ENV), "{err}");

        let allowed = base.join("allowed");
        let outside = base.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let bad = WorktreeManager::new(base.clone(), Some(outside), allowed);
        let err = bad.create(&repo, "codex").unwrap_err();
        assert!(err.contains("allowed"), "{err}");
    }

    #[test]
    fn refuses_non_git_cwd() {
        let reg = test_registry(Path::new("/"));
        let base = reg.dir();
        let not_a_repo = base.join("plain-dir");
        let wt_root = base.join("wt");
        std::fs::create_dir_all(&not_a_repo).unwrap();

        let mgr = WorktreeManager::new(base.clone(), Some(wt_root), base.clone());
        let err = mgr.create(&not_a_repo, "codex").unwrap_err();
        assert!(err.to_lowercase().contains("git"), "{err}");
    }

    #[test]
    fn creates_isolated_worktree_and_reaps_clean_exited_job() {
        let reg = test_registry(Path::new("/"));
        let base = reg.dir();
        let repo = base.join("myrepo");
        let wt_root = base.join("wt");
        init_repo(&repo);

        let mgr = WorktreeManager::new(base.clone(), Some(wt_root.clone()), base.clone());
        let created = mgr.create(&repo, "claude").unwrap();
        assert!(created.worktree_path.starts_with(std::fs::canonicalize(&wt_root).unwrap()));
        assert!(
            created
                .worktree_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("myrepo-claude-")
        );
        assert!(created.branch.starts_with("puppet/"));
        assert!(created.worktree_path.join("README.md").exists());

        // Add only the exact untracked .claude/settings.local.json hook file.
        let claude_dir = created.worktree_path.join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(claude_dir.join("settings.local.json"), "{}\n").unwrap();

        let job_id = reg
            .start(JobRequest::new(["true"], created.worktree_path.clone()))
            .unwrap();
        reg.wait(&job_id).unwrap();
        mgr.register(job_id.0.clone(), created.clone()).unwrap();

        // Tracker persisted on disk — a reloaded manager still sees and reaps it.
        let reloaded = WorktreeManager::new(base.clone(), Some(wt_root), base.clone());
        let outcomes = reloaded.reap(&reg);
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], ReapOutcome::Removed { .. }));
        assert!(!created.worktree_path.exists());
        let branches = git(&repo, &["branch", "--list", &created.branch]);
        assert!(branches.is_empty(), "branch should be deleted: {branches}");
    }

    #[test]
    fn dirty_or_committed_worktree_survives_reap() {
        let reg = test_registry(Path::new("/"));
        let base = reg.dir();
        let repo = base.join("repo");
        let wt_root = base.join("wt");
        init_repo(&repo);

        let mgr = WorktreeManager::new(base.clone(), Some(wt_root.clone()), base.clone());

        // Case 1: dirty untracked file (not .claude/settings.local.json)
        let dirty_wt = mgr.create(&repo, "codex").unwrap();
        std::fs::write(dirty_wt.worktree_path.join("notes.txt"), "wip\n").unwrap();
        let j1 = reg
            .start(JobRequest::new(["true"], dirty_wt.worktree_path.clone()))
            .unwrap();
        reg.wait(&j1).unwrap();
        mgr.register(j1.0.clone(), dirty_wt.clone()).unwrap();

        // Case 2: clean working tree with a new commit on its branch
        let committed_wt = mgr.create(&repo, "codex").unwrap();
        std::fs::write(committed_wt.worktree_path.join("feature.txt"), "done\n").unwrap();
        git(&committed_wt.worktree_path, &["add", "feature.txt"]);
        git(&committed_wt.worktree_path, &["commit", "-m", "puppet work"]);
        let j2 = reg
            .start(JobRequest::new(["true"], committed_wt.worktree_path.clone()))
            .unwrap();
        reg.wait(&j2).unwrap();
        mgr.register(j2.0.clone(), committed_wt.clone()).unwrap();

        let outcomes = mgr.reap(&reg);
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| matches!(o, ReapOutcome::Kept(_))));
        assert!(dirty_wt.worktree_path.exists());
        assert!(committed_wt.worktree_path.exists());
        assert!(!git(&repo, &["branch", "--list", &dirty_wt.branch]).is_empty());
        assert!(!git(&repo, &["branch", "--list", &committed_wt.branch]).is_empty());

        // Orphan report lists both kept/exited worktrees without deleting them.
        let report = mgr.orphans(&reg, &[repo.clone()]).unwrap();
        assert_eq!(report.orphans.len(), 2);
        assert_eq!(report.kept.len(), 2);
        assert!(dirty_wt.worktree_path.exists());
        assert!(committed_wt.worktree_path.exists());
    }

    #[test]
    fn two_concurrent_worktrees_commit_independently_and_killing_one_leaves_other_running() {
        let reg = test_registry(Path::new("/"));
        let base = reg.dir();
        let repo = base.join("repo");
        let wt_root = base.join("wt");
        init_repo(&repo);

        let mgr = WorktreeManager::new(base.clone(), Some(wt_root), base.clone());
        let wt1 = mgr.create(&repo, "claude").unwrap();
        let wt2 = mgr.create(&repo, "codex").unwrap();
        assert_ne!(wt1.worktree_path, wt2.worktree_path);
        assert_ne!(wt1.branch, wt2.branch);

        let j1 = reg
            .start(JobRequest::new(
                ["sleep", "30"],
                wt1.worktree_path.clone(),
            ))
            .unwrap();
        let j2 = reg
            .start(JobRequest::new(
                ["sleep", "30"],
                wt2.worktree_path.clone(),
            ))
            .unwrap();
        mgr.register(j1.0.clone(), wt1.clone()).unwrap();
        mgr.register(j2.0.clone(), wt2.clone()).unwrap();

        // Each puppet commits independently on its own branch.
        std::fs::write(wt1.worktree_path.join("a.txt"), "from 1\n").unwrap();
        git(&wt1.worktree_path, &["add", "a.txt"]);
        git(&wt1.worktree_path, &["commit", "-m", "commit 1"]);

        std::fs::write(wt2.worktree_path.join("b.txt"), "from 2\n").unwrap();
        git(&wt2.worktree_path, &["add", "b.txt"]);
        git(&wt2.worktree_path, &["commit", "-m", "commit 2"]);

        assert!(!wt1.worktree_path.join("b.txt").exists());
        assert!(!wt2.worktree_path.join("a.txt").exists());
        assert!(!repo.join("a.txt").exists());
        assert!(!repo.join("b.txt").exists());

        // Kill j1; j2 remains running and untouched.
        reg.kill(&j1, &moco_job::Caller::Console).unwrap();
        let _ = reg.wait(&j1);
        let outcomes = mgr.reap(&reg);
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], ReapOutcome::Kept(_)));
        assert!(!reg.status_of(&j2).unwrap().is_terminal());

        // Clean up j2 so no background sleep leaks.
        reg.kill(&j2, &moco_job::Caller::Console).unwrap();
        let _ = reg.wait(&j2);
    }
}
