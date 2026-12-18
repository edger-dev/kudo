//! Worktree-isolated puppet spawning, exit reaping, and report-only orphan scanning.
//!
//! implements: 94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e@94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e
//! implements: 7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97@7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use moco_job::{JobId, JobRegistry};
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc: Vec<crate::puppet_gc::GcEntry>,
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
        let initial = load_tracker(&state_dir).unwrap_or_default();
        Self {
            state_dir,
            root,
            allowed_root,
            tracker: Mutex::new(initial),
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

    fn validate_root(&self) -> Result<PathBuf, String> {
        let Some(raw_root) = &self.root else {
            return Err(format!(
                "worktree: true refused — {WORKTREE_ROOT_ENV} is not set on this node"
            ));
        };
        std::fs::create_dir_all(raw_root)
            .map_err(|e| format!("cannot create worktree root {}: {e}", raw_root.display()))?;
        let canonical_root = std::fs::canonicalize(raw_root).map_err(|e| {
            format!(
                "cannot canonicalize worktree root {}: {e}",
                raw_root.display()
            )
        })?;
        let canonical_allowed = std::fs::canonicalize(&self.allowed_root).map_err(|e| {
            format!(
                "cannot canonicalize allowed root {}: {e}",
                self.allowed_root.display()
            )
        })?;
        if !canonical_root.starts_with(&canonical_allowed) {
            return Err(format!(
                "worktree root {} is outside allowed root {}",
                canonical_root.display(),
                canonical_allowed.display()
            ));
        }
        Ok(canonical_root)
    }

    /// Derive `<root>/<repo>-<variant>-<hex>` and branch `puppet/<hex>` from
    /// `source_cwd`'s `HEAD`, and create the git worktree.
    pub fn create(&self, source_cwd: &Path, variant: &str) -> Result<CreatedWorktree, String> {
        let canonical_root = self.validate_root()?;
        let canonical_source = std::fs::canonicalize(source_cwd).map_err(|e| {
            format!(
                "cannot canonicalize source cwd {}: {e}",
                source_cwd.display()
            )
        })?;

        // Confirm `source_cwd` is a git repository and capture HEAD as base_sha.
        let base_sha =
            git_output(&canonical_source, &["rev-parse", "--verify", "HEAD"]).map_err(|e| {
                format!(
                    "cwd {} is not a git repository with a valid HEAD: {e}",
                    canonical_source.display()
                )
            })?;

        let repo_name = canonical_source
            .file_name()
            .and_then(|s| s.to_str())
            .map(sanitize_slug)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "repo".to_owned());
        let variant_slug = {
            let s = sanitize_slug(variant);
            if s.is_empty() { "puppet".to_owned() } else { s }
        };
        let hex = short_hex()?;
        let worktree_path = canonical_root.join(format!("{repo_name}-{variant_slug}-{hex}"));
        let branch = format!("puppet/{hex}");

        let output = Command::new("git")
            .arg("-C")
            .arg(&canonical_source)
            .args(["worktree", "add", "-b", &branch])
            .arg(&worktree_path)
            .arg("HEAD")
            .output()
            .map_err(|e| format!("cannot run git worktree add: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "git worktree add failed for {}: {}",
                canonical_source.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let canonical_wt = std::fs::canonicalize(&worktree_path).unwrap_or(worktree_path);
        Ok(CreatedWorktree {
            source_cwd: canonical_source,
            worktree_path: canonical_wt,
            branch,
            base_sha,
        })
    }

    /// Record a started job's worktree and persist atomically.
    pub fn register(&self, job_id: String, created: CreatedWorktree) -> Result<(), String> {
        let mut guard = self
            .tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active.push(WorktreeRecord {
            job_id,
            source_cwd: created.source_cwd,
            worktree_path: created.worktree_path,
            branch: created.branch,
            base_sha: created.base_sha,
        });
        save_tracker_atomic(&self.state_dir, &guard)
    }

    /// Best-effort safe rollback if `registry.start` fails before the job runs.
    /// Never uses `--force` or `-D`.
    pub fn rollback_unstarted(&self, created: &CreatedWorktree) {
        let _ = remove_worktree_and_branch(
            &created.source_cwd,
            &created.worktree_path,
            &created.branch,
        );
    }

    /// Check tracked worktrees against `registry`; reap clean, zero-commit exited
    /// jobs and preserve dirty, committed, or unclear ones.
    pub fn reap(&self, registry: &JobRegistry) -> Vec<ReapOutcome> {
        let mut guard = self
            .tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut still_active = Vec::with_capacity(guard.active.len());
        let mut outcomes = Vec::new();
        let mut changed = false;

        let active = std::mem::take(&mut guard.active);
        for rec in active {
            let live = registry
                .status_of(&JobId(rec.job_id.clone()))
                .is_some_and(|status| !status.is_terminal());
            if live {
                still_active.push(rec);
                continue;
            }
            changed = true;
            match evaluate_and_reap(&rec) {
                ReapOutcome::Removed {
                    job_id,
                    worktree_path,
                    branch,
                } => {
                    eprintln!(
                        "puppet-worktree: removed clean worktree {} (branch {branch}) for exited job {job_id}",
                        worktree_path.display()
                    );
                    outcomes.push(ReapOutcome::Removed {
                        job_id,
                        worktree_path,
                        branch,
                    });
                }
                ReapOutcome::Kept(kept) => {
                    eprintln!(
                        "puppet-worktree: kept worktree {} (branch {}) for exited job {}: {}",
                        kept.worktree_path.display(),
                        kept.branch,
                        kept.job_id,
                        kept.reason
                    );
                    guard.kept.push(kept.clone());
                    outcomes.push(ReapOutcome::Kept(kept));
                }
            }
        }

        guard.active = still_active;
        if changed && let Err(e) = save_tracker_atomic(&self.state_dir, &guard) {
            eprintln!("puppet-worktree: failed to persist tracker: {e}");
        }
        outcomes
    }

    /// Report-only scan of directories under `KUDO_NODE_WORKTREE_ROOT` that have
    /// no live tracked job, plus `git worktree prune` on known source repos.
    /// Never auto-deletes any worktree or branch.
    pub fn orphans(
        &self,
        registry: &JobRegistry,
        extra_repos: &[PathBuf],
    ) -> Result<OrphansReply, String> {
        let guard = self
            .tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut repos: BTreeSet<PathBuf> = extra_repos.iter().cloned().collect();
        let mut live_paths: BTreeSet<PathBuf> = BTreeSet::new();
        for rec in &guard.active {
            repos.insert(rec.source_cwd.clone());
            let live = registry
                .status_of(&JobId(rec.job_id.clone()))
                .is_some_and(|status| !status.is_terminal());
            if live {
                live_paths.insert(
                    std::fs::canonicalize(&rec.worktree_path)
                        .unwrap_or_else(|_| rec.worktree_path.clone()),
                );
            }
        }
        for kept in &guard.kept {
            repos.insert(kept.source_cwd.clone());
        }

        for repo in &repos {
            if repo.is_dir() {
                let _ = Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(["worktree", "prune"])
                    .output();
            }
        }

        let kept = guard.kept.clone();
        drop(guard);

        let Some(raw_root) = &self.root else {
            return Ok(OrphansReply {
                root: None,
                orphans: Vec::new(),
                kept,
                gc: Vec::new(),
            });
        };
        if !raw_root.is_dir() {
            return Ok(OrphansReply {
                root: Some(raw_root.clone()),
                orphans: Vec::new(),
                kept,
                gc: Vec::new(),
            });
        }
        let canonical_root = std::fs::canonicalize(raw_root).unwrap_or_else(|_| raw_root.clone());

        let mut orphans = Vec::new();
        let entries = std::fs::read_dir(&canonical_root).map_err(|e| {
            format!(
                "cannot read worktree root {}: {e}",
                canonical_root.display()
            )
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let canonical = std::fs::canonicalize(&path).unwrap_or(path);
            if live_paths.contains(&canonical) {
                continue;
            }
            let branch = git_output(&canonical, &["rev-parse", "--abbrev-ref", "HEAD"]).ok();
            let (dirty, reason) = match check_worktree_clean(&canonical) {
                Ok(CleanStatus::Clean) => (false, "no live job (clean)".to_owned()),
                Ok(CleanStatus::OnlyClaudeLocalSettings) => (
                    false,
                    "no live job (clean except .claude/settings.local.json)".to_owned(),
                ),
                Ok(CleanStatus::Dirty(detail)) => (true, format!("no live job ({detail})")),
                Err(err) => (true, format!("no live job (status unclear: {err})")),
            };
            orphans.push(OrphanWorktree {
                path: canonical,
                branch,
                dirty,
                reason,
            });
        }
        orphans.sort_by(|a, b| a.path.cmp(&b.path));

        Ok(OrphansReply {
            root: Some(canonical_root),
            orphans,
            kept,
            gc: Vec::new(),
        })
    }
}

enum CleanStatus {
    Clean,
    OnlyClaudeLocalSettings,
    Dirty(String),
}

fn check_worktree_clean(wt: &Path) -> Result<CleanStatus, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["status", "--porcelain=v1", "-uall"])
        .output()
        .map_err(|e| format!("cannot run git status: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut saw_claude_local = false;
    let mut dirty_lines = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        // Only ignore the exact untracked path `.claude/settings.local.json`.
        if line == format!("?? {CLAUDE_LOCAL_SETTINGS_REL}") {
            saw_claude_local = true;
        } else {
            dirty_lines.push(line.to_owned());
        }
    }
    if !dirty_lines.is_empty() {
        let preview = dirty_lines
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(CleanStatus::Dirty(format!(
            "dirty working tree ({} item(s): {preview})",
            dirty_lines.len()
        )));
    }
    if saw_claude_local {
        Ok(CleanStatus::OnlyClaudeLocalSettings)
    } else {
        Ok(CleanStatus::Clean)
    }
}

fn evaluate_and_reap(rec: &WorktreeRecord) -> ReapOutcome {
    let keep = |reason: String| {
        ReapOutcome::Kept(KeptWorktree {
            job_id: rec.job_id.clone(),
            source_cwd: rec.source_cwd.clone(),
            worktree_path: rec.worktree_path.clone(),
            branch: rec.branch.clone(),
            reason,
        })
    };

    if !rec.worktree_path.exists() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&rec.source_cwd)
            .args(["worktree", "prune"])
            .output();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&rec.source_cwd)
            .args(["branch", "-d", &rec.branch])
            .output();
        return ReapOutcome::Removed {
            job_id: rec.job_id.clone(),
            worktree_path: rec.worktree_path.clone(),
            branch: rec.branch.clone(),
        };
    }

    let clean_status = match check_worktree_clean(&rec.worktree_path) {
        Ok(CleanStatus::Dirty(detail)) => return keep(detail),
        Ok(status) => status,
        Err(err) => return keep(format!("git status check unclear: {err}")),
    };

    let range = format!("{}..HEAD", rec.base_sha);
    let ahead_str = match git_output(&rec.worktree_path, &["rev-list", "--count", &range]) {
        Ok(s) => s,
        Err(err) => return keep(format!("git rev-list check unclear: {err}")),
    };
    let ahead: u64 = match ahead_str.parse() {
        Ok(n) => n,
        Err(_) => {
            return keep(format!("git rev-list count unparseable ({ahead_str:?})"));
        }
    };
    if ahead > 0 {
        return keep(format!("{ahead} commit(s) beyond base {}", rec.base_sha));
    }

    // If the sole untracked file is the exact `.claude/settings.local.json` hook
    // file, remove only that file (and `.claude` if now empty) so `git worktree
    // remove` without `--force` succeeds cleanly.
    if matches!(clean_status, CleanStatus::OnlyClaudeLocalSettings) {
        let hook_file = rec.worktree_path.join(CLAUDE_LOCAL_SETTINGS_REL);
        if let Err(e) = std::fs::remove_file(&hook_file) {
            return keep(format!(
                "cannot remove {CLAUDE_LOCAL_SETTINGS_REL} before reaping: {e}"
            ));
        }
        if let Some(claude_dir) = hook_file.parent() {
            let _ = std::fs::remove_dir(claude_dir);
        }
    }

    if let Err(err) = remove_worktree_and_branch(&rec.source_cwd, &rec.worktree_path, &rec.branch) {
        return keep(err);
    }

    ReapOutcome::Removed {
        job_id: rec.job_id.clone(),
        worktree_path: rec.worktree_path.clone(),
        branch: rec.branch.clone(),
    }
}

/// Remove a clean worktree (`git worktree remove`, NEVER `--force`) and delete
/// its branch (`git branch -d`, NEVER `-D`).
fn remove_worktree_and_branch(
    source_cwd: &Path,
    worktree_path: &Path,
    branch: &str,
) -> Result<(), String> {
    let wt_out = Command::new("git")
        .arg("-C")
        .arg(source_cwd)
        .args(["worktree", "remove"])
        .arg(worktree_path)
        .output()
        .map_err(|e| format!("cannot run git worktree remove: {e}"))?;
    if !wt_out.status.success() {
        return Err(format!(
            "git worktree remove refused: {}",
            String::from_utf8_lossy(&wt_out.stderr).trim()
        ));
    }
    let br_out = Command::new("git")
        .arg("-C")
        .arg(source_cwd)
        .args(["branch", "-d", branch])
        .output()
        .map_err(|e| format!("cannot run git branch -d: {e}"))?;
    if !br_out.status.success() {
        return Err(format!(
            "git branch -d {branch} refused: {}",
            String::from_utf8_lossy(&br_out.stderr).trim()
        ));
    }
    Ok(())
}

fn git_output(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

fn short_hex() -> Result<String, String> {
    let lease =
        kudo_agent::new_lease_id().map_err(|e| format!("cannot generate worktree suffix: {e}"))?;
    let hex: String = lease
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect();
    if hex.len() < 8 {
        return Err(format!("unexpected lease id format: {lease:?}"));
    }
    Ok(hex)
}

fn load_tracker(state_dir: &Path) -> Option<TrackerState> {
    let path = state_dir.join(TRACKER_FILE);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_tracker_atomic(state_dir: &Path, state: &TrackerState) -> Result<(), String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create state dir {}: {e}", state_dir.display()))?;
    let mut json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("cannot serialize worktree tracker: {e}"))?;
    json.push('\n');
    let suffix = short_hex().unwrap_or_else(|_| "tmp".to_owned());
    let tmp = state_dir.join(format!("{TRACKER_FILE}.{suffix}.tmp"));
    let final_path = state_dir.join(TRACKER_FILE);
    std::fs::write(&tmp, json.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!(
            "cannot rename {} -> {}: {e}",
            tmp.display(),
            final_path.display()
        )
    })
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
        assert!(
            created
                .worktree_path
                .starts_with(std::fs::canonicalize(&wt_root).unwrap())
        );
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
        git(
            &committed_wt.worktree_path,
            &["commit", "-m", "puppet work"],
        );
        let j2 = reg
            .start(JobRequest::new(
                ["true"],
                committed_wt.worktree_path.clone(),
            ))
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
        let report = mgr.orphans(&reg, std::slice::from_ref(&repo)).unwrap();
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
            .start(JobRequest::new(["sleep", "30"], wt1.worktree_path.clone()))
            .unwrap();
        let j2 = reg
            .start(JobRequest::new(["sleep", "30"], wt2.worktree_path.clone()))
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
