//! Standalone `kudo-runner` CLI (`run`, `enqueue`, `status`) supervised by `kudo-node`.
//!
//! implements: 1bebcb3c18d799af8c8ae1ce57829a3d95adc5928042fa509ccef797c059d0c4@1bebcb3c18d799af8c8ae1ce57829a3d95adc5928042fa509ccef797c059d0c4

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kudo_context::{ContextStore, ItemId, Now};
use kudo_runner::driver::{HubPuppetDriver, LocalAndNodeCommandRunner};
use kudo_runner::engine::{CommandRunner, PuppetDriver, run_engine_with_shutdown};
use kudo_runner::queue::{enqueue_item, queue_counts, resolve_or_create_context};
use kudo_runner::spec::JobSpec;
use kudo_shim::hub::HubClient;
use tokio::sync::watch;

fn unix_now() -> Now {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn default_context_store_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("KUDO_CONTEXT_STORE") {
        return PathBuf::from(dir);
    }
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".local/state")
        })
        .join("kudo/contexts")
}

fn open_or_init_store(dir: &Path) -> Result<ContextStore, String> {
    let mirror = kudo_shim::cli::mirror_from_env();
    if let Some(url) = mirror.as_deref() {
        return kudo_shim::cli::open_store(dir, Some(url), true);
    }
    if dir.join(".kinora").exists() {
        ContextStore::open(dir).map_err(|err| format!("failed to open {}: {err}", dir.display()))
    } else {
        std::fs::create_dir_all(dir)
            .map_err(|err| format!("failed to create {}: {err}", dir.display()))?;
        ContextStore::init(dir).map_err(|err| format!("failed to init {}: {err}", dir.display()))
    }
}

fn usage() {
    eprintln!(
        "Usage:
  kudo-runner enqueue <spec.styx> (--item <json> | --batch <file.jsonl>) [--after <item-id>]...
  kudo-runner status  <spec.styx>
  kudo-runner run     <spec.styx> [--once] [--status-file <path>]"
    );
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        usage();
        return ExitCode::SUCCESS;
    }

    let result = match args[0].as_str() {
        "enqueue" => cmd_enqueue(&args[1..]),
        "status" => cmd_status(&args[1..]),
        "run" => cmd_run(&args[1..]).await,
        other => Err(format!("unknown subcommand `{other}`")),
    };

    match result {
        Ok(exit_ok) => {
            if exit_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(err) => {
            eprintln!("kudo-runner: {err}");
            ExitCode::from(2)
        }
    }
}

fn cmd_enqueue(args: &[String]) -> Result<bool, String> {
    let Some(spec_path) = args.first() else {
        return Err("missing <spec.styx>".into());
    };
    let spec = JobSpec::from_file(Path::new(spec_path)).map_err(|err| err.to_string())?;

    let mut single_item: Option<String> = None;
    let mut batch_path: Option<PathBuf> = None;
    let mut after: Vec<ItemId> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--item" => {
                i += 1;
                single_item = Some(
                    args.get(i)
                        .ok_or_else(|| "missing JSON after --item".to_owned())?
                        .clone(),
                );
            }
            "--batch" => {
                i += 1;
                batch_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing path after --batch".to_owned())?,
                ));
            }
            "--after" => {
                i += 1;
                let id = args
                    .get(i)
                    .ok_or_else(|| "missing id after --after".to_owned())?;
                after.push(ItemId(id.clone()));
            }
            other => return Err(format!("unexpected flag `{other}`")),
        }
        i += 1;
    }

    let store_dir = default_context_store_dir();
    let store = open_or_init_store(&store_dir)?;
    let now = unix_now();
    let ctx = resolve_or_create_context(&store, &spec.context, now, true)
        .map_err(|err| err.to_string())?;

    let mut payloads = Vec::new();
    if let Some(item) = single_item {
        payloads.push(item);
    }
    if let Some(path) = batch_path {
        let text = std::fs::read_to_string(&path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        for line in text.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                payloads.push(trimmed.to_owned());
            }
        }
    }
    if payloads.is_empty() {
        return Err("provide --item <json> or --batch <file.jsonl>".into());
    }

    for payload in payloads {
        let id = enqueue_item(&store, &ctx, &spec, &payload, &after, None, now)
            .map_err(|err| err.to_string())?;
        println!("{}", id.0);
    }
    Ok(true)
}

fn cmd_status(args: &[String]) -> Result<bool, String> {
    let Some(spec_path) = args.first() else {
        return Err("missing <spec.styx>".into());
    };
    let spec = JobSpec::from_file(Path::new(spec_path)).map_err(|err| err.to_string())?;
    let store = open_or_init_store(&default_context_store_dir())?;
    let now = unix_now();
    let ctx = resolve_or_create_context(&store, &spec.context, now, false)
        .map_err(|err| err.to_string())?;
    let counts = queue_counts(&store, &ctx, now).map_err(|err| err.to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&counts).map_err(|err| err.to_string())?
    );
    Ok(true)
}

async fn cmd_run(args: &[String]) -> Result<bool, String> {
    let Some(spec_path) = args.first() else {
        return Err("missing <spec.styx>".into());
    };
    let spec = JobSpec::from_file(Path::new(spec_path)).map_err(|err| err.to_string())?;

    let mut once = false;
    let mut status_file: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--once" => once = true,
            "--status-file" => {
                i += 1;
                status_file = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing path after --status-file".to_owned())?,
                ));
            }
            other => return Err(format!("unexpected flag `{other}`")),
        }
        i += 1;
    }

    let store_dir = default_context_store_dir();
    let store = open_or_init_store(&store_dir)?;
    let now = unix_now();
    let ctx = resolve_or_create_context(&store, &spec.context, now, true)
        .map_err(|err| err.to_string())?;

    let hub_addr = kudo_shim::hub_addr_from_env()
        .ok_or_else(|| "KUDO_HUB_ADDR must be set to run kudo-runner".to_owned())?;
    let hub = Arc::new(
        HubClient::dial(&hub_addr)
            .await
            .map_err(|err| format!("failed to dial hub {hub_addr}: {err}"))?,
    );
    let driver_session = hub
        .session_info()
        .ok_or_else(|| "hub did not register a runner session".to_owned())?
        .id
        .clone();
    let mailbox_parent = kudo_shim::session::mailbox_parent(None);

    let puppet: Arc<dyn PuppetDriver> = Arc::new(HubPuppetDriver::new(
        Arc::clone(&hub),
        mailbox_parent,
        driver_session,
    ));
    let cmd: Arc<dyn CommandRunner> = Arc::new(LocalAndNodeCommandRunner::new(Some(hub)));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        let _ = shutdown_tx.send(true);
    });

    let summary = run_engine_with_shutdown(
        spec,
        ctx,
        store,
        puppet,
        cmd,
        status_file,
        once,
        shutdown_rx,
    )
    .await?;
    println!(
        "kudo-runner finished: succeeded={} failed={} post_batch_runs={}",
        summary.succeeded, summary.failed, summary.post_batch_runs
    );
    Ok(summary.failed == 0)
}
