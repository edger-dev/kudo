//! The kudo node daemon: offer the job substrate to the mesh.
//!
//! This is what a composition root is *for* — a runnable artifact assembled out
//! of a transport and an engine, neither of which is allowed to know about the
//! other. It reverse-dials the hub and reconnects forever, exactly as any node
//! does; the only thing that makes it *this* node is the connector it registers.
//!
//! Reads `NODE_ID`, `NODE_LINK` (default `stable`), `HUB_ADDR` (or argv[1]),
//! `KUDO_JOB_CONNECTOR` (default `jobs-0`), and the governance settings
//! (`KUDO_NODE_RULES`, `KUDO_NODE_ALLOWED_ROOT`, `KUDO_APPROVAL_TIMEOUT`; see
//! `kudo_node::governance`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hub_protocol::{Connector as ConnectorDescriptor, ConnectorKind, LinkLabel, NodeId};
use node::connector::Connector as _;
use node::reconnect::{Backoff, DialOutcome};
use node::{Connectors, HubEndpoint, NodeConfig};

use kudo_node::JobConnector;
use kudo_node::files::FilesConnector;
use kudo_node::intake::{INTAKE_CONNECTOR, IntakeConnector};
use kudo_node::worker::{PaneSetup, WORKER_CONNECTOR, WorkerConnector};

fn install_ring_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    install_ring_crypto_provider();
    let node = kudo_worker::env::node_name();
    let link = std::env::var("NODE_LINK").unwrap_or_else(|_| LinkLabel::STABLE.to_string());
    let connector_id = std::env::var("KUDO_JOB_CONNECTOR").unwrap_or_else(|_| "jobs-0".to_string());
    let rules_id = std::env::var("KUDO_RULES_CONNECTOR")
        .unwrap_or_else(|_| kudo_node::rules::RULES_CONNECTOR.to_string());
    let seed_path = std::env::var("KUDO_NODE_RULES").ok();

    let hub = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("HUB_ADDR").ok())
        .map(HubEndpoint);
    // Every node runs governed; a broken policy stops the start, naming why.
    let policy = kudo_node::governance::policy_from(|k| std::env::var(k).ok())?;
    let allowed_root = policy.allowed_root().to_path_buf();
    let pane_cwd = kudo_node::worker::pane_cwd(&allowed_root);

    // **A stable state directory, or none of the durability is real.** The
    // engine's default is a per-process directory — right for a library, and
    // wrong for a daemon: a supervisor that gets a fresh directory on every
    // start re-adopts nothing, boots nothing, and forgets every port it ever
    // allocated. Which directory a deployment uses is a deployment fact, so it
    // is decided here.
    let state = std::env::var("MOCO_DIR")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .map(|d| PathBuf::from(d).join("kudo-node"))
                .ok()
        })
        .or_else(|| {
            std::env::var("HOME")
                .map(|d| PathBuf::from(d).join(".local/state/kudo-node"))
                .ok()
        })
        .unwrap_or_else(|| PathBuf::from("/var/lib/kudo-node"));
    std::fs::create_dir_all(&state)?;

    let files = FilesConnector::from_env(&state)?;
    let intake = IntakeConnector::from_env()?;
    let mut descriptors = vec![
        ConnectorDescriptor {
            id: connector_id.clone(),
            kind: ConnectorKind::ProcessManager,
        },
        ConnectorDescriptor {
            id: WORKER_CONNECTOR.to_string(),
            kind: ConnectorKind::ProcessManager,
        },
        ConnectorDescriptor {
            id: rules_id.clone(),
            kind: ConnectorKind::Other("job-rules".into()),
        },
        ConnectorDescriptor {
            id: kudo_node::puppets::PUPPETS_CONNECTOR.to_string(),
            kind: ConnectorKind::Other("choice-recipes".into()),
        },
        files.descriptor(),
    ];
    if intake.is_some() {
        descriptors.push(ConnectorDescriptor {
            id: INTAKE_CONNECTOR.into(),
            kind: ConnectorKind::Other("intake".into()),
        });
    }
    let config = NodeConfig::new(
        NodeId(node.clone()),
        LinkLabel(link),
        hub,
        descriptors,
        env!("CARGO_PKG_VERSION").to_string(),
    )?;
    let config = match std::env::var("HUB_AUTH_TOKEN") {
        Ok(token) => config.with_auth_token(token),
        Err(_) => config,
    };
    // Fail fast on an address that could never be dialed, rather than retrying
    // forever against a typo.
    // Workers dial the same hub, as a bare address (no scheme).
    let hub_addr = config.hub.dial_target()?.to_string();

    // The registry is created here and lives as long as the daemon. Jobs
    // outlive any one client, which is the property the whole substrate exists
    // to provide — so nothing here tears them down.
    // **Where the per-job PTY holder lives.** A terminal job spawned through it
    // keeps its terminal across a restart of *this* process, which is the whole
    // reason the holder exists — and the reason to resolve it here rather than
    // in the engine: which binary is installed where is a deployment fact, and
    // deployment facts belong to the composition root.
    //
    // Default: beside this executable, which is true both for a packaged
    // install and for `cargo run` out of a target directory. Durability is
    // opt-in in the engine, so getting this wrong degrades to the previous
    // behaviour rather than failing to start.
    let holder = std::env::var("KUDO_PTY_HOLDER")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::current_exe()
                .ok()?
                .parent()
                .map(|dir| dir.join("moco-pty-holder"))
        })
        .filter(|path| path.exists());

    // Governed, with every attempt written to the audit file — set before the
    // directory is opened, so the requests a restart denies are written too.
    let registry = kudo_node::open_registry(policy, &state, &node)?;
    let registry = match &holder {
        Some(path) => registry.with_pty_holder(path),
        None => {
            eprintln!(
                "no moco-pty-holder found — jobs will run without one, so a \
                 terminal job's live terminal, and the exit of any job still \
                 running, will not survive a restart of this daemon"
            );
            registry
        }
    };
    let registry = Arc::new(registry);
    // **Boot autostart, before anything else runs.** What the node declares
    // for boot comes up whether or not a hub is ever reachable — these are the
    // machine's own services, and making them wait on a transport would tie a
    // local concern to a remote one.
    //
    // A failure here is reported and not fatal: a manifest problem must not
    // cost the node its supervisor, since the supervisor is what a person needs
    // in order to fix the manifest.
    // Boot argvs pass the gate like any other: one no seed rule allows waits
    // for a verdict, and says so here rather than reading as started.
    match registry.boot() {
        Ok(started) if !started.is_empty() => {
            let waiting = started
                .iter()
                .filter(|id| {
                    registry
                        .tail(id, u64::MAX)
                        .is_ok_and(|t| t.status == moco_job::JobStatus::PendingApproval)
                })
                .count();
            println!(
                "boot: started {} node job(s), {waiting} waiting for a verdict \
                 (add their argvs to KUDO_NODE_RULES)",
                started.len() - waiting
            );
        }
        Ok(_) => {}
        Err(e) => eprintln!("boot: {e}"),
    }

    let mut connectors = Connectors::new();
    connectors.register(Box::new(JobConnector::new(
        connector_id.clone(),
        registry.clone(),
    )));
    // The read-only rules capability: the engine's seed + standing, for a
    // caller that cannot read the node's files.
    connectors.register(Box::new(kudo_node::rules::RulesConnector::new(
        rules_id.clone(),
        registry.clone(),
        node.clone(),
        seed_path,
    )));
    let worktrees = Arc::new(kudo_node::worktree::WorktreeManager::from_env(
        state.clone(),
        allowed_root,
    ));
    let puppet_gc = Arc::new(kudo_node::puppet_gc::PuppetGc::from_env(state.clone()));
    let liveness_client = Arc::new(kudo_node::puppet_gc::HubLivenessClient::new(
        config.hub.clone(),
        std::env::var("HUB_AUTH_TOKEN").ok(),
    ));
    connectors.register(Box::new(
        kudo_node::puppets::PuppetsConnector::new(
            kudo_node::puppets::PUPPETS_CONNECTOR,
            registry.clone(),
        )
        .with_worktrees(worktrees.clone())
        .with_gc(puppet_gc.clone()),
    ));
    // Worker panes: composed by this node, beside which kudo-shim is installed.
    let shim = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("kudo-shim")))
        .filter(|path| path.exists())
        .map_or_else(|| "kudo-shim".to_string(), |p| p.display().to_string());
    connectors.register(Box::new(WorkerConnector::new(
        registry.clone(),
        PaneSetup {
            program: shim,
            cwd: pane_cwd,
            node,
            hub: Some(hub_addr),
        },
    )));
    if let Some(connector) = intake {
        connectors.register(Box::new(connector));
    }
    connectors.register(Box::new(files));
    let connectors = Arc::new(connectors);

    println!(
        "kudo-node {:?} link {:?} dialing hub at {} — job connector `{connector_id}`, state in {}",
        config.node,
        config.link,
        config.hub.0,
        registry.dir().display()
    );

    // **Drive the supervisor.** The engine deliberately spawns no threads — it
    // links no runtime — so the interval is the daemon's to own, and this is
    // the daemon. The tick rate doubles as the rate limit on a service that
    // crashes immediately, which is a backoff nobody had to design.
    let supervising = tokio::spawn({
        let registry = registry.clone();
        let worktrees = worktrees.clone();
        let puppet_gc = puppet_gc.clone();
        let liveness_client = liveness_client.clone();
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            let mut gc_tick_count: u64 = 0;
            loop {
                ticker.tick().await;
                gc_tick_count = gc_tick_count.wrapping_add(1);
                // Blocking work off the async threads: settling a job reads
                // files and reaps children.
                let reg_step = registry.clone();
                let wt_step = worktrees.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    reg_step.supervise();
                    wt_step.reap(&reg_step);
                })
                .await;

                if gc_tick_count.is_multiple_of(kudo_node::puppet_gc::DEFAULT_POLL_INTERVAL_SECS)
                    && puppet_gc.has_any_tracked()
                {
                    // Only dial the hub while at least one tracked puppet is live;
                    // exited/released entries still drop out of tracking without a hub call.
                    let snapshot = if puppet_gc.has_live_tracked(&registry) {
                        liveness_client.fetch_snapshot().await
                    } else {
                        kudo_node::puppet_gc::HubSnapshot::Unavailable
                    };
                    let reg_gc = registry.clone();
                    let gc_step = puppet_gc.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        gc_step.tick(&reg_gc, &snapshot);
                    })
                    .await;
                }
            }
        }
    });

    let backoff = Backoff {
        initial: Duration::from_millis(200),
        max: Duration::from_secs(5),
    };
    let mut reconnect_log = ReconnectLogger::new(
        config.node.0.clone(),
        config.link.0.clone(),
        backoff.clone(),
    );
    if matches!(config.hub.0.split_once("://"), Some(("ws" | "wss", _))) {
        node::reconnect::run_with(
            &config,
            connectors,
            &backoff,
            || {
                let hub = config.hub.clone();
                async move {
                    match node::websocket::dial(&hub).await {
                        Ok(link) => link,
                        Err(e) => {
                            eprintln!("dial target became invalid: {e}");
                            std::process::exit(1)
                        }
                    }
                }
            },
            tokio::time::sleep,
            |outcome: DialOutcome| {
                if let Some(line) = reconnect_log.format(&outcome) {
                    eprintln!("{line}");
                }
                true
            },
        )
        .await;
    } else {
        node::reconnect::run_with(
            &config,
            connectors,
            &backoff,
            || {
                let hub = config.hub.clone();
                // The address was validated at startup, so this cannot fail on a
                // malformed target. Panicking anyway would take the daemon — and
                // every job it owns — down over a transient dial problem, which is
                // the opposite of what a supervisor is for.
                async move {
                    match node::tcp::dial(&hub).await {
                        Ok(link) => link,
                        Err(e) => {
                            eprintln!("dial target became invalid: {e}");
                            std::process::exit(1)
                        }
                    }
                }
            },
            tokio::time::sleep,
            |outcome: DialOutcome| {
                if let Some(line) = reconnect_log.format(&outcome) {
                    eprintln!("{line}");
                }
                true
            },
        )
        .await;
    }

    supervising.abort();
    Ok(())
}

/// Rate-limited journal formatter for hub reconnect outcomes.
///
/// Always logs connection drops; logs the first 3 consecutive dial failures,
/// every backoff step increase, and once every 12 attempts (~1 min at 5s max
/// backoff) during a sustained outage.
struct ReconnectLogger {
    node: String,
    link: String,
    backoff: Backoff,
    consecutive_failures: u32,
}

impl ReconnectLogger {
    const INITIAL_VERBOSE_ATTEMPTS: u32 = 3;
    const SUSTAINED_OUTAGE_STRIDE: u32 = 12;

    fn new(node: String, link: String, backoff: Backoff) -> Self {
        Self {
            node,
            link,
            backoff,
            consecutive_failures: 0,
        }
    }

    fn format(&mut self, outcome: &DialOutcome) -> Option<String> {
        match outcome {
            DialOutcome::ConnectedThenDropped => {
                let prev = std::mem::take(&mut self.consecutive_failures);
                if prev > 0 {
                    Some(format!(
                        "kudo-node {:?} link {:?}: hub connection dropped (after {prev} prior failed attempt(s)) — re-dialing immediately",
                        self.node, self.link
                    ))
                } else {
                    Some(format!(
                        "kudo-node {:?} link {:?}: hub connection dropped — re-dialing immediately",
                        self.node, self.link
                    ))
                }
            }
            DialOutcome::Failed(err) => {
                let prev_delay = self.backoff.delay(self.consecutive_failures);
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let n = self.consecutive_failures;
                let next_delay = self.backoff.delay(n);

                let should_log = n <= Self::INITIAL_VERBOSE_ATTEMPTS
                    || next_delay > prev_delay
                    || n.is_multiple_of(Self::SUSTAINED_OUTAGE_STRIDE);
                if !should_log {
                    return None;
                }
                let delay_str = if next_delay.as_millis() < 1000 {
                    format!("{}ms", next_delay.as_millis())
                } else if next_delay.subsec_millis() == 0 {
                    format!("{}s", next_delay.as_secs())
                } else {
                    format!("{:.1}s", next_delay.as_secs_f64())
                };
                Some(format!(
                    "kudo-node {:?} link {:?}: hub dial failed (attempt #{n}): {err} — retrying in {delay_str}",
                    self.node, self.link
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;

    #[test]
    fn installs_ring_crypto_provider() {
        super::install_ring_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }

    #[test]
    fn reconnect_logger_logs_first_failures_backoff_steps_and_throttles_outage() {
        let backoff = Backoff {
            initial: Duration::from_millis(200),
            max: Duration::from_secs(5),
        };
        let mut log = ReconnectLogger::new("yolo".into(), "stable".into(), backoff);
        let fail = DialOutcome::Failed(node::DialError::Establish("connection refused".into()));

        // Attempts 1..=6: first 3 always logged, 4..=6 step backoff (1.6s, 3.2s, 5s).
        let mut logged_attempts = Vec::new();
        for attempt in 1..=25 {
            if let Some(line) = log.format(&fail) {
                assert!(line.contains("\"yolo\"") && line.contains("\"stable\""));
                assert!(line.contains(&format!("attempt #{attempt}")));
                logged_attempts.push(attempt);
            }
        }
        // Attempts 1,2,3 (initial), 4,5,6 (backoff steps to 5s cap), then 12, 24 (stride 12).
        assert_eq!(logged_attempts, vec![1, 2, 3, 4, 5, 6, 12, 24]);
    }

    #[test]
    fn reconnect_logger_always_logs_drop_and_resets_failure_count() {
        let backoff = Backoff {
            initial: Duration::from_millis(200),
            max: Duration::from_secs(5),
        };
        let mut log = ReconnectLogger::new("yolo".into(), "stable".into(), backoff);
        let fail = DialOutcome::Failed(node::DialError::Establish("connection refused".into()));

        // First drop with no prior failures.
        let line = log.format(&DialOutcome::ConnectedThenDropped).unwrap();
        assert!(line.contains("dropped") && line.contains("re-dialing immediately"));

        // Some failures, then connect-and-drop resets counter.
        let _ = log.format(&fail);
        let _ = log.format(&fail);
        let drop_line = log.format(&DialOutcome::ConnectedThenDropped).unwrap();
        assert!(drop_line.contains("after 2 prior failed attempt(s)"));

        // Next failure starts fresh at attempt #1.
        let next = log.format(&fail).unwrap();
        assert!(next.contains("attempt #1"));
    }
}
