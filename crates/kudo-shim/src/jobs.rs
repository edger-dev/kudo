//! Talking to a job connector on a node.
//!
//! Every function here is encode → route → decode, with the **engine's** request
//! and reply types. What crosses the hub is bytes and nothing else.
//!
//! **This module never names `facet::Facet`.** moco's wire types derive *moco's*
//! facet (0.43); this crate's `facet` is hub's (0.50), and they are different
//! traits with the same name. Writing a generic helper bounded by the local
//! `Facet` therefore does not compile against the engine's types — which is the
//! version skew showing up as a compile error, exactly where it should. Concrete
//! types, encoded and decoded by the engine's own functions, keep the bound
//! inside moco where it resolves correctly.
//!
//! implements: 121ac6ebe48b717b93e775f5a0526076a9230ec0e10e748dbcbaf181bf758120

use hub_protocol::routing::RoutedCall;
use moco_job::wire::{
    ClearReply, ClearRequest, EnsureReply, EnsureRequest, KillReply, KillRequest, ListReply,
    MachineReply, MachineRequest, RestartRequest, ScreenReply, ScreenRequest, StartNamedRequest,
    StartReply, StartRequest, StatsReply, StatsRequest, TailReply, TailRequest, WireCaller,
};
use moco_job::wire::{
    DecideReply, DecideRequest, PendingReply, PendingRequest, WaitReply, WaitRequest,
};

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::route::Target;

/// The connector id a node conventionally offers its job substrate under.
///
/// A default rather than a discovery rule: an explicit id is one argument a
/// caller can always override, whereas inferring which connector "is" the job
/// one would be a rule that has to live somewhere and be right everywhere.
pub const DEFAULT_JOB_CONNECTOR: &str = "jobs-0";

/// The cwd an ad-hoc start sends when the caller named none.
///
/// On its own node the shim sends its own directory — the session's project,
/// inherited for free because the shim runs as the session's child. Anywhere
/// else that path does not exist, so it sends none and the node runs the job
/// in its allowed root. A link is another process of the same node, on the
/// same machine, so only the node's name decides. The names are those of the
/// shim's own hub, where a bare name is a node on this hub.
///
/// implements: 213c9b96650e507051c35dd2d9f71d5d8ba6bb3e8c4ec72b2a9e1b6b7f460104@b6cfc7656b31f14e3569d756e5cf9973fae48ad732620e374c6b81d3bb0e35a4
pub fn adhoc_cwd(
    target_node: &str,
    own_node: &str,
    own_dir: std::io::Result<std::path::PathBuf>,
) -> Result<String, ShimError> {
    if target_node != own_node {
        return Ok(String::new());
    }
    own_dir
        .map(|d| d.to_string_lossy().into_owned())
        .map_err(|e| {
            ShimError::Hub(format!(
                "no cwd was given and this session's own directory could not be read: {e}"
            ))
        })
}

/// Who this shim is, for the engine's write scoping.
///
/// Always a **session**, identified by the directory the shim was launched in —
/// which is the session's project directory, inherited for free. There is
/// deliberately no way for this function to return `Console`: global write
/// authority belongs to the human console, and an agent face that could claim it
/// would make the whole scoping rule advisory.
///
/// The shim sends *where it is*. Turning that into a workspace is the engine's
/// rule, and a second face would need the same one, so it does not live here.
///
/// implements: 121ac6ebe48b717b93e775f5a0526076a9230ec0e10e748dbcbaf181bf758120
pub fn session_caller() -> WireCaller {
    WireCaller::Session {
        cwd: std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

fn encode_failed(detail: String) -> ShimError {
    ShimError::Hub(format!("could not encode the request: {detail}"))
}

fn decode_failed(detail: String) -> ShimError {
    ShimError::Hub(format!("could not decode the engine's reply: {detail}"))
}

async fn route(
    hub: &HubClient,
    target: Target,
    connector: &str,
    method: &str,
    payload: Vec<u8>,
) -> Result<Vec<u8>, ShimError> {
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_string(),
                method: method.to_string(),
                payload,
            },
        )
        .await?;
    Ok(reply.payload)
}

/// Every job the node's substrate knows about.
pub async fn list(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<ListReply, ShimError> {
    // `list` takes no arguments, but the engine still expects a well-formed
    // record rather than an empty body.
    let bytes = route(hub, target, connector, "list", b"{}".to_vec()).await?;
    moco_job::wire::decode::<ListReply>(&bytes).map_err(decode_failed)
}

/// Start a job on the node.
pub async fn start(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: StartRequest,
) -> Result<StartReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "start", payload).await?;
    moco_job::wire::decode::<StartReply>(&bytes).map_err(decode_failed)
}

/// Ask a node to start a worker pane: the node composes the command itself
/// (kudo_node::worker), so only the typed values cross.
pub async fn start_worker(
    hub: &HubClient,
    target: Target,
    ask: kudo_worker::pane::WorkerStart,
) -> Result<kudo_worker::pane::WorkerStarted, ShimError> {
    let payload = kudo_worker::pane::encode(&ask).map_err(encode_failed)?;
    let bytes = route(
        hub,
        target,
        kudo_worker::pane::WORKER_CONNECTOR,
        kudo_worker::pane::START_WORKER,
        payload,
    )
    .await?;
    kudo_worker::pane::decode(&bytes).map_err(decode_failed)
}

/// Read a job's output from an offset, with its live status.
pub async fn tail(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: TailRequest,
) -> Result<TailReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "tail", payload).await?;
    moco_job::wire::decode::<TailReply>(&bytes).map_err(decode_failed)
}

/// Terminate a job.
pub async fn kill(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: KillRequest,
) -> Result<KillReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "kill", payload).await?;
    moco_job::wire::decode::<KillReply>(&bytes).map_err(decode_failed)
}

/// Start the job this workspace declares under `name`.
pub async fn start_named(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: StartNamedRequest,
) -> Result<StartReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "start_named", payload).await?;
    moco_job::wire::decode::<StartReply>(&bytes).map_err(decode_failed)
}

/// The node's own recipes.
pub async fn recipes(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<moco_job::wire::RecipesReply, ShimError> {
    let payload =
        moco_job::wire::encode(&moco_job::wire::RecipesRequest {}).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "recipes", payload).await?;
    moco_job::wire::decode::<moco_job::wire::RecipesReply>(&bytes).map_err(decode_failed)
}

/// A node's recipes: each one's name and what it is for, then what it runs
/// and where.
// implements: 7735b6fcb04483f5bb958b825bd6e7057146db208d5f5e5b9da25d4ad9dcff01
pub fn render_recipes(reply: &moco_job::wire::RecipesReply) -> String {
    if reply.recipes.is_empty() {
        return "no recipes on this node".to_string();
    }
    reply
        .recipes
        .iter()
        .map(|r| {
            let about = if r.about.is_empty() {
                String::new()
            } else {
                format!(" — {}", r.about)
            };
            let argv: Vec<String> = r.argv.iter().map(|a| quote_arg(a)).collect();
            let lifetime = match r.lifetime {
                moco_job::lifecycle::Lifetime::OneShot => "one-shot",
                moco_job::lifecycle::Lifetime::Service => "service",
            };
            let place = if r.cwd.is_empty() {
                "no cwd declared, so it cannot start".to_owned()
            } else {
                format!("in {}", r.cwd)
            };
            format!(
                "{}{about}\n  {}  ({place}, {lifetime})",
                r.name,
                argv.join(" ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One argv element as a POSIX shell would read it back: bare when safe.
fn quote_arg(s: &str) -> String {
    // No `=`: a bare `A=b` first word reads back as an assignment.
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+:@,%".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Stop a declared job and start it from its current declaration.
pub async fn restart(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: RestartRequest,
) -> Result<StartReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "restart", payload).await?;
    moco_job::wire::decode::<StartReply>(&bytes).map_err(decode_failed)
}

/// Start this workspace's `session` entries that are not already running.
pub async fn ensure(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: EnsureRequest,
) -> Result<EnsureReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "ensure", payload).await?;
    moco_job::wire::decode::<EnsureReply>(&bytes).map_err(decode_failed)
}

/// Remove this workspace's terminal entries.
pub async fn clear(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: ClearRequest,
) -> Result<ClearReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "clear", payload).await?;
    moco_job::wire::decode::<ClearReply>(&bytes).map_err(decode_failed)
}

/// Read a job through its machine lens.
pub async fn machine(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: MachineRequest,
) -> Result<MachineReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "machine", payload).await?;
    moco_job::wire::decode::<MachineReply>(&bytes).map_err(decode_failed)
}

/// Ask for a job's current screen.
pub async fn screen(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: ScreenRequest,
) -> Result<ScreenReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "screen", payload).await?;
    moco_job::wire::decode::<ScreenReply>(&bytes).map_err(decode_failed)
}

/// Type bytes into a terminal job, as the console.
pub async fn input(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: moco_job::wire::InputRequest,
) -> Result<(), ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    route(hub, target, connector, "input", payload).await?;
    Ok(())
}

/// Render a screen read, saying whether it was observed or reconstructed.
///
/// The distinction is not pedantry: a reconstructed screen is blind to anything
/// drawn before the capture's oldest retained byte, so a caller that cannot tell
/// them apart may conclude a banner or a header is gone when it is merely
/// unrecoverable from what was kept.
pub fn render_screen(reply: &ScreenReply) -> String {
    let source = match reply.source {
        moco_job::ScreenSource::Live => "live".to_string(),
        moco_job::ScreenSource::Replayed => {
            "reconstructed from the retained scrollback — this job has no live \
             terminal, so anything drawn before the oldest kept byte is missing"
                .to_string()
        }
    };
    let text = String::from_utf8_lossy(&reply.bytes);
    if text.trim().is_empty() {
        return format!(
            "source: {source}\ngrid: {}x{}\n---\n(the screen is blank)",
            reply.cols, reply.rows
        );
    }
    format!(
        "source: {source}\ngrid: {}x{}\n---\n{text}",
        reply.cols, reply.rows
    )
}

/// Ask what a job has been consuming.
pub async fn stats(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: StatsRequest,
) -> Result<StatsReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "stats", payload).await?;
    moco_job::wire::decode::<StatsReply>(&bytes).map_err(decode_failed)
}

/// Render a job's resource history for an agent.
///
/// Summarised rather than dumped: sixty raw samples is a wall of numbers that
/// costs tokens to receive and answers nothing directly. What a caller actually
/// asks is *is this the thing eating the machine* — so the answer leads with
/// current and peak, and the series is left on the engine for anything that
/// really wants it.
///
/// A breach is stated as **a fact about the reading, not a threat**, because
/// nothing acts on it. Saying so explicitly stops a caller from inferring that
/// the job is about to be stopped and pre-emptively killing it themselves.
pub fn render_stats(reply: &StatsReply) -> String {
    let Some(latest) = reply.samples.last() else {
        return "no samples yet — the job is not running, or has not been \
                sampled since it started"
            .to_string();
    };

    let peak_cpu = reply.samples.iter().map(|s| s.cpu_pct).max().unwrap_or(0);
    let peak_rss = reply.samples.iter().map(|s| s.rss_bytes).max().unwrap_or(0);

    let mut out = format!(
        "cpu: {}% now, {peak_cpu}% peak\nmemory: {} now, {} peak\nover the last {} sample(s)",
        latest.cpu_pct,
        mib(latest.rss_bytes),
        mib(peak_rss),
        reply.samples.len(),
    );

    if !reply.limits.is_unset() {
        out.push_str("\ndeclared ceilings:");
        if reply.limits.cpu_pct > 0 {
            out.push_str(&format!(" cpu {}%", reply.limits.cpu_pct));
        }
        if reply.limits.mem_mb > 0 {
            out.push_str(&format!(" memory {} MiB", reply.limits.mem_mb));
        }
    }

    if reply.breach.any() {
        let what = match (reply.breach.cpu, reply.breach.memory) {
            (true, true) => "cpu and memory",
            (true, false) => "cpu",
            _ => "memory",
        };
        out.push_str(&format!(
            "\n\nover its declared {what} ceiling. This is advisory: nothing \
             throttles or stops the job because of it, and nothing will."
        ));
    }

    out
}

fn mib(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{} MiB", bytes / (1024 * 1024))
    }
}

/// Render a machine-lens read, saying which channel it came from.
///
/// The source label is not decoration: scrollback and a declared view need
/// reading differently, and a caller that cannot tell them apart will try to
/// parse the wrong one.
pub fn render_machine(reply: &MachineReply) -> String {
    let source = match reply.source {
        moco_job::LensSource::Machine => {
            if reply.format.is_empty() {
                "machine view".to_string()
            } else {
                format!("machine view ({})", reply.format)
            }
        }
        moco_job::LensSource::Scrollback => {
            "scrollback — this job declares no machine view".to_string()
        }
    };
    let body = String::from_utf8_lossy(&reply.bytes);
    if body.is_empty() {
        return format!(
            "source: {source}\nnext_offset: {}\n---\n(nothing yet)",
            reply.next_offset
        );
    }
    format!(
        "source: {source}\nnext_offset: {}\n---\n{body}",
        reply.next_offset
    )
}

/// Render a job listing compactly.
///
/// Shows each job's **owner**, because reads are node-global: a listing includes
/// other workspaces' jobs, and which ones are writable depends on that. The
/// owner is shown rather than reduced to "yours"/"theirs" — deciding that would
/// mean resolving a directory to a workspace here, which is the engine's rule.
pub fn render_jobs(reply: &ListReply) -> String {
    if reply.jobs.is_empty() {
        return "no jobs on this node".to_string();
    }
    reply
        .jobs
        .iter()
        .map(|j| {
            let mut line = format!("{}  {:?}", j.id, j.status);
            if !j.name.is_empty() {
                line.push_str(&format!("  {}", j.name));
            }
            if j.port != 0 {
                line.push_str(&format!("  :{}", j.port));
            }
            if j.restarts > 0 {
                line.push_str(&format!("  ({} restarts)", j.restarts));
            }
            if j.external {
                line.push_str("  [adopted]");
            } else if j.status == moco_job::JobStatus::OutcomeUnknown {
                line.push_str("  (the node restarted under it; no exit kept)");
            }
            line.push_str(&format!("  [{}]", j.scope));
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render a tail: the status, the next offset to resume from, then the output.
///
/// The bytes are shown lossily **at this last step only** — the engine carried
/// them verbatim, and this is the point where they become something to read.
/// Default byte cap for `job_tail` replies so TUI scrollback cannot flood a caller.
pub const DEFAULT_TAIL_MAX_BYTES: usize = 4096;

/// Display options for [`render_tail_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailRenderOptions {
    /// Keep at most the last `n` bytes of rendered output; `None` is uncapped.
    pub max_bytes: Option<usize>,
    /// When `true`, preserve ANSI/terminal escape sequences verbatim.
    pub raw: bool,
}

impl Default for TailRenderOptions {
    fn default() -> Self {
        Self {
            max_bytes: Some(DEFAULT_TAIL_MAX_BYTES),
            raw: false,
        }
    }
}

/// Strip ANSI/VT terminal escape sequences (CSI, OSC, 2-byte ESC) and
/// non-printable C0 controls (keeping `\n` and `\t`).
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ <params/intermediates> <final 0x40..=0x7E>
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC: ESC ] ... (BEL or ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    // 2-byte escape sequence
                    i += 1;
                }
            }
            continue;
        }
        if b == b'\n' || b == b'\t' {
            out.push(b as char);
            i += 1;
            continue;
        }
        if b < 0x20 || b == 0x7f {
            i += 1;
            continue;
        }
        let ch = input[i..].chars().next();
        if let Some(ch) = ch {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Render a tail reply with default safety caps (ANSI stripped, last 4 KiB).
pub fn render_tail(reply: &TailReply) -> String {
    render_tail_with(reply, TailRenderOptions::default())
}

/// Render a tail reply with explicit cap and raw-escape options, always
/// preserving `reply.next_offset` verbatim.
pub fn render_tail_with(reply: &TailReply, opts: TailRenderOptions) -> String {
    // A gap is surfaced, never swallowed. Scrollback is bounded, so a reader
    // that fell behind has genuinely lost output — and one that is told can go
    // and look at the machine view instead, while one that is not will simply
    // believe it saw everything.
    let gap = if reply.skipped > 0 {
        format!(
            "\n({} earlier bytes were dropped — this job out-ran its scrollback; \
             its machine view, if it declares one, does not have this problem)",
            reply.skipped
        )
    } else {
        String::new()
    };
    let decoded = String::from_utf8_lossy(&reply.bytes);
    let cleaned = if opts.raw {
        decoded.into_owned()
    } else {
        strip_ansi(&decoded)
    };
    let (trunc_note, body) = match opts.max_bytes {
        Some(limit) if limit > 0 && cleaned.len() > limit => {
            let mut start = cleaned.len() - limit;
            while start < cleaned.len() && !cleaned.is_char_boundary(start) {
                start += 1;
            }
            let slice = &cleaned[start..];
            (
                format!(
                    "\n(output capped to last {} of {} bytes — pass max_bytes: 0 for uncapped or raw: true for raw escapes)",
                    slice.len(),
                    cleaned.len()
                ),
                slice,
            )
        }
        _ => (String::new(), cleaned.as_str()),
    };
    format!(
        "status: {:?}{}\nnext_offset: {}{gap}{trunc_note}\n---\n{body}",
        reply.status,
        end_note(&reply.status),
        reply.next_offset,
    )
}

/// A start, and whether it waits for the author's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub id: String,
    pub waiting: bool,
    /// The status it was seen in just after the start: already terminal when
    /// a deny rule refused it (or it finished at once).
    pub status: moco_job::JobStatus,
    /// Isolated git worktree path when started with `worktree: true`.
    pub worktree: Option<String>,
    /// Isolated git branch name when started with `worktree: true`.
    pub branch: Option<String>,
}

/// Inspect a newly-started job to see whether it is waiting for a verdict or
/// already terminal.
pub async fn probe_started(
    hub: &HubClient,
    target: Target,
    connector: &str,
    id: String,
) -> Result<Started, ShimError> {
    let status = tail(
        hub,
        target,
        connector,
        TailRequest {
            id: id.clone(),
            offset: u64::MAX,
        },
    )
    .await?
    .status;
    Ok(Started {
        id,
        waiting: status == moco_job::JobStatus::PendingApproval,
        status,
        worktree: None,
        branch: None,
    })
}

/// Start a job on a governed node, and say whether it waits for the author's
/// verdict (no rule allowed its exact argv) rather than running.
// implements: kudo:daf63591a53811da5e761c847a528776758b90ee07fc55f8c16ce14789be1f44
pub async fn start_gated(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: StartRequest,
) -> Result<Started, ShimError> {
    let started = start(hub, target.clone(), connector, request).await?;
    probe_started(hub, target, connector, started.id).await
}

/// Start a declared job or node recipe on a governed node, and say whether it
/// waits for the author's verdict or was denied rather than running.
pub async fn start_named_gated(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: StartNamedRequest,
) -> Result<Started, ShimError> {
    let started = start_named(hub, target.clone(), connector, request).await?;
    probe_started(hub, target, connector, started.id).await
}

/// The jobs on a node waiting for a verdict, oldest first.
pub async fn pending(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<PendingReply, ShimError> {
    let payload = moco_job::wire::encode(&PendingRequest {}).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "pending", payload).await?;
    moco_job::wire::decode::<PendingReply>(&bytes).map_err(decode_failed)
}

/// Answer the gate for a pending job — the console's alone; the node refuses
/// any other caller.
pub async fn decide(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: DecideRequest,
) -> Result<DecideReply, ShimError> {
    let payload = moco_job::wire::encode(&request).map_err(encode_failed)?;
    let bytes = route(hub, target, connector, "decide", payload).await?;
    moco_job::wire::decode::<DecideReply>(&bytes).map_err(decode_failed)
}

/// Wait up to `budget` for a job to end, looking every `poll`; its end and
/// verdict, or `None` while it still runs or waits for a verdict. Polled,
/// not one long call: a routed call has its own budget, and a verdict can
/// take half an hour.
pub async fn wait_for(
    hub: &HubClient,
    target: Target,
    connector: &str,
    id: &str,
    budget: std::time::Duration,
    poll: std::time::Duration,
) -> Result<Option<WaitReply>, ShimError> {
    let until = tokio::time::Instant::now() + budget;
    loop {
        let status = tail(
            hub,
            target.clone(),
            connector,
            TailRequest {
                id: id.to_owned(),
                offset: u64::MAX,
            },
        )
        .await?
        .status;
        if status.is_terminal() {
            // Terminal already, so the engine's wait answers at once.
            let payload = moco_job::wire::encode(&WaitRequest { id: id.to_owned() })
                .map_err(encode_failed)?;
            let bytes = route(hub, target, connector, "wait", payload).await?;
            return moco_job::wire::decode::<WaitReply>(&bytes)
                .map(Some)
                .map_err(decode_failed);
        }
        if tokio::time::Instant::now() + poll > until {
            return Ok(None);
        }
        tokio::time::sleep(poll).await;
    }
}

/// A job's end as one word: `done:0`, `denied:rule`, `killed`, …
pub fn status_word(status: &moco_job::JobStatus) -> String {
    use moco_job::{DeniedReason, JobStatus};
    match status {
        JobStatus::PendingApproval => "pending".into(),
        JobStatus::Running => "running".into(),
        JobStatus::Done { code } => format!("done:{code}"),
        JobStatus::Killed => "killed".into(),
        JobStatus::TimedOut => "timed-out".into(),
        JobStatus::Failed { .. } => "failed".into(),
        JobStatus::Denied { reason } => format!(
            "denied:{}",
            match reason {
                DeniedReason::Rule => "rule",
                DeniedReason::Decision => "decision",
                DeniedReason::NoApprover => "no-approver",
                DeniedReason::CwdEscape => "cwd-escape",
                DeniedReason::Withdrawn => "withdrawn",
            }
        ),
        JobStatus::OutcomeUnknown => "outcome-unknown".into(),
    }
}

/// What a job's end needs said beside its word: why an end is unknown.
// implements: 0119d16e256891de4a71a14418f59c33419207f49792e58001639f8cbef567a6@d7ba7c887089648434bc819ad57473bb930242c27396d150b11617388bb85da0
pub fn end_note(status: &moco_job::JobStatus) -> &'static str {
    match status {
        moco_job::JobStatus::OutcomeUnknown => {
            " (the node restarted while it ran and nothing kept its exit: check its \
             effect another way)"
        }
        _ => "",
    }
}

/// The authority a job ran (or was refused) under, as one word.
pub fn verdict_word(verdict: moco_job::Verdict) -> String {
    use moco_job::Verdict;
    match verdict {
        Verdict::Ungoverned => "ungoverned",
        Verdict::SeedAllow => "seed-allow",
        Verdict::ApprovedOnce => "approved-once",
        Verdict::SeedDeny => "seed-deny",
        Verdict::RejectedOnce => "rejected-once",
        Verdict::NoApprover => "no-approver",
        Verdict::StandingAllow => "standing-allow",
        Verdict::StandingDeny => "standing-deny",
        Verdict::ApprovedAlways => "approved-always",
        Verdict::RejectedAlways => "rejected-always",
        Verdict::Withdrawn => "withdrawn",
        Verdict::Vouched => "vouched",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail_reply(bytes: Vec<u8>, next_offset: u64) -> TailReply {
        TailReply {
            status: moco_job::JobStatus::Running,
            bytes,
            next_offset,
            skipped: 0,
        }
    }

    #[test]
    fn render_tail_strips_ansi_by_default_and_preserves_when_raw() {
        let input = b"\x1b[31mred\x1b[0m \x1b]0;title\x07ok\r\n".to_vec();
        let reply = tail_reply(input, 999);

        let default = render_tail(&reply);
        assert!(default.contains("next_offset: 999"), "{default}");
        assert!(default.ends_with("\n---\nred ok\n"), "{default:?}");

        let raw = render_tail_with(
            &reply,
            TailRenderOptions {
                max_bytes: None,
                raw: true,
            },
        );
        assert!(raw.contains("\x1b[31mred\x1b[0m"), "{raw:?}");
        assert!(raw.contains("next_offset: 999"), "{raw:?}");
    }

    #[test]
    fn render_tail_caps_to_last_4k_by_default_and_keeps_next_offset() {
        let mut payload = vec![b'a'; 6000];
        payload.extend_from_slice(b"TAIL_MARKER");
        let reply = tail_reply(payload, 12345);

        let capped = render_tail(&reply);
        assert!(capped.contains("next_offset: 12345"), "{capped}");
        assert!(capped.contains("output capped to last 4096"), "{capped}");
        assert!(capped.ends_with("TAIL_MARKER"), "{capped}");

        let uncapped = render_tail_with(
            &reply,
            TailRenderOptions {
                max_bytes: None,
                raw: false,
            },
        );
        assert!(!uncapped.contains("output capped"), "{uncapped}");
        assert!(uncapped.contains(&"a".repeat(6000)));
        assert!(uncapped.ends_with("TAIL_MARKER"));
    }
}
