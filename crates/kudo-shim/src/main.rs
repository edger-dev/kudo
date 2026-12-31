//! The agent shim binary: an MCP server on stdio.
//!
//! Launched as a child of the agent session, so its **working directory is the
//! session's project directory** — which is what makes workspace identity free
//! and unconfigurable-by-mistake. Nothing here computes what that directory
//! *means*; turning a cwd into a workspace is the engine's rule, and a second
//! face would need the same one.
//!
//! implements: 121ac6ebe48b717b93e775f5a0526076a9230ec0e10e748dbcbaf181bf758120

use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::transport::io::stdio;

use kudo_agent::SessionSetup;

use kudo_shim::startup::{Startup, plan_startup};
use kudo_shim::{HubClient, ShimServer, call_timeout_from_env, hub_addr_from_env};

/// What `kudo-shim --help` prints.
const USAGE: &str = "\
kudo-shim — kudo's agent-side binary

usage:
  kudo-shim                      an MCP server on stdio (the CLI starts it): job
                                 tools over the hub, and context tools when bound
  kudo-shim context <command>    drive a context by hand (new, enqueue, show,
                                 list, trace, why, repo add, check, wake-node)
  kudo-shim kimi-input           bridge console input to Kimi's terminal
  kudo-shim doctor <session-id>  probe registration and callback without sending a
                                 message or registering a session
  kudo-shim wait-message [--session <id>] [--window <secs>] [--lower]
                                 block until the session has mail, then exit 2
                                 with it (a Stop hook's asyncRewake); on a
                                 both-role session only the upstream controller
                                 wakes it unless --lower is given
  kudo-shim puppet <enable|enter|exit|disable|status|state|release> [--session <id>]
                                 enter, leave or inspect puppet mode
  kudo-shim puppet enable --role target|drive|both [--code 123456]
                                 enable target, controller, or both capabilities
  kudo-shim puppet exit [--role target|drive|all] [--session <id>]
                                 drop one role, preserving the other
  kudo-shim puppet enter [--session <id>] --harness <name> [--code 123456]
                                 perform launcher setup and publish readiness
  kudo-shim puppet spawn [--session <id>] --node <node> --variant <variant> --cwd <path>
                                 [--worktree] [--timeout-s 90]
                                 start, discover and pair in one call
  kudo-shim puppet state --target <id> [--code <code>] [--seq <n>] [--job <id>] [--node <node>] [--worktree <path>] [--branch <branch>] [--owner <path>]
                                 record a driven target's code, prompt seq, and optional spawned job
  kudo-shim puppet release [--target <id>] [--session <id>]
                                 release one target; disable when none remain
  kudo-shim puppet pool-release [--session <id>] --target <id>
                                 kill a claimed job through its fixed pool owner
  kudo-shim puppet hook [--session <id>] [--settings <file>] [--remove]
                                 merge or remove the wake and status hooks
  kudo-shim puppet notify <user-prompt-submit|notification> [--session <id>]
                                 report target started/waiting status (hook)
  kudo-shim puppet send [--session <id>] --target <id> --body <text> [--id <id>]
                                 send with this session's recorded identity
  kudo-shim --version | --help
";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // implements: 35e0ccd93acf733faaacad05140d9932384b173b1a02353b7145c879441b2c6a@35e0ccd93acf733faaacad05140d9932384b173b1a02353b7145c879441b2c6a
    match args.get(1).map(String::as_str) {
        Some("--version" | "-V" | "version") => {
            println!("kudo-shim {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help" | "-h" | "help") => {
            print!("{USAGE}");
            return Ok(());
        }
        _ => {}
    }
    if args.get(1).map(String::as_str) == Some("kimi-input") {
        run_kimi_input()?;
        return Ok(());
    }

    if args.get(1).map(String::as_str) == Some("doctor") {
        let Some(target) = args.get(2) else {
            eprintln!("usage: kudo-shim doctor <session-id>");
            std::process::exit(2);
        };
        let Some(addr) = hub_addr_from_env() else {
            eprintln!("KUDO_HUB_ADDR is not set");
            std::process::exit(2);
        };
        let hub = match HubClient::dial_consumer(&addr).await {
            Ok(hub) => hub,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        };
        let probe_id = kudo_agent::new_lease_id()?;
        match hub.session_probe(target.clone(), probe_id).await {
            Ok(report) => println!("{}", kudo_shim::render_report(&report)),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    // Puppet mode: a waiter for a Stop hook, and the state it waits on.
    if args.get(1).map(String::as_str) == Some("wait-message") {
        std::process::exit(run_wait_message(&args[2..]).await);
    }
    if args.get(1).map(String::as_str) == Some("puppet") {
        std::process::exit(run_puppet(&args[2..]).await);
    }

    // The local commands: drive a context by hand.
    if args.get(1).map(String::as_str) == Some("context") {
        let Some(store) = kudo_shim::cli::default_store_dir() else {
            eprintln!("cannot find a place for the context store: set KUDO_CONTEXT_STORE");
            std::process::exit(2);
        };
        match kudo_shim::cli::context(&store, &args[2..], unix_now()) {
            Ok(text) => print!("{text}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return Ok(());
    }

    // Diagnostics go to stderr: stdout *is* the MCP transport, so a stray line
    // there corrupts the protocol rather than informing anyone.
    //
    // A context-bound session needs the context store, not the hub: it starts
    // without one (its job tools say why). A session that is only job tools
    // needs the hub and refuses to start when it cannot dial.
    let session = SessionSetup::from_env();
    let register_session =
        session.is_some() && hub_addr_from_env().is_some_and(|address| !address.is_empty());
    let server = match plan_startup(hub_addr_from_env(), session.is_some()) {
        // A context-bound session dials when a job tool first needs the hub.
        Startup::Dial(addr) if session.is_some() => ShimServer::lazy(addr, call_timeout_from_env()),
        Startup::Dial(addr) => {
            match tokio::time::timeout(Duration::from_secs(3), HubClient::dial(&addr)).await {
                Ok(Ok(hub)) => ShimServer::new(Arc::new(match call_timeout_from_env() {
                    Some(timeout) => hub.with_timeout(timeout),
                    None => hub,
                })),
                Ok(Err(e)) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                Err(_) => {
                    eprintln!("the hub at {addr} did not answer within 3s");
                    std::process::exit(1);
                }
            }
        }
        Startup::WithoutHub(why) => {
            eprintln!("kudo-shim: {why}; serving the context tools without a hub");
            ShimServer::without_hub(why)
        }
        Startup::Refuse(why) => {
            eprintln!("{why}");
            std::process::exit(2);
        }
    };

    let server = server.with_context(session);
    if register_session {
        let registering = server.clone();
        tokio::spawn(async move {
            loop {
                if registering.call_session_list().await.is_error != Some(true) {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }
    let (stdin, stdout) = stdio();
    let service = server.serve((stdin, stdout)).await?;
    service.waiting().await?;
    Ok(())
}

/// The value after `--name` in `args`; a following flag is not a value.
fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == name)?;
    args.get(at + 1)
        .map(String::as_str)
        .filter(|value| !value.starts_with("--"))
}

/// A six-digit puppet pass code, normalized to zero-padded form.
fn normalized_code(raw: &str) -> Option<String> {
    raw.parse::<u32>()
        .ok()
        .filter(|value| *value < 1_000_000)
        .map(|value| format!("{value:06}"))
}

/// The session a puppet command acts on and the store its shim really uses,
/// or a reason it cannot be told.
fn puppet_target(args: &[String]) -> Result<(String, std::path::PathBuf), String> {
    let parent = kudo_shim::session::mailbox_parent(None);
    kudo_shim::puppet::resolve_with_parent(
        arg_value(args, "--session"),
        |key| std::env::var(key).ok(),
        &parent,
    )
    .ok_or_else(|| {
        "cannot tell which session this is: pass --session, or run it where the kudo MCP server runs"
            .to_owned()
    })
}

/// A hook's wait: exit 0 quietly when inert, 2 with the mail when it lands.
async fn run_wait_message(args: &[String]) -> i32 {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!(
            "usage: kudo-shim wait-message [--session <id>] [--window <secs>] [--lower]\n\n\
             Block until the session has mail, then exit 2 with the rendered message on stderr.\n\
             On a both-role session, wake on the authenticated upstream controller or a valid initial HELLO.\n\
             --lower waits for recorded drive peers instead.\n\
             Exits 0 immediately when the session is not in puppet mode or is superseded."
        );
        return 0;
    }
    let Ok((session, parent)) = puppet_target(args) else {
        return 0; // a hook with no session is inert, not an error
    };
    let window = match arg_value(args, "--window") {
        Some(secs) => match secs.parse::<u64>() {
            Ok(secs) => Some(Duration::from_secs(secs)),
            Err(_) => {
                eprintln!("--window takes a number of seconds");
                return 1;
            }
        },
        None => None,
    };
    let filter = if args.iter().any(|arg| arg == "--lower") {
        kudo_shim::puppet::WaitFilter::Lower
    } else {
        kudo_shim::puppet::WaitFilter::Default
    };
    match kudo_shim::puppet::wait_with_filter(&parent, &session, window, filter).await {
        Ok(kudo_shim::puppet::Wait::Woke(messages)) => {
            let now = u64::try_from(unix_now()).unwrap_or(0);
            kudo_shim::puppet::record_delivered_prompt(&parent, &session, &messages, now);
            eprintln!("{}", kudo_shim::puppet::render(&messages));
            2
        }
        Ok(_) => 0,
        Err(error) => {
            eprintln!("kudo-shim wait-message: {error}");
            0
        }
    }
}

/// `kudo-shim puppet hook`: merge or remove the mail-wake Stop hook.
fn install_wake_hook(args: &[String]) -> i32 {
    // A flag with no value is an error, not a silent fallback.
    for flag in ["--settings", "--session"] {
        if args.iter().any(|arg| arg == flag) && arg_value(args, flag).is_none() {
            eprintln!("{flag} needs a value");
            return 2;
        }
    }
    let settings = arg_value(args, "--settings")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .join(".claude/settings.local.json")
        });
    if args.iter().any(|arg| arg == "--remove") {
        return match kudo_shim::puppet::remove_puppet_hooks(&settings) {
            Ok(kudo_shim::puppet::HookChange::Removed(0)) => {
                println!("no puppet hooks in {}", settings.display());
                0
            }
            Ok(kudo_shim::puppet::HookChange::Removed(n)) => {
                println!("removed {n} puppet hook(s) from {}", settings.display());
                0
            }
            Ok(_) => 0,
            Err(error) => {
                eprintln!("cannot update {}: {error}", settings.display());
                2
            }
        };
    }
    // Only an explicitly passed id is embedded. The bare command lets every
    // hook resolve its own CLI session (and take the store from the mapping),
    // so one workspace hook serves every session without pinning one.
    let session = arg_value(args, "--session").map(str::to_owned);
    if let Some(session) = &session
        && !kudo_shim::puppet::hook_safe_session(session)
    {
        eprintln!(
            "session id {session:?} has characters a hook command cannot carry; \
             refusing to write it"
        );
        return 2;
    }
    match kudo_shim::puppet::install_puppet_hooks(&settings, session.as_deref()) {
        Ok(change) => {
            let what = match change {
                kudo_shim::puppet::HookChange::Added => "puppet hooks added to",
                kudo_shim::puppet::HookChange::Updated => "puppet hooks updated in",
                kudo_shim::puppet::HookChange::Unchanged => "puppet hooks already current in",
                kudo_shim::puppet::HookChange::Removed(_) => "puppet hooks removed from",
            };
            println!("{what} {}", settings.display());
            if let Some(session) = session {
                println!("id={session}");
            } else {
                println!("id=resolved-by-the-hook");
            }
            0
        }
        Err(error) => {
            eprintln!("cannot update {}: {error}", settings.display());
            2
        }
    }
}

// implements: 53bec0e7e328968fe76a65c9c77c36cf5bbba241a5f14c9e6606fd8f1cec12d0
async fn run_puppet_spawn(args: &[String]) -> i32 {
    let (session, parent) = match puppet_target(args) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    let (Some(node), Some(variant), Some(cwd)) = (
        arg_value(args, "--node"),
        arg_value(args, "--variant"),
        arg_value(args, "--cwd"),
    ) else {
        eprintln!(
            "usage: kudo-shim puppet spawn [--session <id>] --node <node> --variant <variant> --cwd <path> [--worktree] [--timeout-s 90]"
        );
        return 2;
    };
    let timeout = match arg_value(args, "--timeout-s") {
        Some(raw) => match raw.parse::<u64>() {
            Ok(seconds) if seconds > 0 => Duration::from_secs(seconds),
            _ => {
                eprintln!("--timeout-s takes a positive number of seconds");
                return 2;
            }
        },
        None => Duration::from_secs(90),
    };
    let hub = match dial_recorded_session(&parent, &session).await {
        Ok(hub) => hub,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let request = kudo_shim::puppet_spawn::SpawnRequest {
        node: node.to_owned(),
        variant: variant.to_owned(),
        cwd: cwd.to_owned(),
        worktree: args.iter().any(|arg| arg == "--worktree"),
        timeout,
        owner: None,
        pooled: false,
    };
    match kudo_shim::puppet_spawn::spawn(&hub, &parent, request).await {
        Ok(spawned) => {
            println!("{}", serde_json::to_string(&spawned).unwrap_or_default());
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

// implements: 0d505789e49721bb84971f8439603433d16efe380c372c7f271c39fed640338f
async fn run_puppet_pool_release(args: &[String]) -> i32 {
    let (session, parent) = match puppet_target(args) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    let Some(target) = arg_value(args, "--target") else {
        eprintln!("puppet pool-release needs --target <session-id>");
        return 2;
    };
    let hub = match dial_recorded_session(&parent, &session).await {
        Ok(hub) => hub,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let result = async {
        let state = kudo_shim::puppet::load(&parent, &session)
            .ok_or_else(|| "puppet drive is off".to_owned())?;
        let peer = state
            .peers
            .iter()
            .find(|peer| peer.id == target)
            .ok_or_else(|| "target is not recorded".to_owned())?;
        let owner = peer
            .owner
            .as_deref()
            .ok_or_else(|| "target is not pool-owned; use job_kill".to_owned())?;
        let job = peer
            .job
            .as_deref()
            .ok_or_else(|| "target has no recorded job".to_owned())?;
        let node = peer
            .node
            .as_deref()
            .ok_or_else(|| "target has no recorded node".to_owned())?;
        kudo_shim::puppet_spawn::kill_with_owner(&hub, node, job, Some(owner))
            .await
            .map_err(|error| error.to_string())?;
        Ok::<String, String>(format!("killed pool job {job}"))
    }
    .await;
    match result {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

// implements: 535549be98266c055385281f0aff1911fcc3da7131229923650f348ca2325be5
fn run_puppet_enter(args: &[String]) -> i32 {
    let (session, parent) = match puppet_target(args) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    let Some(harness) = arg_value(args, "--harness") else {
        eprintln!("puppet enter needs --harness <claude|agy|kimi|dsh>");
        return 2;
    };
    let requested_code = match arg_value(args, "--code") {
        Some(raw) => match normalized_code(raw) {
            Some(code) => Some(code),
            None => {
                eprintln!("a code is six digits, 000000–999999");
                return 2;
            }
        },
        None => None,
    };
    let existing = kudo_shim::puppet::load(&parent, &session);
    let has_target = existing
        .as_ref()
        .is_some_and(|state| state.role.is_some_and(kudo_shim::puppet::Role::is_target));
    if has_target
        && let (Some(state), Some(code)) = (&existing, &requested_code)
        && state.status_code() != Some(code.as_str())
    {
        eprintln!("this target already has a different code");
        return 2;
    }
    let state = match existing {
        Some(state) if has_target => state,
        Some(state) => {
            // A drive session adding the target role keeps its peers and the
            // mail already queued for them; only a fresh target entry drains
            // old mail.
            let state = state.with_target_added(requested_code);
            match kudo_shim::puppet::save(&parent, &session, &state) {
                Ok(()) => state,
                Err(error) => {
                    eprintln!("cannot enter puppet mode: {error}");
                    return 1;
                }
            }
        }
        None => match kudo_shim::puppet::enable(
            &parent,
            &session,
            kudo_shim::puppet::Role::Target,
            requested_code,
        ) {
            Ok(state) => {
                if let Err(error) = kudo_agent::SessionMailbox::new(&parent, &session).take() {
                    eprintln!("cannot drain old mail: {error}");
                    return 1;
                }
                state
            }
            Err(error) => {
                eprintln!("cannot enter puppet mode: {error}");
                return 1;
            }
        },
    };
    let Some(code) = state.status_code().map(str::to_owned) else {
        eprintln!("target state has no code");
        return 1;
    };
    if harness == "claude" {
        let settings = std::env::current_dir()
            .unwrap_or_default()
            .join(".claude/settings.local.json");
        if let Err(error) = kudo_shim::puppet::install_puppet_hooks(&settings, None) {
            eprintln!("cannot install Claude hooks: {error}");
            return 1;
        }
    }
    if let Ok(addr) = std::env::var("KUDO_HUB_ADDR")
        && !addr.is_empty()
    {
        let info = hub_protocol::SessionInfo {
            id: session.clone(),
            node: kudo_agent::env::node_name(),
            harness: harness.to_owned(),
            workspace: std::env::current_dir()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            context: None,
        };
        if let Err(error) = kudo_shim::puppet::save_hub_hint(
            &parent,
            &session,
            &addr,
            kudo_shim::puppet::default_hub_env().as_deref(),
            Some(&info),
        ) {
            eprintln!("cannot record hub identity: {error}");
            return 1;
        }
    }
    if let Some(controller) = std::env::var_os("KUDO_PUPPET_CONTROLLER_FILE") {
        let controller = std::path::PathBuf::from(controller);
        let mut record = kudo_agent::puppet_ready::ReadyRecord {
            session: session.clone(),
            code: code.clone(),
            shim: std::env::current_exe()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            config: std::env::var("KUDO_PUPPET_CONFIG").unwrap_or_default(),
            entered_at: u64::try_from(unix_now()).unwrap_or(0),
        };
        let current = kudo_agent::puppet_ready::read(&controller).ok().flatten();
        if let Some(current) = current {
            let unchanged = current.session == record.session
                && current.code == record.code
                && current.shim == record.shim
                && current.config == record.config;
            if unchanged {
                record.entered_at = current.entered_at;
            } else if let Err(error) = kudo_agent::puppet_ready::publish(&controller, &record) {
                eprintln!("cannot publish readiness: {error}");
                return 1;
            }
        } else if let Err(error) = kudo_agent::puppet_ready::publish(&controller, &record) {
            eprintln!("cannot publish readiness: {error}");
            return 1;
        }
    }
    println!("puppet on. id: {session}  code: {code}");
    0
}

/// `kudo-shim puppet notify <event>`: best-effort target status to the driver.
/// Inert (exit 0, no output) without target+controller state or a reachable hub.
async fn run_puppet_notify(args: &[String]) -> i32 {
    use kudo_shim::puppet::{
        NotifyStatus, classify_notify, record_waiting_sent, try_lock_notify, waiting_already_sent,
    };

    let Some(event) = args.first().map(String::as_str) else {
        return 0;
    };
    if arg_value(args, "--session").is_none() && args.iter().any(|arg| arg == "--session") {
        return 0;
    }
    if event == "post-tool-use" {
        let mut stdin_text = String::new();
        if std::io::Read::read_to_string(&mut std::io::stdin().take(1 << 20), &mut stdin_text)
            .is_err()
        {
            return 0;
        }
        let Ok(input) = serde_json::from_str::<serde_json::Value>(&stdin_text) else {
            return 0;
        };
        let is_agy = input.get("hookEventName").is_some();
        let resolved = puppet_target(args)
            .ok()
            .filter(|(s, p)| kudo_shim::puppet::load(p, s).is_some())
            .or_else(|| {
                let mut workspaces = Vec::new();
                if let Some(arr) = input
                    .get("workspacePaths")
                    .and_then(serde_json::Value::as_array)
                {
                    for v in arr {
                        if let Some(s) = v.as_str() {
                            workspaces.push(s.to_owned());
                        }
                    }
                }
                if let Some(cwd) = input.get("cwd").and_then(serde_json::Value::as_str) {
                    workspaces.push(cwd.to_owned());
                }
                let default_parent = kudo_shim::session::mailbox_parent(None);
                kudo_shim::puppet::resolve_target_by_workspace(&default_parent, &workspaces)
                    .map(|id| (id, default_parent))
            });
        if let Some((session, parent)) = resolved
            && let Some(state) = kudo_shim::puppet::load(&parent, &session)
        {
            let now = u64::try_from(unix_now()).unwrap_or(0);
            kudo_shim::puppet::record_post_tool_use(&parent, &session, &state, &input, now);
        }
        if is_agy {
            println!("{{}}");
        }
        return 0;
    }
    let Ok((session, parent)) = puppet_target(args) else {
        return 0;
    };
    let Some(state) = kudo_shim::puppet::load(&parent, &session) else {
        return 0;
    };
    let Some(controller) = state.controller.clone() else {
        return 0;
    };
    let mut stdin_text = String::new();
    if std::io::Read::read_to_string(&mut std::io::stdin().take(1 << 20), &mut stdin_text).is_err()
    {
        return 0;
    }
    let Ok(input) = serde_json::from_str::<serde_json::Value>(&stdin_text) else {
        return 0;
    };
    let Some(status) = classify_notify(&state, event, &input) else {
        return 0;
    };
    // Held across the bounded send for a waiting notification; if another
    // notification hook is already sending, this one steps aside.
    let mut notify_lock = None;
    if let NotifyStatus::Started { seq } = &status {
        // Re-read so a concurrent HELLO (new controller / seq reset) or disable
        // between our load and save is never overwritten. `seq` stays the
        // model's done marker; only `started_seq` moves on prompt arrival.
        let Some(mut fresh) = kudo_shim::puppet::load(&parent, &session).filter(|fresh| {
            fresh.role.is_some_and(kudo_shim::puppet::Role::is_target)
                && fresh.controller == state.controller
                && fresh.status_code() == state.status_code()
        }) else {
            return 0;
        };
        if *seq > fresh.started_seq {
            fresh.started_seq = *seq;
            let _ = kudo_shim::puppet::save(&parent, &session, &fresh);
            let now = u64::try_from(unix_now()).unwrap_or(0);
            kudo_shim::puppet::start_progress(&parent, &session, *seq, now);
        }
    } else if let NotifyStatus::Waiting { seq, message } = &status {
        let Some(lock) = try_lock_notify(&parent, &session) else {
            return 0;
        };
        if waiting_already_sent(&parent, &session, *seq, message) {
            return 0;
        }
        notify_lock = Some((lock, *seq, message.clone()));
    }
    let Ok(message_id) = kudo_agent::new_lease_id() else {
        return 0;
    };
    if send_recorded_session(
        &parent,
        &session,
        controller,
        format!("puppet-status-{message_id}"),
        status.body(),
    )
    .await
    .is_ok()
        && let Some((_lock, seq, message)) = notify_lock
    {
        record_waiting_sent(&parent, &session, seq, &message);
    }
    0
}

// implements: 807bd4db135f1dc426af8d8bb4847e371411820155fcacfd4ddbd0d79a294d0f
async fn dial_recorded_session(
    parent: &std::path::Path,
    session: &str,
) -> Result<kudo_shim::HubClient, String> {
    use hub_protocol::SigningKey;
    use kudo_shim::puppet::load_hub_hint;

    let (hint_addr, hint_env, hint_info) = load_hub_hint(parent, session);
    let addr = std::env::var("KUDO_HUB_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .or(hint_addr)
        .ok_or_else(|| "no hub address recorded for this session".to_owned())?;
    let file_vars = hint_env
        .or_else(kudo_shim::puppet::default_hub_env)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse_env_file(&text))
        .unwrap_or_default();
    let file_var = |key: &str| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                file_vars
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
            })
    };
    let token = file_var("HUB_AUTH_TOKEN");
    let signing_key = file_var("HUB_PRIVATE_KEY_FILE").and_then(|path| {
        SigningKey::from_private_file(kudo_agent::env::node_name(), path)
            .ok()
            .map(std::sync::Arc::new)
    });
    let access = file_var("CF_ACCESS_CLIENT_ID").zip(file_var("CF_ACCESS_CLIENT_SECRET"));
    let info = hint_info.unwrap_or_else(|| hub_protocol::SessionInfo {
        id: session.to_owned(),
        node: kudo_agent::env::node_name(),
        harness: "unknown".into(),
        workspace: std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        context: None,
    });
    kudo_shim::HubClient::dial_recorded_session_with_credentials(
        &addr,
        token,
        info,
        parent.to_path_buf(),
        signing_key,
        access,
    )
    .await
    .map_err(|error| error.to_string())
}

async fn send_recorded_session(
    parent: &std::path::Path,
    session: &str,
    target: String,
    message_id: String,
    body: String,
) -> Result<(), String> {
    let exchange = async {
        let hub = dial_recorded_session(parent, session).await?;
        hub.send_session(target, message_id, body)
            .await
            .map_err(|error| error.to_string())
    };
    tokio::time::timeout(Duration::from_secs(3), exchange)
        .await
        .map_err(|_| "session send timed out".to_owned())?
}

async fn run_puppet_send(args: &[String]) -> i32 {
    let Ok((session, parent)) = puppet_target(args) else {
        return 2;
    };
    let (Some(target), Some(body)) = (arg_value(args, "--target"), arg_value(args, "--body"))
    else {
        eprintln!(
            "usage: kudo-shim puppet send [--session <id>] --target <id> --body <text> [--id <id>]"
        );
        return 2;
    };
    let message_id = match arg_value(args, "--id") {
        Some(id) => id.to_owned(),
        None => match kudo_agent::new_lease_id() {
            Ok(id) => id,
            Err(error) => {
                eprintln!("cannot create message id: {error}");
                return 1;
            }
        },
    };
    match send_recorded_session(
        &parent,
        &session,
        target.to_owned(),
        message_id.clone(),
        body.to_owned(),
    )
    .await
    {
        Ok(()) => {
            println!("delivered {message_id}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// `kudo-shim puppet line [--session <id>] [--no-cache]`: compact status line
/// for the human driving puppets. Runs in a status bar — never fails loudly
/// (always exits 0) and caches results for ~15s in the driver's state dir.
// implements: f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b@f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b
async fn run_puppet_line(args: &[String]) -> i32 {
    use std::collections::BTreeMap;

    use hub_protocol::SigningKey;
    use kudo_agent::puppet_progress::{ProgressThresholds, format_segment};
    use kudo_shim::puppet::{load_hub_hint, read_line_cache, write_line_cache};
    use kudo_shim::puppets::DEFAULT_PUPPETS_CONNECTOR;
    use kudo_shim::route::Target;

    let Ok((session, parent)) = puppet_target(args) else {
        return 0;
    };
    let Some(state) = kudo_shim::puppet::load(&parent, &session) else {
        return 0;
    };
    if !state.role.is_some_and(kudo_shim::puppet::Role::is_drive) || state.peers.is_empty() {
        return 0;
    }

    let now = u64::try_from(unix_now()).unwrap_or(0);
    let no_cache = args.iter().any(|arg| arg == "--no-cache");
    let ttl_secs = std::env::var("KUDO_PUPPET_LINE_CACHE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(15);
    if !no_cache && let Some(cached) = read_line_cache(&parent, &session, now, ttl_secs) {
        if !cached.is_empty() {
            println!("{cached}");
        }
        return 0;
    }

    let (hint_addr, hint_env, _) = load_hub_hint(&parent, &session);
    let addr = std::env::var("KUDO_HUB_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .or(hint_addr);
    let Some(addr) = addr else {
        println!("puppets: ?");
        return 0;
    };
    let file_vars = hint_env
        .or_else(kudo_shim::puppet::default_hub_env)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| parse_env_file(&text))
        .unwrap_or_default();
    let file_var = |key: &str| {
        std::env::var(key)
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                file_vars
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.clone())
            })
    };
    let token = file_var("HUB_AUTH_TOKEN");
    let signing_key = file_var("HUB_PRIVATE_KEY_FILE").and_then(|path| {
        SigningKey::from_private_file(kudo_agent::env::node_name(), path)
            .ok()
            .map(std::sync::Arc::new)
    });
    let access = file_var("CF_ACCESS_CLIENT_ID").zip(file_var("CF_ACCESS_CLIENT_SECRET"));

    let budget = Duration::from_secs(3);
    let thresholds = ProgressThresholds::from_env();
    let peers = state.peers;

    let fetch = async {
        let hub =
            kudo_shim::HubClient::dial_consumer_with_credentials(&addr, token, signing_key, access)
                .await?;
        let sessions = hub.sessions().await?;
        let by_id: BTreeMap<String, hub_protocol::SessionInfo> =
            sessions.into_iter().map(|s| (s.id.clone(), s)).collect();

        // Group peers by resolved node so each node is queried once.
        let mut by_node: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut peer_node: BTreeMap<String, String> = BTreeMap::new();
        for peer in &peers {
            let resolved_node = by_id
                .get(&peer.id)
                .map(|info| info.node.clone())
                .or_else(|| peer.node.clone());
            if let Some(node) = resolved_node {
                by_node
                    .entry(node.clone())
                    .or_default()
                    .push(peer.id.clone());
                peer_node.insert(peer.id.clone(), node);
            }
        }

        let mut records = BTreeMap::new();
        let mut failed_nodes = std::collections::BTreeSet::new();
        for (node, node_sessions) in by_node {
            match kudo_shim::puppets::progress(
                &hub,
                Target::node(&node),
                DEFAULT_PUPPETS_CONNECTOR,
                node_sessions,
            )
            .await
            {
                Ok(reply) => records.extend(reply.records),
                Err(_) => {
                    failed_nodes.insert(node);
                }
            }
        }

        let mut segments = Vec::with_capacity(peers.len());
        for peer in &peers {
            let label = by_id
                .get(&peer.id)
                .and_then(|info| {
                    std::path::Path::new(&info.workspace)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| {
                    let bare = peer
                        .id
                        .rsplit_once("::")
                        .map_or(peer.id.as_str(), |(_, r)| r);
                    bare.chars().take(8).collect()
                });
            if let Some(rec) = records.get(&peer.id) {
                segments.push(format_segment(&label, rec, now, &thresholds));
            } else if peer_node
                .get(&peer.id)
                .is_none_or(|n| failed_nodes.contains(n))
            {
                segments.push(format!("{label} ?"));
            } else {
                segments.push(format!("{label} #{} idle", peer.seq));
            }
        }
        Ok::<String, kudo_shim::ShimError>(segments.join(" | "))
    };

    match tokio::time::timeout(budget, fetch).await {
        Ok(Ok(line)) => {
            write_line_cache(&parent, &session, now, &line);
            if !line.is_empty() {
                println!("{line}");
            }
        }
        _ => {
            println!("puppets: ?");
        }
    }
    0
}

/// Parse simple `KEY=VALUE` lines from a sourced env file (no shell eval).
fn parse_env_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            if key.is_empty() || key.starts_with('#') {
                return None;
            }
            let value = value.trim().trim_matches(['"', '\'']).to_owned();
            Some((key.to_owned(), value))
        })
        .collect()
}

/// `kudo-shim puppet <enable|disable|status|state|release|notify>`.
// implements: 37f37525776c90d0ba6c498def6b492d4305260f9345940a17443782d76b81a6@527b0dcda37800178b10277fd34304bb3e1500fabbae4047672a314297e65d9a
async fn run_puppet(args: &[String]) -> i32 {
    use kudo_shim::puppet::Role;

    let Some(command) = args.first().map(String::as_str) else {
        eprintln!(
            "usage: kudo-shim puppet <enable|disable|status|state|release|notify> [--session <id>]"
        );
        return 2;
    };
    if command == "spawn" {
        return run_puppet_spawn(&args[1..]).await;
    }
    if command == "pool-release" {
        return run_puppet_pool_release(&args[1..]).await;
    }
    if command == "enter" {
        return run_puppet_enter(&args[1..]);
    }
    if command == "notify" {
        return run_puppet_notify(&args[1..]).await;
    }
    if command == "send" {
        return run_puppet_send(&args[1..]).await;
    }
    if command == "line" {
        return run_puppet_line(&args[1..]).await;
    }
    if command == "hook" {
        return install_wake_hook(args);
    }
    let (session, parent) = match puppet_target(args) {
        Ok(target) => target,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    match command {
        "enable" => {
            let role = match arg_value(args, "--role") {
                Some("target") => Role::Target,
                Some("drive") => Role::Drive,
                Some("both") => Role::Both,
                other => {
                    eprintln!(
                        "usage: kudo-shim puppet enable --role target|drive|both [--code 123456]"
                    );
                    if let Some(other) = other {
                        eprintln!("unknown role `{other}`");
                    }
                    return 2;
                }
            };
            let code = match arg_value(args, "--code") {
                Some(raw) => match normalized_code(raw) {
                    Some(code) => Some(code),
                    None => {
                        eprintln!("a code is six digits, 000000–999999");
                        return 2;
                    }
                },
                None => None,
            };
            let enabled = match kudo_shim::puppet::load(&parent, &session) {
                Some(existing) => match (role, existing.role) {
                    (Role::Both, _) => {
                        let state = existing.with_drive_added().with_target_added(code);
                        kudo_shim::puppet::save(&parent, &session, &state).map(|()| state)
                    }
                    // Adding target to a drive session (or re-entering) keeps
                    // peers; adding drive to a target session keeps pairing.
                    (Role::Target, Some(current)) if current.is_drive() => {
                        let state = existing.with_target_added(code);
                        kudo_shim::puppet::save(&parent, &session, &state).map(|()| state)
                    }
                    (Role::Drive, Some(current)) if current.is_target() => {
                        let state = existing.with_drive_added();
                        kudo_shim::puppet::save(&parent, &session, &state).map(|()| state)
                    }
                    _ => kudo_shim::puppet::enable(&parent, &session, role, code),
                },
                None => kudo_shim::puppet::enable(&parent, &session, role, code),
            };
            match enabled {
                Ok(state) => {
                    println!("id={session}");
                    println!("role={}", state.role.map_or("", Role::as_str));
                    if let Some(code) = state.status_code() {
                        println!("code={code}");
                    }
                    if let Some(nonce) = state.nonce {
                        println!("nonce={nonce}");
                    }
                    0
                }
                Err(error) => {
                    eprintln!("cannot write puppet state: {error}");
                    1
                }
            }
        }
        "disable" => {
            kudo_shim::puppet::disable(&parent, &session);
            println!("puppet off. id={session}");
            0
        }
        "status" => match kudo_shim::puppet::load(&parent, &session) {
            Some(state) => {
                println!("id={session}");
                println!("role={}", state.role.map_or("", Role::as_str));
                if let Some(code) = state.status_code() {
                    println!("code={code}");
                }
                println!("controller={}", state.controller.as_deref().unwrap_or(""));
                println!("target={}", state.target.as_deref().unwrap_or(""));
                println!("seq={}", state.target_seq_value());
                println!("started_seq={}", state.started_seq);
                if state.role.is_some_and(Role::is_both) {
                    println!("target_seq={}", state.target_seq);
                    if let Some(code) = state.target_code.as_deref() {
                        println!("target_code={code}");
                    }
                }
                println!("nonce={}", state.nonce.as_deref().unwrap_or(""));
                for peer in &state.peers {
                    let mut line = format!(
                        "peer={} code={} seq={}",
                        peer.id,
                        peer.code.as_deref().unwrap_or(""),
                        peer.seq
                    );
                    if let Some(job) = &peer.job {
                        line.push_str(&format!(" job={job}"));
                    }
                    if let Some(node) = &peer.node {
                        line.push_str(&format!(" node={node}"));
                    }
                    if let Some(worktree) = &peer.worktree {
                        line.push_str(&format!(" worktree={worktree}"));
                    }
                    if let Some(branch) = &peer.branch {
                        line.push_str(&format!(" branch={branch}"));
                    }
                    if let Some(owner) = &peer.owner {
                        line.push_str(&format!(" owner={owner}"));
                    }
                    println!("{line}");
                }
                0
            }
            None => {
                println!("puppet off. id={session}");
                0
            }
        },
        "state" => {
            let Some(mut state) = kudo_shim::puppet::load(&parent, &session) else {
                eprintln!("puppet off. id={session}");
                return 1;
            };
            if !state
                .role
                .is_some_and(|role| role.is_target() || role.is_drive())
            {
                eprintln!("puppet off. id={session}");
                return 1;
            }
            let mut recorded_controller = None;
            if args.iter().any(|arg| arg == "--controller") {
                let Some(value) = arg_value(args, "--controller") else {
                    eprintln!("--controller needs a session id");
                    return 2;
                };
                if state.controller.as_deref() != Some(value) {
                    state.started_seq = 0;
                }
                state.controller = Some(value.to_owned());
                recorded_controller = Some(value.to_owned());
            }
            let mut seq = None;
            if args.iter().any(|arg| arg == "--seq") {
                let Some(value) = arg_value(args, "--seq") else {
                    eprintln!("--seq needs a number");
                    return 2;
                };
                match value.parse::<u64>() {
                    Ok(value) => seq = Some(value),
                    Err(_) => {
                        eprintln!("--seq takes a number");
                        return 2;
                    }
                }
            }
            let has_code = args.iter().any(|arg| arg == "--code");
            let code = match arg_value(args, "--code") {
                Some(raw) => match normalized_code(raw) {
                    Some(code) => Some(code),
                    None => {
                        eprintln!("--code takes six digits, 000000–999999");
                        return 2;
                    }
                },
                None if has_code => {
                    eprintln!("--code needs a six-digit code");
                    return 2;
                }
                None => None,
            };
            let mut job = None;
            if args.iter().any(|arg| arg == "--job") {
                let Some(value) = arg_value(args, "--job").filter(|v| !v.trim().is_empty()) else {
                    eprintln!("--job needs a job id");
                    return 2;
                };
                job = Some(value.to_owned());
            }
            let mut node = None;
            if args.iter().any(|arg| arg == "--node") {
                let Some(value) = arg_value(args, "--node").filter(|v| !v.trim().is_empty()) else {
                    eprintln!("--node needs a node name");
                    return 2;
                };
                node = Some(value.to_owned());
            }
            let mut owner = None;
            if args.iter().any(|arg| arg == "--owner") {
                let Some(value) = arg_value(args, "--owner").filter(|v| !v.trim().is_empty())
                else {
                    eprintln!("--owner needs a path");
                    return 2;
                };
                owner = Some(value.to_owned());
            }
            let mut worktree = None;
            if args.iter().any(|arg| arg == "--worktree") {
                let Some(value) = arg_value(args, "--worktree").filter(|v| !v.trim().is_empty())
                else {
                    eprintln!("--worktree needs a path");
                    return 2;
                };
                worktree = Some(value.to_owned());
            }
            let mut branch = None;
            if args.iter().any(|arg| arg == "--branch") {
                let Some(value) = arg_value(args, "--branch").filter(|v| !v.trim().is_empty())
                else {
                    eprintln!("--branch needs a branch name");
                    return 2;
                };
                branch = Some(value.to_owned());
            }
            let has_target = args.iter().any(|arg| arg == "--target");
            let updates_peer = has_target && state.role.is_some_and(Role::is_drive);
            if has_target {
                let Some(target) = arg_value(args, "--target").filter(|id| !id.trim().is_empty())
                else {
                    eprintln!("--target needs a session id");
                    return 2;
                };
                if updates_peer {
                    state.record_peer(target, code, seq);
                    if job.is_some() || node.is_some() {
                        state.set_peer_spawn(target, job, node);
                    }
                    if worktree.is_some() || branch.is_some() {
                        state.set_peer_worktree(target, worktree, branch);
                    }
                    if owner.is_some() {
                        state.set_peer_owner(target, owner);
                    }
                } else {
                    state.target = Some(target.to_owned());
                    if let Some(code) = code {
                        state.code = Some(code);
                    }
                    if let Some(seq) = seq {
                        state.seq = seq;
                    }
                }
            } else {
                if let Some(code) = code {
                    state.set_target_code(code);
                }
                if let Some(seq) = seq {
                    state.set_target_seq(seq);
                }
            }
            match kudo_shim::puppet::save(&parent, &session, &state) {
                Ok(()) => {
                    if state.role.is_some_and(Role::is_target) {
                        if !updates_peer && state.target_seq_value() >= state.started_seq {
                            kudo_shim::puppet::mark_progress_idle(&parent, &session);
                        }
                        if let Some(controller) = recorded_controller.as_deref() {
                            kudo_shim::puppet::write_controller_file_best_effort(controller);
                            kudo_shim::puppet::rename_zellij_session_best_effort(
                                controller, &session,
                            );
                        }
                    }
                    0
                }
                Err(error) => {
                    eprintln!("cannot write puppet state: {error}");
                    1
                }
            }
        }
        // implements: ed27586339a56999472940bf08ae8e202b6bcdee1f1af9eeb2ad9e3db72abb9c
        "release" => {
            let Some(mut state) = kudo_shim::puppet::load(&parent, &session) else {
                eprintln!("puppet off. id={session}");
                return 1;
            };
            if !state.role.is_some_and(Role::is_drive) {
                eprintln!("puppet release is for a drive session; use puppet disable");
                return 2;
            }
            let target = if args.iter().any(|arg| arg == "--target") {
                match arg_value(args, "--target").filter(|id| !id.trim().is_empty()) {
                    Some(target) => target.to_owned(),
                    None => {
                        eprintln!("--target needs a session id");
                        return 2;
                    }
                }
            } else if let Some(target) = state.target.clone() {
                target
            } else {
                eprintln!("no puppet target recorded for {session}");
                return 1;
            };
            let Some(removed) = state.remove_peer(&target) else {
                eprintln!("target {target} is not recorded for {session}");
                return 1;
            };
            if state.peers.is_empty() {
                if let Some(remaining) = state.remove_role(Role::Drive) {
                    // A both-role session keeps its target capability, code,
                    // pairing and wake alive after the last peer leaves.
                    match kudo_shim::puppet::save(&parent, &session, &state) {
                        Ok(()) => {
                            println!("released={}", removed.id);
                            println!("role={}", remaining.as_str());
                            0
                        }
                        Err(error) => {
                            eprintln!("cannot write puppet state: {error}");
                            1
                        }
                    }
                } else {
                    kudo_shim::puppet::disable(&parent, &session);
                    println!("released={}", removed.id);
                    println!("puppet off. id={session}");
                    0
                }
            } else {
                match kudo_shim::puppet::save(&parent, &session, &state) {
                    Ok(()) => {
                        println!("released={}", removed.id);
                        for peer in &state.peers {
                            println!("remaining={}", peer.id);
                        }
                        0
                    }
                    Err(error) => {
                        eprintln!("cannot write puppet state: {error}");
                        1
                    }
                }
            }
        }
        "exit" => {
            let Some(mut state) = kudo_shim::puppet::load(&parent, &session) else {
                eprintln!("puppet off. id={session}");
                return 1;
            };
            let role = arg_value(args, "--role").unwrap_or("all");
            let had_target = state.role.is_some_and(Role::is_target);
            let removed = match role {
                "target" => Role::Target,
                "drive" => Role::Drive,
                "all" => Role::Both,
                other => {
                    eprintln!(
                        "usage: kudo-shim puppet exit [--role target|drive|all] [--session <id>]"
                    );
                    eprintln!("unknown role `{other}`");
                    return 2;
                }
            };
            match state.remove_role(removed) {
                Some(remaining) => match kudo_shim::puppet::save(&parent, &session, &state) {
                    Ok(()) => {
                        if had_target && !remaining.is_target() {
                            kudo_shim::puppet::mark_progress_idle(&parent, &session);
                        }
                        println!("role={}", remaining.as_str());
                        0
                    }
                    Err(error) => {
                        eprintln!("cannot write puppet state: {error}");
                        1
                    }
                },
                None => {
                    kudo_shim::puppet::disable(&parent, &session);
                    println!("puppet off. id={session}");
                    0
                }
            }
        }
        other => {
            eprintln!(
                "usage: kudo-shim puppet <enable|enter|exit|disable|status|state|release> [--session <id>]"
            );
            eprintln!("unknown command `{other}`");
            2
        }
    }
}

fn run_kimi_input() -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut bytes = [0; 4096];
    loop {
        let read = input.read(&mut bytes)?;
        if read == 0 {
            return output.flush();
        }
        for byte in &bytes[..read] {
            if matches!(*byte, b'\r' | b'\n') {
                output.write_all(b"\x1b[13u")?;
            } else {
                output.write_all(&[*byte])?;
            }
        }
        output.flush()?;
    }
}

/// Seconds since the Unix epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
