//! The console server's state: one context store (with this machine's
//! mirror), and the hub — for nodes, and for the loop's events, which bump a
//! version the page waits on.
//!
//! implements: 03045b42c8f5eb9f6b68ffe4b372e8560b43d4da21c4a77c6ddab998713b7c6d@03045b42c8f5eb9f6b68ffe4b372e8560b43d4da21c4a77c6ddab998713b7c6d
//! implements: 1915546ff9a9c5d37b444c880e04ceb50ef92a8d5e6b018a086a871c79560c6e@3562cfa8de559d6d7780429d903d52034be66082504d3e7e68120ff09bd272c9

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dioxus::prelude::ServerFnError;
use kudo_context::ContextStore;

use crate::model::{
    ConsoleData, IntakeNoteView, JobOutput, NodeJobs, NodeView, PaneRef, TerminalView,
};

/// Bumped by every event the hub carries under `kudo/`, and by the console's
/// own writes.
static VERSION: AtomicU64 = AtomicU64::new(1);
static MOVED: OnceLock<tokio::sync::Notify> = OnceLock::new();
static FOLLOWING: OnceLock<()> = OnceLock::new();
/// One store for the server's life, so its mirror spacing and offline backoff
/// hold across requests.
static STORE: Mutex<Option<Arc<ContextStore>>> = Mutex::new(None);
static HUB: OnceLock<Arc<kudo_shim::HubClient>> = OnceLock::new();

fn moved() -> &'static tokio::sync::Notify {
    MOVED.get_or_init(tokio::sync::Notify::new)
}

fn bump() {
    VERSION.fetch_add(1, Ordering::Relaxed);
    moved().notify_waiters();
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Refuse what another web page could make a browser send.
pub(crate) async fn guarded() -> Result<(), ServerFnError> {
    use dioxus::fullstack::{FullstackContext, HeaderMap, Method};
    let headers = FullstackContext::extract::<HeaderMap, _>().await?;
    let method = FullstackContext::extract::<Method, _>().await?;
    crate::guard::allowed(&method, &headers).map_err(ServerFnError::new)
}

fn store() -> Result<Arc<ContextStore>, String> {
    let mut held = STORE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(store) = held.as_ref() {
        return Ok(store.clone());
    }
    let dir = kudo_shim::cli::default_store_dir()
        .ok_or_else(|| "cannot find the context store: set KUDO_CONTEXT_STORE".to_owned())?;
    let store = Arc::new(kudo_shim::cli::open_store(
        &dir,
        kudo_shim::cli::mirror_from_env().as_deref(),
        true,
    )?);
    *held = Some(store.clone());
    Ok(store)
}

pub(crate) async fn console_data(selected: Option<String>) -> ConsoleData {
    follow_events();
    // The store's reads (and its mirror's syncs) block: off the runtime.
    let read = tokio::task::spawn_blocking(move || {
        store().and_then(|store| {
            let at = now();
            let mut data = crate::views::console(&store, selected, at);
            let pending = store.pending_mcp(at).map_err(|e| e.to_string())?;
            data.mcp_approvals = crate::views::mcp_approvals(pending, at);
            Ok(data)
        })
    })
    .await;
    let mut data = match read {
        Ok(Ok(data)) => data,
        Ok(Err(e)) => ConsoleData {
            error: Some(e),
            ..ConsoleData::default()
        },
        Err(e) => ConsoleData {
            error: Some(e.to_string()),
            ..ConsoleData::default()
        },
    };
    data.nodes = nodes().await;
    match intake_notes().await {
        Ok(notes) => data.intake = notes,
        Err(error) => data.error = Some(error),
    }
    (data.approvals, data.approvals_unknown) = approvals(&data.nodes).await;
    data
}

/// Every node's jobs waiting for a verdict, named by the context that asked,
/// asked of all nodes at once; and the nodes whose queue could not be read.
// implements: kudo:daf63591a53811da5e761c847a528776758b90ee07fc55f8c16ce14789be1f44
async fn approvals(nodes: &[NodeView]) -> (Vec<crate::model::ApprovalView>, Vec<String>) {
    if nodes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Ok(hub) = hub().await else {
        return (Vec::new(), nodes.iter().map(|n| n.id.clone()).collect());
    };
    let asks = nodes.iter().map(|node| {
        let hub = &hub;
        async move {
            let ask = kudo_shim::jobs::pending(
                hub,
                kudo_shim::route::Target::node(node.id.clone()),
                kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
            );
            let got = tokio::time::timeout(Duration::from_secs(2), ask).await;
            (node.id.clone(), got)
        }
    });
    let mut pending = Vec::new();
    let mut unknown = Vec::new();
    for (node, got) in futures_util::future::join_all(asks).await {
        match got {
            Ok(Ok(reply)) => pending.extend(reply.jobs.into_iter().map(|j| (node.clone(), j))),
            _ => unknown.push(node),
        }
    }
    if pending.is_empty() {
        return (Vec::new(), unknown);
    }
    let asked = tokio::task::spawn_blocking(|| {
        store()
            .ok()
            .and_then(|s| crate::views::job_contexts(&s).ok())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    (crate::views::approvals(pending, &asked), unknown)
}

/// The human's verdict on a waiting job, sent as the console; what it led to.
pub(crate) async fn decide(
    node: String,
    job: String,
    verdict: String,
    edited: Option<Vec<String>>,
) -> Result<String, String> {
    let wire = crate::views::verdict_from(&verdict)
        .ok_or_else(|| format!("{verdict:?} is not a verdict"))?;
    // An edit is a whole argv: an empty one is refused, never read as "no
    // edit" (which would approve the original command).
    if edited.as_ref().is_some_and(Vec::is_empty) {
        return Err("an edited command cannot be empty".into());
    }
    let hub = hub().await?;
    let reply = kudo_shim::jobs::decide(
        &hub,
        kudo_shim::route::Target::node(node),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::DecideRequest {
            id: job.clone(),
            verdict: wire,
            edited_argv: edited.unwrap_or_default(),
            caller: moco_job::wire::WireCaller::Console,
        },
    )
    .await;
    // Either way the queue moved (or was stale): read it again.
    bump();
    let reply = reply.map_err(|e| e.to_string())?;
    Ok(format!(
        "job {job}: {} under {}",
        kudo_shim::jobs::status_word(&reply.status),
        kudo_shim::jobs::verdict_word(reply.verdict)
    ))
}

/// The author's single-use verdict on one parked MCP call.
pub(crate) async fn decide_mcp(request: String, verdict: String) -> Result<String, String> {
    let verdict = match verdict.as_str() {
        "allow-once" => kudo_context::McpVerdict::Allow,
        "deny-once" => kudo_context::McpVerdict::Deny,
        _ => return Err(format!("{verdict:?} is not a single-use MCP verdict")),
    };
    let decided = tokio::task::spawn_blocking(move || {
        let store = store()?;
        let at = now();
        let request = store
            .pending_mcp(at)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|pending| pending.id == request)
            .ok_or_else(|| "the MCP request is no longer waiting".to_owned())?;
        store
            .decide_mcp(&request.context, &request.id, verdict, at)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(format!("MCP request {}: {verdict:?}", request.id))
    })
    .await
    .map_err(|e| e.to_string())??;
    bump();
    Ok(decided)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// A node's governed jobs and effective rules, in words; a node that cannot be
/// read says why.
// implements: 2d5dba56c923d44ea12676229e18088a19394679ab5dfcbbb25b10b08b438655@2d5dba56c923d44ea12676229e18088a19394679ab5dfcbbb25b10b08b438655
// implements: 1e1653b56492ba38217e53c4e0ef62a1a9fc9eb5211f5fb62d2314c9915b6c1d@1e1653b56492ba38217e53c4e0ef62a1a9fc9eb5211f5fb62d2314c9915b6c1d
pub(crate) async fn node_jobs(node: String) -> NodeJobs {
    let hub = match hub().await {
        Ok(hub) => hub,
        Err(e) => {
            return NodeJobs {
                node,
                error: Some(e.clone()),
                rules_error: Some(e),
                ..NodeJobs::default()
            };
        }
    };
    let jobs_ask = kudo_shim::jobs::list(
        &hub,
        kudo_shim::route::Target::node(node.clone()),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
    );
    let rules_ask = kudo_shim::rules::list(
        &hub,
        kudo_shim::route::Target::node(node.clone()),
        kudo_shim::rules::DEFAULT_RULES_CONNECTOR,
    );
    let (jobs, rules) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(3), jobs_ask),
        tokio::time::timeout(Duration::from_secs(3), rules_ask),
    );
    let (jobs, error) = match jobs {
        Ok(Ok(reply)) => (crate::views::job_views(reply.jobs, now_ms()), None),
        Ok(Err(e)) => (Vec::new(), Some(e.to_string())),
        Err(_) => (Vec::new(), Some(format!("{node} did not answer"))),
    };
    let (rules, rules_error) = match rules {
        Ok(Ok(reply)) => (Some(rules_view(reply)), None),
        Ok(Err(e)) => (None, Some(e.to_string())),
        Err(_) => (None, Some(format!("{node} did not answer"))),
    };
    NodeJobs {
        node,
        jobs,
        error,
        rules,
        rules_error,
    }
}

fn rules_view(reply: kudo_shim::rules::RulesReply) -> crate::model::NodeRulesView {
    crate::model::NodeRulesView {
        allowed_root: reply.allowed_root,
        approval_timeout_s: reply.approval_timeout_s,
        seed_path: reply.seed_path,
        standing_path: reply.standing_path,
        rules: reply
            .rules
            .into_iter()
            .map(|r| crate::model::NodeRuleView {
                disposition: r.disposition,
                argv: r.argv,
                sources: r.sources,
            })
            .collect(),
    }
}

/// A job's output from `offset`.
pub(crate) async fn job_output(
    node: String,
    job: String,
    offset: u64,
) -> Result<JobOutput, String> {
    let hub = hub().await?;
    let reply = kudo_shim::jobs::tail(
        &hub,
        kudo_shim::route::Target::node(node.clone()),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::TailRequest {
            id: job.clone(),
            offset,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(crate::views::job_output(&node, &job, &reply))
}

/// Kill a job, as the console; what it led to. Only a job the node lists as
/// still waiting or running: an id from a stale page kills nothing.
pub(crate) async fn kill_job(node: String, job: String) -> Result<String, String> {
    let listed = node_jobs(node.clone()).await;
    if let Some(e) = listed.error {
        return Err(e);
    }
    if !listed.jobs.iter().any(|j| j.id == job && j.live) {
        return Err(format!("job {job} on {node} is not running"));
    }
    let hub = hub().await?;
    let reply = kudo_shim::jobs::kill(
        &hub,
        kudo_shim::route::Target::node(node.clone()),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::KillRequest {
            id: job,
            caller: moco_job::wire::WireCaller::Console,
        },
    )
    .await;
    bump();
    let reply = reply.map_err(|e| e.to_string())?;
    Ok(format!("job {} on {node}: asked to stop", reply.id))
}

/// A recorded pane's screen.
pub(crate) async fn pane_screen(pane: PaneRef) -> Result<TerminalView, String> {
    let screen = screen(&pane).await?;
    Ok(TerminalView { pane, screen })
}

/// Whether the console recorded this pane: typing reaches only panes it
/// started, never any job on any node.
async fn recorded(pane: &PaneRef) -> Result<bool, String> {
    let pane = pane.clone();
    tokio::task::spawn_blocking(move || {
        let store = store()?;
        for card in store.contexts().map_err(|e| e.to_string())? {
            let panes = store.panes(&card.id).map_err(|e| e.to_string())?;
            if panes
                .iter()
                .any(|p| p.node == pane.node && p.job == pane.job)
            {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The process's hub, dialled within two seconds and reused until it redials itself.
async fn hub() -> Result<Arc<kudo_shim::HubClient>, String> {
    let addr = kudo_shim::hub_addr_from_env().ok_or("no hub: set KUDO_HUB_ADDR")?;
    if let Some(hub) = HUB.get() {
        return Ok(hub.clone());
    }
    match tokio::time::timeout(
        Duration::from_secs(2),
        kudo_shim::HubClient::dial_consumer(&addr),
    )
    .await
    {
        Ok(Ok(hub)) => {
            let hub = Arc::new(hub);
            if HUB.set(hub.clone()).is_ok() {
                Ok(hub)
            } else {
                HUB.get()
                    .cloned()
                    .ok_or_else(|| "the hub connection was not retained".to_owned())
            }
        }
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("the hub at {addr} did not answer")),
    }
}

/// A pane's screen, as its node renders it.
async fn screen(pane: &PaneRef) -> Result<String, String> {
    let hub = hub().await?;
    let reply = kudo_shim::jobs::screen(
        &hub,
        kudo_shim::Target::node(pane.node.clone()),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::ScreenRequest {
            id: pane.job.clone(),
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&reply.bytes).into_owned())
}

/// Start a worker in a pane on `node`; the pane. The launch policy is the
/// shim's — the console only calls it.
pub(crate) async fn start_worker(context: String, node: String) -> Result<PaneRef, String> {
    let store = tokio::task::spawn_blocking(store)
        .await
        .map_err(|e| e.to_string())??;
    let hub = hub().await?;
    let pane = kudo_shim::panes::start(&hub, store, &context, &node, now()).await?;
    bump();
    Ok(PaneRef {
        node: pane.node,
        job: pane.job,
    })
}

/// Type into a pane, as the console.
pub(crate) async fn type_into(node: String, job: String, bytes: Vec<u8>) -> Result<(), String> {
    let pane = PaneRef { node, job };
    if !recorded(&pane).await? {
        return Err("that is not a pane this console started".to_owned());
    }
    let PaneRef { node, job } = pane;
    let hub = hub().await?;
    kudo_shim::jobs::input(
        &hub,
        kudo_shim::Target::node(node),
        kudo_shim::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::InputRequest {
            id: job,
            bytes,
            caller: moco_job::wire::WireCaller::Console,
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// The nodes the hub reaches; none when no hub is configured, it is down, or
/// it does not answer within two seconds.
async fn nodes() -> Vec<NodeView> {
    let ask = async {
        let hub = hub().await.ok()?;
        hub.topology().await.ok()
    };
    match tokio::time::timeout(Duration::from_secs(2), ask).await {
        Ok(Some(snapshot)) => {
            let named = kudo_shim::panes::worker_nodes_from(|k| std::env::var(k).ok());
            snapshot
                .nodes
                .into_iter()
                .map(|n| NodeView {
                    may_start: kudo_shim::panes::may_start(&n.node.0, named.as_deref()),
                    id: n.node.0,
                    links: n.links.into_iter().map(|l| l.link.0).collect(),
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

pub(crate) async fn enqueue(context: String, ask: String) -> Result<String, String> {
    let said = tokio::task::spawn_blocking(move || {
        let dir = kudo_shim::cli::default_store_dir()
            .ok_or_else(|| "cannot find the context store: set KUDO_CONTEXT_STORE".to_owned())?;
        kudo_shim::cli::context_with(
            &dir,
            kudo_shim::cli::mirror_from_env().as_deref(),
            kudo_shim::hub_addr_from_env().as_deref(),
            &["enqueue".to_owned(), context, ask],
            now(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    bump();
    Ok(said)
}

pub(crate) async fn wait_version(after: u64) -> u64 {
    follow_events();
    let now = VERSION.load(Ordering::Relaxed);
    if now != after {
        return now;
    }
    let _ = tokio::time::timeout(crate::connection::POLL_HOLD, moved().notified()).await;
    VERSION.load(Ordering::Relaxed)
}

/// The event version now, without waiting or touching the store: the cheap
/// probe a resumed page makes before it reads.
pub(crate) fn console_version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Subscribe once to the hub's `kudo/` events; each one bumps the version.
/// When an established subscription ends (hub restart, dropped for falling
/// behind) the version is bumped once — whatever was missed is re-read — and
/// it subscribes again. A hub that cannot subscribe at all (absent, too old
/// for events) is retried with backoff and bumps nothing: no hidden timer.
fn follow_events() {
    if FOLLOWING.set(()).is_err() {
        return;
    }
    let Some(addr) = kudo_shim::hub_addr_from_env() else {
        return;
    };
    tokio::spawn(async move {
        let mut wait = Duration::from_secs(2);
        loop {
            if follow_once(&addr).await {
                bump();
                wait = Duration::from_secs(2);
            } else {
                wait = (wait * 2).min(Duration::from_secs(60));
            }
            tokio::time::sleep(wait).await;
        }
    });
}

/// Follow one authenticated subscription until it ends; whether it was ever live.
async fn follow_once(addr: &str) -> bool {
    let Ok(client) = kudo_shim::HubClient::dial_consumer(addr).await else {
        return false;
    };
    follow_client(&client).await
}

async fn follow_client(client: &kudo_shim::HubClient) -> bool {
    let (mut rx, subscription) = client.subscribe_events("kudo/".to_owned()).await;
    // The hub's first event says the subscription is live.
    let live = matches!(
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await,
        Ok(Ok(Some(_)))
    );
    if live {
        while let Ok(Some(_event)) = rx.recv().await {
            bump();
        }
    }
    subscription.abort();
    live
}

fn intake_node() -> String {
    std::env::var("KUDO_INTAKE_NODE").unwrap_or_else(|_| "edger".into())
}

fn intake_target() -> String {
    std::env::var("KUDO_INTAKE_TARGET").unwrap_or_else(|_| "kudo".into())
}

async fn intake_notes() -> Result<Vec<IntakeNoteView>, String> {
    let hub = hub().await?;
    let reply = kudo_shim::intake::list(
        &hub,
        &intake_node(),
        &intake_target(),
        "1970-01-01T00:00:00Z",
    )
    .await
    .map_err(|error| error.to_string())?;
    let kudo_intake::IntakeReply::Listed { notes } = reply else {
        return Err("the intake connector returned the wrong reply".into());
    };
    Ok(notes
        .into_iter()
        .map(|note| IntakeNoteView {
            note_id: note.note_id,
            kino_id: note.kino_id,
            title: note.title,
            body: note.body,
            author: note.author,
            machine: note.machine,
            session: note.session,
            created_at: note.created_at,
            received_at: note.received_at,
            unreviewed: note.unreviewed,
        })
        .collect())
}

pub(crate) async fn start_implementation(note_id: String, node: String) -> Result<String, String> {
    let notes = intake_notes().await?;
    let note = notes
        .into_iter()
        .find(|note| note.note_id == note_id || note.kino_id == note_id)
        .ok_or_else(|| format!("intake note {note_id:?} was not found"))?;
    if !note.unreviewed {
        return Err("this note is already reviewed".into());
    }
    let named = kudo_shim::panes::worker_nodes_from(|key| std::env::var(key).ok());
    if !kudo_shim::panes::may_start(&node, named.as_deref()) {
        return Err(format!("this console may not start workers on {node}"));
    }
    let store = tokio::task::spawn_blocking(store)
        .await
        .map_err(|error| error.to_string())??;
    let at = now();
    bump();
    crate::intake::apply_implementation(&store, &note, &node, at)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use hub::ServedHub;

    use super::{follow_client, follow_once};

    #[tokio::test(flavor = "multi_thread")]
    async fn follow_once_closes_connections_when_hub_refuses_unauthenticated() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address").to_string();
        let live = Arc::new(AtomicUsize::new(0));
        let counting = live.clone();
        let _accept = tokio::spawn(async move {
            let hub = ServedHub::new().with_auth_token("secret");
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let live = counting.clone();
                let hub = hub.clone();
                tokio::spawn(async move {
                    let _ = hub::serve::serve_connection_with(
                        hub,
                        vox::transport::tcp::StreamLink::tcp(socket),
                        move |handle| {
                            live.fetch_add(1, Ordering::SeqCst);
                            tokio::spawn(async move {
                                handle.closed().await;
                                live.fetch_sub(1, Ordering::SeqCst);
                            });
                        },
                    )
                    .await;
                });
            }
        });

        for _ in 0..4 {
            assert!(
                !follow_once(&addr).await,
                "unauthenticated follow_once must not report live"
            );
        }
        for _ in 0..100 {
            if live.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            live.load(Ordering::SeqCst),
            0,
            "follow_once leaked connections"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn follow_client_authenticates_receives_events_and_closes_on_drop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address").to_string();
        let live = Arc::new(AtomicUsize::new(0));
        let counting = live.clone();
        let hub = ServedHub::new().with_auth_token("secret");
        let hub_for_server = hub.clone();
        let _accept = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let live = counting.clone();
                let hub = hub_for_server.clone();
                tokio::spawn(async move {
                    let _ = hub::serve::serve_connection_with(
                        hub,
                        vox::transport::tcp::StreamLink::tcp(socket),
                        move |handle| {
                            live.fetch_add(1, Ordering::SeqCst);
                            tokio::spawn(async move {
                                handle.closed().await;
                                live.fetch_sub(1, Ordering::SeqCst);
                            });
                        },
                    )
                    .await;
                });
            }
        });

        let before = super::VERSION.load(Ordering::Relaxed);
        let client = kudo_shim::HubClient::dial_consumer_with_token(&addr, "secret")
            .await
            .expect("authenticated dial");
        let follower = tokio::spawn(async move { follow_client(&client).await });

        // Wait until the authenticated connection is live, then publish an event
        // and confirm the console version bumps.
        let mut bumped = false;
        for _ in 0..50 {
            let _ = hub
                .publish(hub_protocol::HubEvent {
                    topic: "kudo/test".to_owned(),
                    payload: Vec::new(),
                })
                .await;
            if super::VERSION.load(Ordering::Relaxed) > before {
                bumped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(bumped, "authenticated follow_client should bump VERSION on kudo/ event");

        // Cancelling the follower drops HubClient and closes its socket.
        follower.abort();
        let _ = follower.await;
        for _ in 0..100 {
            if live.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(live.load(Ordering::SeqCst), 0, "dropped follower leaked connection");
    }
}
