//! Core batch orchestration engine: fan-out, Gate 1 verify + retry, serialized fan-in, cleanup.
//!
//! implements: 547d87ddd3facb35bc112c6a85fc4c1057151906d716a4080cc490b5215ca0b3@547d87ddd3facb35bc112c6a85fc4c1057151906d716a4080cc490b5215ca0b3
//! implements: ee44798e5dace4c6445e95b8812f91f143d10fd4cfd4a1ca4c06728609064330@ee44798e5dace4c6445e95b8812f91f143d10fd4cfd4a1ca4c06728609064330
//! implements: edc7359100f9cc242c9879bba237e4ef51eb4ef5ea96d194ac60b293bd06c57d@edc7359100f9cc242c9879bba237e4ef51eb4ef5ea96d194ac60b293bd06c57d
//! implements: 1bebcb3c18d799af8c8ae1ce57829a3d95adc5928042fa509ccef797c059d0c4@1bebcb3c18d799af8c8ae1ce57829a3d95adc5928042fa509ccef797c059d0c4

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kudo_context::{Claim, ContextId, ContextStore, Established, Now, Submission};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Semaphore, watch};

use crate::queue::{QueueCounts, parse_and_validate_payload, queue_counts};
use crate::spec::{JobSpec, WorkerSpec};
use crate::template;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Handle to one claimed/spawned puppet session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PuppetHandle {
    pub target: String,
    pub code: String,
    pub job: String,
    pub node: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub pooled: bool,
    pub owner: Option<String>,
}

/// Output of one Gate 1 verification or fan-in integration command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutcome {
    pub fn ok(&self) -> bool {
        self.exit_code == 0
    }

    pub fn combined_excerpt(&self, max_chars: usize) -> String {
        let mut combined = String::new();
        if !self.stdout.trim().is_empty() {
            combined.push_str(self.stdout.trim());
        }
        if !self.stderr.trim().is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(self.stderr.trim());
        }
        if combined.chars().count() > max_chars {
            let truncated: String = combined.chars().take(max_chars).collect();
            format!("{truncated}…")
        } else {
            combined
        }
    }
}

/// Abstraction over puppet claim/prompt/release so the engine is deterministically testable.
pub trait PuppetDriver: Send + Sync {
    fn acquire<'a>(&'a self, worker: &'a WorkerSpec) -> BoxFuture<'a, Result<PuppetHandle, String>>;

    fn prompt<'a>(
        &'a self,
        handle: &'a PuppetHandle,
        seq: u64,
        prompt: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, String>>;

    fn release<'a>(&'a self, handle: &'a PuppetHandle) -> BoxFuture<'a, Result<(), String>>;
}

/// Abstraction over running Gate 1 `verify` and fan-in `integrate` commands.
pub trait CommandRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        node: Option<&'a str>,
        cwd: Option<&'a str>,
        argv: &'a [String],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<CommandOutcome, String>>;
}

/// Atomic JSON status snapshot written to `--status-file` for `job_read`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerStatus {
    pub spec_name: String,
    pub context_id: String,
    pub updated_at: Now,
    pub queue: QueueCounts,
    pub active_items: Vec<String>,
    pub succeeded: usize,
    pub failed: usize,
    #[serde(default)]
    pub post_batch_runs: usize,
    #[serde(default)]
    pub last_post_batch_ok: Option<bool>,
}

/// Summary returned by a `--once` drain run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSummary {
    pub succeeded: usize,
    pub failed: usize,
    pub post_batch_runs: usize,
}

struct SharedState {
    spec: JobSpec,
    context_id: ContextId,
    store: Mutex<ContextStore>,
    integrate_lock: Mutex<()>,
    status_file: Option<PathBuf>,
    tracker: Mutex<Tracker>,
    puppet: Arc<dyn PuppetDriver>,
    cmd: Arc<dyn CommandRunner>,
}

#[derive(Default)]
struct Tracker {
    active: Vec<String>,
    succeeded: usize,
    failed: usize,
    succeeded_since_post_batch: usize,
    post_batch_runs: usize,
    last_post_batch_ok: Option<bool>,
}

fn unix_now() -> Now {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Run the job spec against `store` in `--once` (drain until no ready items)
/// or continuous service mode (until `shutdown` becomes `true`).
pub async fn run_engine(
    spec: JobSpec,
    context_id: ContextId,
    store: ContextStore,
    puppet: Arc<dyn PuppetDriver>,
    cmd: Arc<dyn CommandRunner>,
    status_file: Option<PathBuf>,
    once: bool,
) -> Result<RunSummary, String> {
    let (_tx, rx) = watch::channel(false);
    run_engine_with_shutdown(spec, context_id, store, puppet, cmd, status_file, once, rx).await
}

/// Same as [`run_engine`], with an explicit graceful-shutdown watch channel.
#[allow(clippy::too_many_arguments)]
pub async fn run_engine_with_shutdown(
    spec: JobSpec,
    context_id: ContextId,
    store: ContextStore,
    puppet: Arc<dyn PuppetDriver>,
    cmd: Arc<dyn CommandRunner>,
    status_file: Option<PathBuf>,
    once: bool,
    mut shutdown: watch::Receiver<bool>,
) -> Result<RunSummary, String> {
    let concurrency = spec.concurrency;
    let poll_interval = Duration::from_secs(spec.poll_interval_secs.max(1));
    let shared = Arc::new(SharedState {
        spec,
        context_id,
        store: Mutex::new(store),
        integrate_lock: Mutex::new(()),
        status_file,
        tracker: Mutex::new(Tracker::default()),
        puppet,
        cmd,
    });

    let sem = Arc::new(Semaphore::new(concurrency));
    let mut handles = Vec::new();
    let mut lease_counter: u64 = 0;

    write_status(&shared).await;

    loop {
        if *shutdown.borrow() {
            break;
        }

        let permit = tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
                continue;
            }
            acquired = Arc::clone(&sem).acquire_owned() => {
                acquired.map_err(|err| format!("semaphore closed: {err}"))?
            }
        };

        if *shutdown.borrow() {
            drop(permit);
            break;
        }

        let now = unix_now();
        lease_counter += 1;
        let lease_id = format!("runner-{}-{lease_counter}", shared.spec.name);

        let maybe_claim = {
            let store = shared.store.lock().await;
            store
                .pull(
                    &shared.context_id,
                    &lease_id,
                    now,
                    shared.spec.claim_ttl_secs,
                )
                .map_err(|err| format!("context pull failed: {err}"))?
        };

        let Some(claim) = maybe_claim else {
            drop(permit);
            // Drain finished handles and trigger post_batch when idle & >=1 succeeded.
            let mut joined = Vec::new();
            std::mem::swap(&mut joined, &mut handles);
            for h in joined {
                let _ = h.await;
            }
            let has_more = {
                let store = shared.store.lock().await;
                store
                    .has_ready(&shared.context_id, unix_now())
                    .map_err(|err| format!("context has_ready failed: {err}"))?
            };
            if !has_more {
                maybe_run_post_batch(&shared).await;
                if once {
                    break;
                }
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(poll_interval) => {}
                }
            }
            continue;
        };

        let state = Arc::clone(&shared);
        let item_id = claim.item.id.0.clone();
        {
            let mut tr = state.tracker.lock().await;
            tr.active.push(item_id.clone());
        }
        write_status(&state).await;

        let handle = tokio::spawn(async move {
            let ok = process_claim(Arc::clone(&state), claim).await;
            {
                let mut tr = state.tracker.lock().await;
                tr.active.retain(|id| id != &item_id);
                if ok {
                    tr.succeeded += 1;
                    tr.succeeded_since_post_batch += 1;
                } else {
                    tr.failed += 1;
                }
            }
            write_status(&state).await;
            drop(permit);
        });
        handles.push(handle);
    }

    for h in handles {
        let _ = h.await;
    }
    maybe_run_post_batch(&shared).await;
    write_status(&shared).await;

    let tr = shared.tracker.lock().await;
    Ok(RunSummary {
        succeeded: tr.succeeded,
        failed: tr.failed,
        post_batch_runs: tr.post_batch_runs,
    })
}

async fn maybe_run_post_batch(state: &SharedState) {
    let Some(post_batch) = &state.spec.post_batch else {
        return;
    };
    let should_run = {
        let tr = state.tracker.lock().await;
        tr.active.is_empty() && tr.succeeded_since_post_batch > 0
    };
    if !should_run {
        return;
    }
    let _guard = state.integrate_lock.lock().await;
    let timeout = Duration::from_secs(post_batch.timeout_secs);
    let outcome = state
        .cmd
        .run(
            post_batch.node.as_deref(),
            post_batch.cwd.as_deref(),
            &post_batch.argv,
            timeout,
        )
        .await;
    let ok = matches!(&outcome, Ok(res) if res.ok());
    if !ok {
        let msg = match outcome {
            Ok(res) => format!(
                "post_batch failed (exit {}): {}",
                res.exit_code,
                res.combined_excerpt(400)
            ),
            Err(err) => format!("post_batch error: {err}"),
        };
        let store = state.store.lock().await;
        let _ = store.file_inbox(
            &state.context_id,
            &format!("runner-{}-post-batch", state.spec.name),
            &truncate(&msg, 180),
            Some(&msg),
            unix_now(),
        );
    }
    {
        let mut tr = state.tracker.lock().await;
        tr.succeeded_since_post_batch = 0;
        tr.post_batch_runs += 1;
        tr.last_post_batch_ok = Some(ok);
    }
    write_status(state).await;
}

async fn process_claim(state: Arc<SharedState>, claim: Claim) -> bool {
    let item_id = claim.item.id.0.clone();
    let mut vars = match parse_and_validate_payload(&state.spec, &claim.item.ask) {
        Ok(v) => v,
        Err(err) => {
            record_failure(&state, &claim, &format!("payload error: {err}")).await;
            return false;
        }
    };
    vars.insert("item_id".into(), item_id.clone());
    vars.insert("attempt".into(), claim.attempt.to_string());
    vars.insert("prev_error".into(), String::new());
    vars.insert("reply_file".into(), String::new());

    let max_acquire = state.spec.acquire_retries.saturating_add(1);
    let mut handle_opt: Option<PuppetHandle> = None;
    let mut last_acquire_err = String::new();
    for attempt in 1..=max_acquire {
        match state.puppet.acquire(&state.spec.worker).await {
            Ok(h) => {
                handle_opt = Some(h);
                break;
            }
            Err(err) => {
                last_acquire_err = err;
                if attempt < max_acquire {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    }
    let Some(handle) = handle_opt else {
        record_failure(
            &state,
            &claim,
            &format!("puppet acquire failed after {max_acquire} attempt(s): {last_acquire_err}"),
        )
        .await;
        return false;
    };

    let worktree_val = handle
        .worktree
        .clone()
        .unwrap_or_else(|| state.spec.worker.cwd.clone());
    let branch_val = handle.branch.clone().unwrap_or_default();
    vars.insert("worktree".into(), worktree_val.clone());
    vars.insert("branch".into(), branch_val);

    let mut temp_replies: Vec<PathBuf> = Vec::new();
    let outcome = run_item_with_puppet(&state, &claim, &handle, &mut vars, &mut temp_replies).await;

    // Guaranteed cleanup on every exit path (spec: kudo::runner::puppet-lifecycle).
    let _ = state.puppet.release(&handle).await;
    for path in temp_replies {
        let _ = std::fs::remove_file(path);
    }

    match outcome {
        Ok(summary_log) => {
            let now = unix_now();
            let store = state.store.lock().await;
            let head = store
                .head(&state.context_id)
                .map(|h| h.body)
                .unwrap_or_default();
            let submission = Submission {
                head,
                log: summary_log,
                established: vec![Established {
                    claim: format!("item {item_id} completed via kudo-runner"),
                    evidence: vec![format!("puppet:{}", handle.target)],
                }],
                ..Submission::default()
            };
            match store.submit(&claim.id, &submission, now) {
                Ok(_) => true,
                Err(err) => {
                    let _ = store.file_inbox(
                        &state.context_id,
                        &claim.lease,
                        &format!("submit failed for {item_id}: {err}"),
                        None,
                        now,
                    );
                    let _ = store.release(&claim.id, now);
                    false
                }
            }
        }
        Err(reason) => {
            record_failure(&state, &claim, &reason).await;
            false
        }
    }
}

async fn run_item_with_puppet(
    state: &SharedState,
    claim: &Claim,
    handle: &PuppetHandle,
    vars: &mut BTreeMap<String, String>,
    temp_replies: &mut Vec<PathBuf>,
) -> Result<String, String> {
    let reply_timeout = Duration::from_secs(state.spec.reply_timeout_secs);
    let max_attempts = state.spec.max_retries.saturating_add(1);
    let mut last_reply = String::new();

    for try_num in 1..=max_attempts {
        vars.insert("attempt".into(), try_num.to_string());
        let prompt = if try_num == 1 {
            template::render(&state.spec.worker.prompt_template, vars)
                .map_err(|err| format!("prompt render error: {err}"))?
        } else {
            template::render(state.spec.retry_template(), vars)
                .map_err(|err| format!("retry prompt render error: {err}"))?
        };

        last_reply = state
            .puppet
            .prompt(handle, u64::from(try_num), &prompt, reply_timeout)
            .await
            .map_err(|err| format!("puppet prompt #{try_num} failed: {err}"))?;

        let reply_path = std::env::temp_dir().join(format!(
            "kudo-runner-reply-{}-{}-{try_num}.txt",
            std::process::id(),
            claim.item.id.0
        ));
        std::fs::write(&reply_path, &last_reply)
            .map_err(|err| format!("failed to write reply file {}: {err}", reply_path.display()))?;
        vars.insert("reply_file".into(), reply_path.display().to_string());
        temp_replies.push(reply_path);

        let Some(verify) = &state.spec.verify else {
            break;
        };

        let argv = template::render_argv(&verify.argv, vars)
            .map_err(|err| format!("verify argv render error: {err}"))?;
        let verify_cwd = if verify.node.is_some() {
            verify
                .cwd
                .as_deref()
                .or(handle.worktree.as_deref())
                .or(Some(state.spec.worker.cwd.as_str()))
        } else {
            verify.cwd.as_deref()
        };
        let verify_timeout = Duration::from_secs(verify.timeout_secs);

        let verify_res = state
            .cmd
            .run(verify.node.as_deref(), verify_cwd, &argv, verify_timeout)
            .await;

        match verify_res {
            Ok(out) if out.ok() => {
                break;
            }
            Ok(out) => {
                let excerpt = out.combined_excerpt(1500);
                vars.insert("prev_error".into(), excerpt.clone());
                if try_num == max_attempts {
                    return Err(format!(
                        "Gate 1 verify failed after {max_attempts} attempt(s) (exit {}): {excerpt}",
                        out.exit_code
                    ));
                }
            }
            Err(err) => {
                vars.insert("prev_error".into(), err.clone());
                if try_num == max_attempts {
                    return Err(format!(
                        "Gate 1 verify error after {max_attempts} attempt(s): {err}"
                    ));
                }
            }
        }
    }

    // Serialized fan-in integration (spec: kudo::runner::serialized-integrate).
    if let Some(integrate) = &state.spec.integrate {
        let _guard = state.integrate_lock.lock().await;
        let argv = template::render_argv(&integrate.argv, vars)
            .map_err(|err| format!("integrate argv render error: {err}"))?;
        let timeout = Duration::from_secs(integrate.timeout_secs);
        let out = state
            .cmd
            .run(
                integrate.node.as_deref(),
                integrate.cwd.as_deref(),
                &argv,
                timeout,
            )
            .await
            .map_err(|err| format!("integrate command error: {err}"))?;
        if !out.ok() {
            return Err(format!(
                "integrate failed (exit {}): {}",
                out.exit_code,
                out.combined_excerpt(1500)
            ));
        }
    }

    Ok(format!(
        "kudo-runner completed item {} via puppet {} (reply: {})",
        claim.item.id.0,
        handle.target,
        truncate(&last_reply, 240)
    ))
}

async fn record_failure(state: &SharedState, claim: &Claim, reason: &str) {
    let now = unix_now();
    let store = state.store.lock().await;
    let _ = store.file_inbox(
        &state.context_id,
        &claim.lease,
        &format!(
            "kudo-runner failed item {}: {}",
            claim.item.id.0,
            truncate(reason, 180)
        ),
        Some(reason),
        now,
    );
    // Settle the claim as a failed submission (preserving the current head and
    // recording the failure in `gaps` + `log`) so neither `--once` nor a
    // restarted service spin-loops on an item that exhausted its retry budget.
    let head = store
        .head(&state.context_id)
        .map(|h| h.body)
        .unwrap_or_default();
    let failed_sub = Submission {
        head,
        log: format!("FAILED item {}: {reason}", claim.item.id.0),
        gaps: vec![reason.to_owned()],
        ..Submission::default()
    };
    if store.submit(&claim.id, &failed_sub, now).is_err() {
        let _ = store.release(&claim.id, now);
    }
}

async fn write_status(state: &SharedState) {
    let Some(path) = &state.status_file else {
        return;
    };
    let now = unix_now();
    let counts = {
        let store = state.store.lock().await;
        queue_counts(&store, &state.context_id, now).unwrap_or(QueueCounts {
            ready: 0,
            waiting: 0,
            not_yet_due: 0,
            submitted: 0,
        })
    };
    let (active_items, succeeded, failed, post_batch_runs, last_post_batch_ok) = {
        let tr = state.tracker.lock().await;
        (
            tr.active.clone(),
            tr.succeeded,
            tr.failed,
            tr.post_batch_runs,
            tr.last_post_batch_ok,
        )
    };
    let status = RunnerStatus {
        spec_name: state.spec.name.clone(),
        context_id: state.context_id.0.clone(),
        updated_at: now,
        queue: counts,
        active_items,
        succeeded,
        failed,
        post_batch_runs,
        last_post_batch_ok,
    };
    let _ = write_json_atomic(path, &status);
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn truncate(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() > max_chars {
        let cut: String = trimmed.chars().take(max_chars).collect();
        format!("{cut}…")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::queue::{enqueue_item, resolve_or_create_context};

    struct FakePuppet {
        acquired: AtomicUsize,
        released: AtomicUsize,
        prompts: Mutex<Vec<(String, u64, String)>>,
    }

    impl FakePuppet {
        fn new() -> Self {
            Self {
                acquired: AtomicUsize::new(0),
                released: AtomicUsize::new(0),
                prompts: Mutex::new(Vec::new()),
            }
        }
    }

    impl PuppetDriver for FakePuppet {
        fn acquire<'a>(
            &'a self,
            worker: &'a WorkerSpec,
        ) -> BoxFuture<'a, Result<PuppetHandle, String>> {
            Box::pin(async move {
                let n = self.acquired.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(PuppetHandle {
                    target: format!("puppet-{n}"),
                    code: "123456".into(),
                    job: format!("job-{n}"),
                    node: worker.node.clone(),
                    worktree: Some(format!("/tmp/wt-{n}")),
                    branch: Some(format!("kudo/wt-{n}")),
                    pooled: true,
                    owner: Some("/tmp/pool".into()),
                })
            })
        }

        fn prompt<'a>(
            &'a self,
            handle: &'a PuppetHandle,
            seq: u64,
            prompt: &'a str,
            _timeout: Duration,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move {
                self.prompts
                    .lock()
                    .await
                    .push((handle.target.clone(), seq, prompt.to_owned()));
                Ok(format!("done #{seq}"))
            })
        }

        fn release<'a>(&'a self, _handle: &'a PuppetHandle) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.released.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    struct FakeCmd {
        verify_fail_once: bool,
        verify_always_fail: bool,
        verify_calls: AtomicUsize,
        integrate_active: AtomicUsize,
        integrate_max_concurrent: AtomicUsize,
        integrate_calls: AtomicUsize,
    }

    impl FakeCmd {
        fn new(verify_fail_once: bool, verify_always_fail: bool) -> Self {
            Self {
                verify_fail_once,
                verify_always_fail,
                verify_calls: AtomicUsize::new(0),
                integrate_active: AtomicUsize::new(0),
                integrate_max_concurrent: AtomicUsize::new(0),
                integrate_calls: AtomicUsize::new(0),
            }
        }
    }

    impl CommandRunner for FakeCmd {
        fn run<'a>(
            &'a self,
            _node: Option<&'a str>,
            _cwd: Option<&'a str>,
            argv: &'a [String],
            _timeout: Duration,
        ) -> BoxFuture<'a, Result<CommandOutcome, String>> {
            Box::pin(async move {
                let first = argv.first().map(String::as_str).unwrap_or("");
                if first == "verify-cmd" {
                    let call = self.verify_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if self.verify_always_fail || (self.verify_fail_once && call == 1) {
                        return Ok(CommandOutcome {
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: "bar 4 beat sum mismatch".into(),
                        });
                    }
                    return Ok(CommandOutcome {
                        exit_code: 0,
                        stdout: "0 error(s), 0 warning(s)".into(),
                        stderr: String::new(),
                    });
                }
                if first == "integrate-cmd" {
                    let cur = self.integrate_active.fetch_add(1, Ordering::SeqCst) + 1;
                    self.integrate_max_concurrent
                        .fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    self.integrate_active.fetch_sub(1, Ordering::SeqCst);
                    self.integrate_calls.fetch_add(1, Ordering::SeqCst);
                    return Ok(CommandOutcome {
                        exit_code: 0,
                        stdout: "integrated".into(),
                        stderr: String::new(),
                    });
                }
                Ok(CommandOutcome {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            })
        }
    }

    fn test_spec(concurrency: usize, max_retries: u32) -> Result<JobSpec, Box<dyn std::error::Error>> {
        let raw = format!(
            r#"
name "test-songs"
context "test-songs-ctx"
concurrency {concurrency}
max_retries {max_retries}
worker {{
  node "edger::yolo"
  variant "claude"
  cwd "/tmp/repo"
  worktree true
  prompt_template "Convert {{{{slug}}}}"
}}
verify {{
  argv ("verify-cmd" "{{{{slug}}}}")
}}
integrate {{
  argv ("integrate-cmd" "{{{{worktree}}}}" "{{{{slug}}}}")
}}
"#
        );
        Ok(JobSpec::parse(&raw)?)
    }

    #[tokio::test]
    async fn gate_one_retries_in_place_and_serializes_integrate()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = test_spec(3, 2)?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;

        for slug in ["song_a", "song_b", "song_c"] {
            let _ = enqueue_item(
                &store,
                &ctx,
                &spec,
                &format!(r#"{{"slug":"{slug}"}}"#),
                &[],
                None,
                1000,
            )?;
        }

        let puppet = Arc::new(FakePuppet::new());
        let cmd = Arc::new(FakeCmd::new(true, false));
        let status_path = dir.path().join("runner-status.json");

        let summary = run_engine(
            spec,
            ctx,
            store,
            Arc::clone(&puppet) as Arc<dyn PuppetDriver>,
            Arc::clone(&cmd) as Arc<dyn CommandRunner>,
            Some(status_path.clone()),
            true,
        )
        .await?;

        assert_eq!(
            summary,
            RunSummary {
                succeeded: 3,
                failed: 0,
                post_batch_runs: 0,
            }
        );
        assert_eq!(puppet.acquired.load(Ordering::SeqCst), 3);
        assert_eq!(puppet.released.load(Ordering::SeqCst), 3);
        // 1st verify failed once -> retried in-place -> 4 total verify calls, 3 integrates.
        assert_eq!(cmd.verify_calls.load(Ordering::SeqCst), 4);
        assert_eq!(cmd.integrate_calls.load(Ordering::SeqCst), 3);
        // Serialized integrate lock guarantees max concurrency == 1.
        assert_eq!(cmd.integrate_max_concurrent.load(Ordering::SeqCst), 1);
        // Retry prompt carried verifier stderr.
        let prompts = puppet.prompts.lock().await;
        assert!(prompts.iter().any(|(_, seq, body)| *seq == 2 && body.contains("bar 4 beat sum mismatch")));
        // Status file was written atomically.
        let status: RunnerStatus = serde_json::from_slice(&std::fs::read(&status_path)?)?;
        assert_eq!(status.succeeded, 3);
        assert_eq!(status.failed, 0);
        Ok(())
    }

    #[tokio::test]
    async fn gate_one_exhaustion_releases_puppet_and_records_inbox()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = test_spec(1, 1)?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;

        let _ = enqueue_item(&store, &ctx, &spec, r#"{"slug":"broken_song"}"#, &[], None, 1000)?;

        let puppet = Arc::new(FakePuppet::new());
        let cmd = Arc::new(FakeCmd::new(false, true));

        let summary = run_engine(
            spec,
            ctx.clone(),
            store,
            Arc::clone(&puppet) as Arc<dyn PuppetDriver>,
            Arc::clone(&cmd) as Arc<dyn CommandRunner>,
            None,
            true,
        )
        .await?;

        assert_eq!(
            summary,
            RunSummary {
                succeeded: 0,
                failed: 1,
                post_batch_runs: 0,
            }
        );
        assert_eq!(puppet.acquired.load(Ordering::SeqCst), 1);
        assert_eq!(puppet.released.load(Ordering::SeqCst), 1);
        assert_eq!(cmd.integrate_calls.load(Ordering::SeqCst), 0);

        let reopened = ContextStore::open(dir.path())?;
        let inbox = reopened.inbox(&ctx)?;
        assert_eq!(inbox.len(), 1);
        assert!(inbox[0].line.contains("kudo-runner failed item"));
        Ok(())
    }

    struct FlakyAcquirePuppet {
        fail_first: AtomicUsize,
        acquired: AtomicUsize,
        released: AtomicUsize,
    }

    impl PuppetDriver for FlakyAcquirePuppet {
        fn acquire<'a>(
            &'a self,
            worker: &'a WorkerSpec,
        ) -> BoxFuture<'a, Result<PuppetHandle, String>> {
            Box::pin(async move {
                if self
                    .fail_first
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                    .is_ok()
                {
                    return Err("timeout: puppet job did not acknowledge pairing within 90s".into());
                }
                let n = self.acquired.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(PuppetHandle {
                    target: format!("flaky-{n}"),
                    code: "111111".into(),
                    job: format!("job-{n}"),
                    node: worker.node.clone(),
                    worktree: None,
                    branch: None,
                    pooled: false,
                    owner: None,
                })
            })
        }

        fn prompt<'a>(
            &'a self,
            _handle: &'a PuppetHandle,
            _seq: u64,
            _prompt: &'a str,
            _timeout: Duration,
        ) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move { Ok("ok".into()) })
        }

        fn release<'a>(&'a self, _handle: &'a PuppetHandle) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                self.released.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn retries_transient_acquire_and_runs_post_batch_once()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = JobSpec::parse(
            r#"
name "post-batch-test"
context "post-batch-ctx"
concurrency 2
acquire_retries 1
worker {
  node "edger::yolo"
  variant "claude"
  cwd "/tmp"
  prompt_template "Convert {{slug}}"
}
post_batch {
  argv ("rebuild-cmd")
}
"#,
        )?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;
        let _ = enqueue_item(&store, &ctx, &spec, r#"{"slug":"s1"}"#, &[], None, 1000)?;
        let _ = enqueue_item(&store, &ctx, &spec, r#"{"slug":"s2"}"#, &[], None, 1000)?;

        let puppet = Arc::new(FlakyAcquirePuppet {
            fail_first: AtomicUsize::new(1),
            acquired: AtomicUsize::new(0),
            released: AtomicUsize::new(0),
        });
        let cmd = Arc::new(FakeCmd::new(false, false));

        let summary = run_engine(
            spec,
            ctx,
            store,
            Arc::clone(&puppet) as Arc<dyn PuppetDriver>,
            Arc::clone(&cmd) as Arc<dyn CommandRunner>,
            None,
            true,
        )
        .await?;

        assert_eq!(
            summary,
            RunSummary {
                succeeded: 2,
                failed: 0,
                post_batch_runs: 1,
            }
        );
        assert_eq!(puppet.acquired.load(Ordering::SeqCst), 2);
        assert_eq!(puppet.released.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[tokio::test]
    async fn graceful_shutdown_exits_service_mode_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = test_spec(1, 0)?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;
        let puppet = Arc::new(FakePuppet::new());
        let cmd = Arc::new(FakeCmd::new(false, false));
        let (tx, rx) = watch::channel(false);

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(true);
        });

        let summary = run_engine_with_shutdown(
            spec,
            ctx,
            store,
            puppet,
            cmd,
            None,
            false,
            rx,
        )
        .await?;
        assert_eq!(
            summary,
            RunSummary {
                succeeded: 0,
                failed: 0,
                post_batch_runs: 0,
            }
        );
        Ok(())
    }
}
