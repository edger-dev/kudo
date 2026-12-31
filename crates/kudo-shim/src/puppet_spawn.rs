//! One bounded start/discover/pair operation for spawned puppets.
//!
//! implements: 53bec0e7e328968fe76a65c9c77c36cf5bbba241a5f14c9e6606fd8f1cec12d0

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::jobs::{self, DEFAULT_JOB_CONNECTOR};
use crate::puppet::Role;
use crate::puppets::{self, DEFAULT_PUPPETS_CONNECTOR, StartChoiceRequest};
use crate::route::Target;
use kudo_agent::puppet_ready::ReadyRecord;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub node: String,
    pub variant: String,
    pub cwd: String,
    pub worktree: bool,
    pub timeout: Duration,
    pub owner: Option<String>,
    pub pooled: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Spawned {
    pub target: String,
    pub code: String,
    pub job: String,
    pub node: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    /// Elapsed time from job start through authenticated `PUPPET OK`.
    pub ready_ms: u64,
    pub pooled: bool,
    pub owner: Option<String>,
}

fn error(text: impl Into<String>) -> ShimError {
    ShimError::Hub(text.into())
}

fn resolve_target(sessions: &[hub_protocol::SessionInfo], raw: &str) -> Option<String> {
    let mut matches = sessions.iter().filter(|session| {
        session.id == raw
            || session
                .id
                .rsplit_once("::")
                .is_some_and(|(_, id)| id == raw)
    });
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first.id.clone())
    }
}

fn caller_for(owner: Option<&str>) -> Result<moco_job::wire::WireCaller, ShimError> {
    match owner {
        Some(cwd) => Ok(moco_job::wire::WireCaller::Session {
            cwd: cwd.to_owned(),
        }),
        None => Ok(jobs::session_caller()),
    }
}

pub async fn start(hub: &HubClient, request: &SpawnRequest) -> Result<jobs::Started, ShimError> {
    if hub.session_info().is_none() {
        return Err(error("puppet spawn needs a registered driver session"));
    }
    let target_node = Target::node(&request.node);
    let choices =
        puppets::list_best_effort(hub, target_node.clone(), DEFAULT_PUPPETS_CONNECTOR).await?;
    let recipe = choices
        .recipes
        .iter()
        .find(|recipe| recipe.name == "puppet")
        .ok_or_else(|| error(format!("node {} has no puppet choice recipe", request.node)))?;
    let Some(argv) = recipe.variants.get(&request.variant) else {
        return Err(error(format!(
            "unknown variant {:?}; allowed: {}",
            request.variant,
            recipe
                .variants
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };
    if argv.is_empty() {
        return Err(error("the selected puppet variant has an empty argv"));
    }
    if !recipe.cwds.iter().any(|cwd| cwd == &request.cwd) {
        return Err(error(format!(
            "cwd {:?} is not allowed; allowed: {}",
            request.cwd,
            recipe.cwds.join(", ")
        )));
    }

    let caller_cwd = match &request.owner {
        Some(owner) => owner.clone(),
        None => std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
    };
    let reply = puppets::start(
        hub,
        target_node.clone(),
        DEFAULT_PUPPETS_CONNECTOR,
        &StartChoiceRequest {
            name: "puppet".into(),
            variant: Some(request.variant.clone()),
            cwd: Some(request.cwd.clone()),
            caller_cwd,
            worktree: request.worktree,
            pooled: request.pooled,
        },
    )
    .await?;
    let started = match jobs::probe_started(
        hub,
        target_node,
        DEFAULT_JOB_CONNECTOR,
        reply.id.clone(),
    )
    .await
    {
        Ok(started) => started,
        Err(error) => {
            let _ = kill_with_owner(hub, &request.node, &reply.id, request.owner.as_deref()).await;
            return Err(error);
        }
    };
    let mut started = jobs::Started {
        worktree: reply.worktree,
        branch: reply.branch,
        ..started
    };
    if started.waiting {
        return Err(error(format!(
            "pending approval: job {} needs approval in the console",
            started.id
        )));
    }
    if started.status.is_terminal() {
        return Err(error(format!(
            "spawn {}: job {}",
            jobs::status_word(&started.status),
            started.id
        )));
    }
    started.status = moco_job::JobStatus::Running;
    Ok(started)
}

pub async fn kill_with_owner(
    hub: &HubClient,
    node: &str,
    job: &str,
    owner: Option<&str>,
) -> Result<(), ShimError> {
    jobs::kill(
        hub,
        Target::node(node),
        DEFAULT_JOB_CONNECTOR,
        moco_job::wire::KillRequest {
            id: job.to_owned(),
            caller: caller_for(owner)?,
        },
    )
    .await
    .map(|_| ())
}

pub async fn wait_ready(
    hub: &HubClient,
    request: &SpawnRequest,
    started: &jobs::Started,
) -> Result<(ReadyRecord, String), ShimError> {
    let deadline = Instant::now() + request.timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(error(format!(
                "timeout: puppet job {} was not ready within {}s",
                started.id,
                request.timeout.as_secs()
            )));
        }
        let ready = puppets::ready(
            hub,
            Target::node(&request.node),
            DEFAULT_PUPPETS_CONNECTOR,
            started.id.clone(),
        )
        .await?
        .ready;
        if let Some(ready) = ready {
            let sessions = hub.sessions().await?;
            if let Some(target) = resolve_target(&sessions, &ready.session) {
                return Ok((ready, target));
            }
        }
        let status = jobs::tail(
            hub,
            Target::node(&request.node),
            DEFAULT_JOB_CONNECTOR,
            moco_job::wire::TailRequest {
                id: started.id.clone(),
                offset: u64::MAX,
            },
        )
        .await?
        .status;
        if status.is_terminal() {
            return Err(error(format!(
                "spawn exited before readiness: {}",
                jobs::status_word(&status)
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn spawn(
    hub: &HubClient,
    parent: &Path,
    request: SpawnRequest,
) -> Result<Spawned, ShimError> {
    let started_at = Instant::now();
    let driver = hub
        .session_info()
        .ok_or_else(|| error("puppet spawn needs a registered driver session"))?
        .id
        .clone();
    let started = start(hub, &request).await?;
    match pair(hub, parent, &driver, &request, &started, started_at, None).await {
        Ok(spawned) => Ok(spawned),
        Err(failure) => {
            kill_with_owner(hub, &request.node, &started.id, request.owner.as_deref()).await?;
            Err(failure)
        }
    }
}

pub async fn pair_existing(
    hub: &HubClient,
    parent: &Path,
    request: &SpawnRequest,
    started: &jobs::Started,
    ready: ReadyRecord,
    target: String,
) -> Result<Spawned, ShimError> {
    let driver = hub
        .session_info()
        .ok_or_else(|| error("puppet claim needs a registered driver session"))?
        .id
        .clone();
    pair(
        hub,
        parent,
        &driver,
        request,
        started,
        Instant::now(),
        Some((ready, target)),
    )
    .await
}

async fn pair(
    hub: &HubClient,
    parent: &Path,
    driver: &str,
    request: &SpawnRequest,
    started: &jobs::Started,
    started_at: Instant,
    preloaded: Option<(ReadyRecord, String)>,
) -> Result<Spawned, ShimError> {
    let _pairing = crate::puppet::pair_mailbox(parent, driver)
        .map_err(|e| error(format!("another puppet pairing is already active: {e}")))?;
    let previous = crate::puppet::load(parent, driver);
    let result = pair_inner(hub, parent, driver, request, started, started_at, preloaded).await;
    if result.is_err() {
        if let Some(state) = previous {
            let _ = crate::puppet::save(parent, driver, &state);
        } else {
            crate::puppet::disable(parent, driver);
        }
    }
    result
}

async fn pair_inner(
    hub: &HubClient,
    parent: &Path,
    driver: &str,
    request: &SpawnRequest,
    started: &jobs::Started,
    started_at: Instant,
    preloaded: Option<(ReadyRecord, String)>,
) -> Result<Spawned, ShimError> {
    if hub
        .session_info()
        .is_some_and(|info| info.harness == "claude")
    {
        let settings = std::env::current_dir()
            .unwrap_or_default()
            .join(".claude/settings.local.json");
        crate::puppet::install_puppet_hooks(&settings, None)
            .map_err(|e| error(format!("cannot install Claude wake hook: {e}")))?;
    }
    let mut state = match crate::puppet::load(parent, driver) {
        Some(state) if state.role.is_some_and(Role::is_drive) => state,
        Some(state) if state.role.is_some_and(Role::is_target) => {
            // A paired target adding drive keeps its inbound code, controller,
            // seq, started_seq, nonce and readiness; only drive is added.
            let state = state.with_drive_added();
            crate::puppet::save(parent, driver, &state)
                .map_err(|e| error(format!("cannot enable drive mode: {e}")))?;
            state
        }
        Some(_) => return Err(error("this session has no puppet capability")),
        None => crate::puppet::enable(parent, driver, Role::Drive, None)
            .map_err(|e| error(format!("cannot enable drive mode: {e}")))?,
    };
    let nonce = state
        .nonce
        .clone()
        .or_else(|| kudo_agent::new_lease_id().ok())
        .ok_or_else(|| error("cannot create a pairing nonce"))?;
    let (ready, target) = match preloaded {
        Some(ready) => ready,
        None => wait_ready(hub, request, started).await?,
    };
    let hello_id = format!("puppet-hello-{nonce}-{target}-1");
    state.record_peer(&target, Some(ready.code.clone()), Some(0));
    state.set_peer_spawn(
        &target,
        Some(started.id.clone()),
        Some(request.node.clone()),
    );
    state.set_peer_worktree(&target, started.worktree.clone(), started.branch.clone());
    state.set_peer_owner(&target, request.owner.clone());
    crate::puppet::save(parent, driver, &state)
        .map_err(|e| error(format!("cannot record puppet target: {e}")))?;
    hub.send_session(
        target.clone(),
        hello_id.clone(),
        format!("PUPPET HELLO {} FROM {driver}", ready.code),
    )
    .await?;
    let deadline = Instant::now() + request.timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(error(format!(
                "timeout: puppet job {} did not acknowledge pairing within {}s",
                started.id,
                request.timeout.as_secs()
            )));
        }
        let messages = hub.take_session_messages()?;
        let mut handled = false;
        let mut denied = false;
        let mut rest = Vec::new();
        for message in messages {
            if message.from.id == target
                && message.id == format!("puppet-ok-{hello_id}")
                && message.body == "PUPPET OK"
            {
                handled = true;
            } else if message.from.id == target && message.id == format!("puppet-denied-{hello_id}")
            {
                denied = true;
            } else {
                rest.push(message);
            }
        }
        hub.put_session_messages(&rest)?;
        if denied {
            return Err(error("the target denied the puppet code"));
        }
        if handled {
            return Ok(Spawned {
                target,
                code: ready.code,
                job: started.id.clone(),
                node: request.node.clone(),
                worktree: started.worktree.clone(),
                branch: started.branch.clone(),
                ready_ms: u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                pooled: request.pooled,
                owner: request.owner.clone(),
            });
        }
        let status = jobs::tail(
            hub,
            Target::node(&request.node),
            DEFAULT_JOB_CONNECTOR,
            moco_job::wire::TailRequest {
                id: started.id.clone(),
                offset: u64::MAX,
            },
        )
        .await?
        .status;
        if status.is_terminal() {
            return Err(error(format!(
                "spawn exited before pairing: {}",
                jobs::status_word(&status)
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
