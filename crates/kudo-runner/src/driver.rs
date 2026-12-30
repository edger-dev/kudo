//! Live `HubClient` + `puppet_pool::claim` driver and local/remote command runner.
//!
//! implements: edc7359100f9cc242c9879bba237e4ef51eb4ef5ea96d194ac60b293bd06c57d@edc7359100f9cc242c9879bba237e4ef51eb4ef5ea96d194ac60b293bd06c57d

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kudo_agent::SessionMailbox;
use kudo_shim::hub::HubClient;
use kudo_shim::jobs::{self, DEFAULT_JOB_CONNECTOR};
use kudo_shim::puppet;
use kudo_shim::puppet_pool::{self, PoolKey};
use kudo_shim::puppet_spawn;
use kudo_shim::route::Target;
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::engine::{BoxFuture, CommandOutcome, CommandRunner, PuppetDriver, PuppetHandle};
use crate::spec::WorkerSpec;

/// Live puppet driver talking to the Kudo hub via `kudo-shim`.
pub struct HubPuppetDriver {
    hub: Arc<HubClient>,
    mailbox_parent: PathBuf,
    driver_session: String,
    pool_dir: PathBuf,
    spawn_timeout: Duration,
    acquire_lock: Mutex<()>,
}

impl HubPuppetDriver {
    pub fn new(
        hub: Arc<HubClient>,
        mailbox_parent: PathBuf,
        driver_session: String,
    ) -> Self {
        Self {
            hub,
            mailbox_parent,
            driver_session,
            pool_dir: puppet_pool::default_dir(),
            spawn_timeout: Duration::from_secs(90),
            acquire_lock: Mutex::new(()),
        }
    }
}

impl PuppetDriver for HubPuppetDriver {
    fn acquire<'a>(&'a self, worker: &'a WorkerSpec) -> BoxFuture<'a, Result<PuppetHandle, String>> {
        Box::pin(async move {
            let _guard = self.acquire_lock.lock().await;
            let key = PoolKey {
                node: worker.node.clone(),
                variant: worker.variant.clone(),
                cwd: worker.cwd.clone(),
                worktree: worker.worktree,
            };
            let spawned = puppet_pool::claim(
                &self.hub,
                &self.mailbox_parent,
                &self.pool_dir,
                &key,
                self.spawn_timeout,
            )
            .await
            .map_err(|err| err.to_string())?;

            Ok(PuppetHandle {
                target: spawned.target,
                code: spawned.code,
                job: spawned.job,
                node: spawned.node,
                worktree: spawned.worktree,
                branch: spawned.branch,
                pooled: spawned.pooled,
                owner: spawned.owner,
            })
        })
    }

    fn prompt<'a>(
        &'a self,
        handle: &'a PuppetHandle,
        seq: u64,
        prompt: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let nonce = kudo_agent::new_lease_id().map_err(|err| err.to_string())?;
            let msg_id = format!("runner-{nonce}-{}-{seq}", handle.target);
            let body = format!("PUPPET {} #{seq}: {prompt}", handle.code);

            self.hub
                .send_session(handle.target.clone(), msg_id, body)
                .await
                .map_err(|err| err.to_string())?;

            let mailbox = SessionMailbox::new(&self.mailbox_parent, &self.driver_session);
            let deadline = Instant::now() + timeout;
            let reply_prefix = format!("PUPPET REPLY #{seq}:");

            while Instant::now() < deadline {
                let messages = mailbox.take().map_err(|err| err.to_string())?;
                let mut keep = Vec::new();
                let mut found: Option<String> = None;

                for msg in messages {
                    let from_target = msg.from.id == handle.target
                        || msg
                            .from
                            .id
                            .rsplit_once("::")
                            .is_some_and(|(_, id)| id == handle.target);
                    if from_target && found.is_none() {
                        if let Some(rest) = msg.body.strip_prefix(&reply_prefix) {
                            found = Some(rest.trim().to_owned());
                            continue;
                        }
                        if msg.body.trim() == "PUPPET BYE" {
                            if !keep.is_empty() {
                                let _ = mailbox.put_back(&keep);
                            }
                            return Err(format!(
                                "puppet {} sent PUPPET BYE before replying to #{seq}",
                                handle.target
                            ));
                        }
                    }
                    keep.push(msg);
                }

                if !keep.is_empty() {
                    let _ = mailbox.put_back(&keep);
                }
                if let Some(reply) = found {
                    return Ok(reply);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }

            Err(format!(
                "timed out after {}s waiting for PUPPET REPLY #{seq} from {}",
                timeout.as_secs(),
                handle.target
            ))
        })
    }

    fn release<'a>(&'a self, handle: &'a PuppetHandle) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let nonce = kudo_agent::new_lease_id().unwrap_or_else(|_| "quit".into());
            let quit_id = format!("runner-quit-{nonce}-{}", handle.target);
            let quit_body = format!("PUPPET {} QUIT", handle.code);
            let _ = self
                .hub
                .send_session(handle.target.clone(), quit_id, quit_body)
                .await;

            // Kill/release the underlying job using its recorded owner.
            let _ = puppet_spawn::kill_with_owner(
                &self.hub,
                &handle.node,
                &handle.job,
                handle.owner.as_deref(),
            )
            .await;

            // Clear peer state from the driver's puppet state file.
            if let Some(mut state) = puppet::load(&self.mailbox_parent, &self.driver_session) {
                let _ = state.remove_peer(&handle.target);
                if state.peers.is_empty() {
                    puppet::disable(&self.mailbox_parent, &self.driver_session);
                } else {
                    let _ = puppet::save(&self.mailbox_parent, &self.driver_session, &state);
                }
            }
            Ok(())
        })
    }
}

/// Command runner that executes locally via `tokio::process::Command` when
/// `node` is `None`, or on a remote Kudo node via `jobs-0` (`job_start_adhoc` + `job_wait`).
pub struct LocalAndNodeCommandRunner {
    hub: Option<Arc<HubClient>>,
}

impl LocalAndNodeCommandRunner {
    pub fn new(hub: Option<Arc<HubClient>>) -> Self {
        Self { hub }
    }
}

impl CommandRunner for LocalAndNodeCommandRunner {
    fn run<'a>(
        &'a self,
        node: Option<&'a str>,
        cwd: Option<&'a str>,
        argv: &'a [String],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<CommandOutcome, String>> {
        Box::pin(async move {
            let Some((program, args)) = argv.split_first() else {
                return Err("empty command argv".into());
            };

            if let Some(node_name) = node {
                let Some(hub) = &self.hub else {
                    return Err(format!(
                        "remote command on node `{node_name}` requires a hub connection"
                    ));
                };
                return run_remote_job(hub, node_name, cwd, argv, timeout).await;
            }

            let mut cmd = Command::new(program);
            cmd.args(args);
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            let output = tokio::time::timeout(timeout, cmd.output())
                .await
                .map_err(|_| format!("local command `{program}` timed out after {}s", timeout.as_secs()))?
                .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;

            Ok(CommandOutcome {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

async fn run_remote_job(
    hub: &HubClient,
    node_name: &str,
    cwd: Option<&str>,
    argv: &[String],
    timeout: Duration,
) -> Result<CommandOutcome, String> {
    let target = Target::node(node_name);
    let deadline_ms = u64::try_from(timeout.as_millis()).unwrap_or(0);
    let started = jobs::start_gated(
        hub,
        target.clone(),
        DEFAULT_JOB_CONNECTOR,
        moco_job::wire::StartRequest {
            argv: argv.to_vec(),
            cwd: cwd.map(str::to_owned).unwrap_or_else(|| "/".into()),
            deadline_ms,
            caller: jobs::session_caller(),
            env: vec![],
            human_view: moco_job::lens::HumanView::Logs,
        },
    )
    .await
    .map_err(|err| format!("remote job start on {node_name} failed: {err}"))?;

    let waited = jobs::wait_for(
        hub,
        target.clone(),
        DEFAULT_JOB_CONNECTOR,
        &started.id,
        timeout,
        Duration::from_millis(250),
    )
    .await
    .map_err(|err| format!("remote job wait on {node_name} failed: {err}"))?
    .ok_or_else(|| format!("remote job {} on {node_name} timed out", started.id))?;

    let tail = jobs::tail(
        hub,
        target,
        DEFAULT_JOB_CONNECTOR,
        moco_job::wire::TailRequest {
            id: started.id.clone(),
            offset: 0,
        },
    )
    .await
    .map(|t| String::from_utf8_lossy(&t.bytes).into_owned())
    .unwrap_or_default();

    let exit_code = match waited.status {
        moco_job::JobStatus::Done { code } => code,
        _ => -1,
    };
    Ok(CommandOutcome {
        exit_code,
        stdout: tail,
        stderr: String::new(),
    })
}
