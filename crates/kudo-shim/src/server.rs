//! The MCP surface the agent sees.
//!
//! Every tool here is a **proxy**: it asks the mesh and returns the answer. No
//! tool computes something an engine could have answered, and none caches — two
//! readers must never see different worlds.
//!
//! The surface is deliberately small. Agent tool surface is a scarce resource,
//! and near-identical tools are a real cost rather than clutter: each one is a
//! chance to pick the wrong one
//! (`kudo:a9a94ad3464ebf50c30bffcfe64d4596384d5d122c5dfb3fb992b1aa73cd7eba`).
//!
//! implements: 121ac6ebe48b717b93e775f5a0526076a9230ec0e10e748dbcbaf181bf758120

use std::sync::Arc;

use moco_job::wire::{
    ClearRequest, EnsureRequest, KillRequest, MachineRequest, RestartRequest, ScreenRequest,
    StartNamedRequest, StartRequest, StatsRequest, TailRequest,
};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ProtocolVersion, ServerCapabilities, ServerInfo};
use rmcp::schemars;
use rmcp::{ErrorData, ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;

use crate::context_tools;
use crate::fleet::{self, DEFAULT_NIX_CONNECTOR, DEFAULT_REPO_CONNECTOR};
use crate::hub::HubClient;
use crate::jobs::{self, DEFAULT_JOB_CONNECTOR};
use crate::mesh::render_mesh;
use crate::puppets::{self, DEFAULT_PUPPETS_CONNECTOR};
use crate::route::Target;
use crate::rules::{self, DEFAULT_RULES_CONNECTOR};
use kudo_agent::SessionSetup;
use kudo_context::Now;

/// Seconds since the Unix epoch.
fn now() -> Now {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Read a positive byte-cap override from the environment.
fn max_bytes_override(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()?
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
}

/// Which node (and optionally which link) a call is addressed to.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct NodeArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`); the hub
    /// falls back to `stable` if the named link is not connected.
    pub link: Option<String>,
    /// The job connector's id on that node. Omit for the conventional default.
    pub connector: Option<String>,
}

/// Which node's rules to read.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct RulesArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// The rules connector's id on that node. Omit for `rules-0`.
    pub connector: Option<String>,
}

/// Which node's fleet repo connector to inspect.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct FleetNodeArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// Override the connector id (`repo-0` or `nix-0` by default).
    pub connector: Option<String>,
}

/// Fetch one or all tracked repositories on a fleet node.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct RepoFetchArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// Override the repo connector id (`repo-0` by default).
    pub connector: Option<String>,
    /// Tracked repository name (e.g. `flakes`). Omit to fetch all tracked repos.
    pub name: Option<String>,
}

/// Guarded fast-forward sync of a tracked repository on a fleet node.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct RepoSyncArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// Override the repo connector id (`repo-0` by default).
    pub connector: Option<String>,
    /// Tracked repository name (e.g. `flakes`).
    pub name: String,
    /// Optional target commit SHA or ref. Omit for the tracked upstream branch.
    pub target_sha: Option<String>,
    /// Run `fetch` for this repo before merging so fast-forward is a single call.
    #[serde(default)]
    pub fetch_first: bool,
}

/// Start a guarded Nix update job on a fleet node.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct NixUpdateArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// Override the nix connector id (`nix-0` by default).
    pub connector: Option<String>,
    /// Which profile(s) to update: `system`, `home`, or `both`.
    pub scope: String,
    /// Optional target commit SHA or flake ref.
    pub target_sha: Option<String>,
    /// Build without switching when true (default false).
    #[serde(default)]
    pub dry_build_only: bool,
    /// Optional Tier 2 rollback timer deadline in seconds.
    pub rollback_timeout_secs: Option<u64>,
}

/// Confirm an armed Tier 2 Nix rollback timer on a fleet node.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct NixConfirmArgs {
    /// The node's registry name, as shown by `nodes`.
    pub node: String,
    /// Which link of that node. Omit for the node's default (`stable`).
    pub link: Option<String>,
    /// Override the nix connector id (`nix-0` by default).
    pub connector: Option<String>,
    /// The confirmation token returned by `nix_update`.
    pub token: String,
}

/// Start a job this workspace declares.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct StartNamedArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    /// The name the workspace's manifest declares it under — or, with
    /// `node_recipe`, one of the node's own recipes (see `recipes`).
    pub name: String,
    /// The name is one of the node's own recipes, startable from any host:
    /// list them with `recipes`. Omit for this workspace's manifest.
    #[serde(default)]
    pub node_recipe: bool,
    /// For a node choice recipe (`puppets.styx`): the named variant to run
    /// (must be one of the recipe's listed variants; never free text).
    #[serde(default)]
    pub variant: Option<String>,
    /// For a node choice recipe (`puppets.styx`): the working directory to run
    /// in (must be one of the recipe's listed cwds; never free text).
    #[serde(default)]
    pub cwd: Option<String>,
    /// For a node choice recipe (`puppets.styx`): isolate the spawned puppet in
    /// a fresh git worktree and branch derived node-side under
    /// `KUDO_NODE_WORKTREE_ROOT` from `cwd`'s `HEAD`.
    #[serde(default)]
    pub worktree: bool,
}

/// Start and pair a ready puppet in one bounded call.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct PuppetSpawnArgs {
    /// The node offering the `puppet` choice recipe.
    pub node: String,
    /// A variant listed by that recipe.
    pub variant: String,
    /// A working directory listed by that recipe.
    pub cwd: String,
    /// Isolate the puppet in a fresh node-derived worktree.
    #[serde(default)]
    pub worktree: bool,
    /// Pairing deadline in seconds (default 90).
    pub timeout_s: Option<u64>,
}

/// Release a claimed pool job through its recorded fixed owner.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct PoolReleaseArgs {
    /// The claimed target's exact session id.
    pub target: String,
}

/// Restart a declared job.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct RestartArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    /// The job id, from job_list.
    pub id: String,
}

/// Start a job ad-hoc.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct StartArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    /// The command as an **argument vector** — `["cargo", "test"]`, never a
    /// shell string. Shell metacharacters are inert data, so quoting tricks do
    /// nothing; a command needing a pipeline ships a wrapper program as its
    /// first element.
    pub argv: Vec<String>,
    /// Working directory. Omit to use this session's own directory on this
    /// machine's node, or the node's allowed root on any other node.
    pub cwd: Option<String>,
    /// Give up after this many milliseconds. Omit for no deadline.
    pub timeout_ms: Option<u64>,
}

/// Read a job's output.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct TailArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    /// The job id returned by `job_start`.
    pub id: String,
    /// Resume from this byte offset; use the `next_offset` from the previous
    /// read to get only what is new. Omit to read from the beginning.
    pub offset: Option<u64>,
    /// Maximum rendered output bytes to return (default 4096, keeping the tail).
    /// Pass `0` for uncapped output.
    #[serde(default)]
    pub max_bytes: Option<usize>,
    /// Preserve ANSI/terminal escape sequences verbatim (default `false`:
    /// stripped so TUI scrollback stays readable).
    #[serde(default)]
    pub raw: bool,
}

/// Wait for a job to end.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct WaitArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    /// The job id returned by `job_start_adhoc`.
    pub id: String,
    /// Wait at most this many seconds (default 120, at most 1500); a job still
    /// running or still waiting for a verdict then says so, and you can wait
    /// again. Keep it under your client's tool-call timeout.
    pub timeout_s: Option<u64>,
}

/// Terminate a job.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct KillArgs {
    pub node: String,
    pub link: Option<String>,
    pub connector: Option<String>,
    pub id: String,
}

/// File a rough edge.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct InboxArgs {
    /// The rough edge in one line: what got in the way.
    pub line: String,
    /// More detail, if one line is not enough.
    pub body: Option<String>,
}

/// Send one reviewed text note to a repository inbox.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct SendNoteArgs {
    /// The home node running the intake connector.
    pub node: String,
    /// The repository alias, such as `kudo` or `kinora`.
    pub target: String,
    /// A short title for the note.
    pub title: String,
    /// The complete text of the note; code is not accepted.
    pub body: String,
    /// Confirm you reviewed this note and it contains no code or employer-specific information.
    pub attestation: bool,
    /// Reuse this id when retrying; omit for a fresh id.
    pub id: Option<String>,
    /// Override the sending author read from the environment.
    pub author: Option<String>,
    /// Override the sending machine alias read from the environment.
    pub machine: Option<String>,
    /// Override the sending session read from the environment.
    pub session: Option<String>,
}

/// List remote notes that arrived at or after a time.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct IntakeListArgs {
    /// The home node running the intake connector.
    pub node: String,
    /// The repository alias.
    pub target: String,
    /// An RFC 3339 timestamp; arrivals at or after it are returned, oldest first.
    pub since: String,
}

/// Send a direct message to a live agent session.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct SessionSendArgs {
    /// The session id from `session_list`, including any peer qualifier.
    pub target: String,
    /// The complete text to deliver.
    pub body: String,
    /// Reuse this id when retrying; omit for a fresh id.
    pub id: Option<String>,
}

/// Send one regular file to a live agent session without passing its bytes
/// through the model.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct SessionSendFileArgs {
    /// The session id from `session_list`, including any peer qualifier.
    pub target: String,
    /// Absolute or relative path to a regular file on this session's node.
    pub path: String,
    /// Optional file name at the destination; defaults to the source file name.
    pub file_name: Option<String>,
    /// Reuse this transfer id when retrying; omit for a fresh id.
    pub id: Option<String>,
    /// Confirm you reviewed this file and it contains no credentials or sensitive data.
    pub attestation: Option<bool>,
}

/// Probe a session without touching its mailbox.
#[derive(Deserialize, schemars::JsonSchema, Debug)]
pub struct SessionProbeArgs {
    /// The session id from `session_list`, including any peer qualifier.
    pub target: String,
}

impl SendNoteArgs {
    fn into_note(self) -> Result<kudo_intake::Note, String> {
        let id = match self.id {
            Some(id) => id,
            None => kudo_agent::new_lease_id().map_err(|e| e.to_string())?,
        };
        Ok(kudo_intake::Note {
            id,
            target: self.target,
            title: self.title,
            body: self.body,
            attestation: self.attestation,
            author: self
                .author
                .or_else(|| std::env::var("KUDO_INTAKE_AUTHOR").ok())
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "unknown".into()),
            machine: self
                .machine
                .or_else(|| std::env::var("KUDO_INTAKE_MACHINE").ok())
                .unwrap_or_else(kudo_agent::env::node_name),
            session: self
                .session
                .or_else(|| std::env::var("KUDO_LEASE").ok())
                .unwrap_or_else(|| "bare".into()),
            created_at: jiff::Timestamp::now().to_string(),
        })
    }
}

fn target(node: &str, link: &Option<String>) -> Target {
    match link {
        Some(link) => Target::link(node, link),
        None => Target::node(node),
    }
}

fn connector_id(connector: &Option<String>) -> String {
    connector
        .clone()
        .unwrap_or_else(|| DEFAULT_JOB_CONNECTOR.to_string())
}

/// Turn a result into a tool reply, keeping a failure a *failure*.
///
/// A refusal rendered as ordinary output would read as success to an agent,
/// which is how a caller ends up believing work happened.
fn reply(result: Result<String, crate::ShimError>) -> Result<CallToolResult, ErrorData> {
    Ok(match result {
        Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
    })
}

/// The agent-facing server.
///
/// How long a lazy dial of the hub may take before a job tool gives up.
const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The tools that work against the context store, with or without a hub.
const CONTEXT_TOOLS: [&str; 3] = ["context_read", "inbox", "evidence"];

/// Where the hub stands for this session.
enum HubState {
    /// Dialled before serving (a session that is only job tools).
    Dialled(Arc<HubClient>),
    /// Dialled when a job tool first needs it, and again after a failure (a
    /// context-bound session: a hub that is down at start may be up later).
    Lazy {
        addr: String,
        timeout: Option<std::time::Duration>,
        dialled: tokio::sync::Mutex<Option<Arc<HubClient>>>,
    },
    /// No hub address: the job tools are not offered; why.
    Absent(String),
}

/// Holds a hub connection and nothing else — no job state, no mesh cache.
#[derive(Clone)]
pub struct ShimServer {
    /// The hub, or why there is none (the job tools say so; the worker
    /// tools do not need it).
    /// Shared by every clone, so a hub dialled once serves the session.
    hub: Arc<HubState>,
    /// Set when this session is a worker (the launcher's environment says so).
    context: Option<SessionSetup>,
}

#[tool_router]
impl ShimServer {
    /// Build a server with no hub: the context tools work, each job tool
    /// answers that there is no hub, and `why`.
    // implements: 482bd420c2a2251c6d5c2fa311e8a14b2bb0898cf84cedfbef88fe6ba8a119ae@482bd420c2a2251c6d5c2fa311e8a14b2bb0898cf84cedfbef88fe6ba8a119ae
    pub fn without_hub(why: String) -> Self {
        Self {
            hub: Arc::new(HubState::Absent(why)),
            context: None,
        }
    }

    /// A server that dials the hub at `addr` when a job tool first needs it,
    /// and again after a failure.
    // implements: 482bd420c2a2251c6d5c2fa311e8a14b2bb0898cf84cedfbef88fe6ba8a119ae@482bd420c2a2251c6d5c2fa311e8a14b2bb0898cf84cedfbef88fe6ba8a119ae
    pub fn lazy(addr: String, timeout: Option<std::time::Duration>) -> Self {
        Self {
            hub: Arc::new(HubState::Lazy {
                addr,
                timeout,
                dialled: tokio::sync::Mutex::new(None),
            }),
            context: None,
        }
    }

    /// The names of the tools this session lists.
    pub fn listed_tool_names(&self) -> Vec<String> {
        self.listed_tools()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect()
    }

    /// The tools this session lists: with no hub address at all, only the
    /// context tools — the others could never work here.
    fn listed_tools(&self) -> Vec<rmcp::model::Tool> {
        let all = Self::tool_router().list_all();
        match self.hub.as_ref() {
            HubState::Absent(_) => all
                .into_iter()
                .filter(|t| CONTEXT_TOOLS.contains(&t.name.as_ref()))
                .collect(),
            _ => all,
        }
    }

    /// The `nodes` tool, called directly (for tests and other faces).
    pub async fn call_nodes(&self) -> CallToolResult {
        self.nodes()
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `send_note` tool, called directly (for tests and other faces).
    pub async fn call_send_note(&self, args: SendNoteArgs) -> CallToolResult {
        self.send_note(Parameters(args))
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `intake_list` tool, called directly (for tests and other faces).
    pub async fn call_intake_list(&self, args: IntakeListArgs) -> CallToolResult {
        self.intake_list(Parameters(args))
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `session_list` tool, called directly (for tests and other faces).
    pub async fn call_session_list(&self) -> CallToolResult {
        self.session_list()
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `session_probe` tool, called directly (for tests and other faces).
    pub async fn call_session_probe(&self, args: SessionProbeArgs) -> CallToolResult {
        self.session_probe(Parameters(args))
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `session_send` tool, called directly (for tests and other faces).
    pub async fn call_session_send(&self, args: SessionSendArgs) -> CallToolResult {
        self.session_send(Parameters(args))
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `session_send_file` tool, called directly (for tests and other faces).
    pub async fn call_session_send_file(&self, args: SessionSendFileArgs) -> CallToolResult {
        self.session_send_file(Parameters(args))
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The `session_messages` tool, called directly (for tests and other faces).
    pub async fn call_session_messages(&self) -> CallToolResult {
        self.session_messages()
            .await
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.message)]))
    }

    /// The hub, or the tool error a job tool answers without one.
    async fn need_hub(&self) -> Result<Arc<HubClient>, CallToolResult> {
        let no_hub = |why: String| {
            CallToolResult::error(vec![ContentBlock::text(format!(
                "no hub: {why}. This session's context tools (context_read, inbox, evidence) work without one; the job and node tools need a hub."
            ))])
        };
        match self.hub.as_ref() {
            HubState::Dialled(hub) => Ok(hub.clone()),
            HubState::Absent(why) => Err(no_hub(why.clone())),
            HubState::Lazy {
                addr,
                timeout,
                dialled,
            } => {
                let mut held = dialled.lock().await;
                if let Some(hub) = held.as_ref() {
                    return Ok(hub.clone());
                }
                match tokio::time::timeout(DIAL_TIMEOUT, HubClient::dial(addr)).await {
                    Ok(Ok(hub)) => {
                        let hub = Arc::new(match timeout {
                            Some(t) => hub.with_timeout(*t),
                            None => hub,
                        });
                        *held = Some(hub.clone());
                        Ok(hub)
                    }
                    Ok(Err(e)) => Err(no_hub(format!(
                        "the hub did not answer ({e}); it is tried again on the next call"
                    ))),
                    Err(_) => Err(no_hub(format!(
                        "the hub at {addr} did not answer within {}s; it is tried again on \
                         the next call",
                        DIAL_TIMEOUT.as_secs()
                    ))),
                }
            }
        }
    }

    /// Build a server over an already-dialed hub connection.
    pub fn new(hub: Arc<HubClient>) -> Self {
        Self {
            hub: Arc::new(HubState::Dialled(hub)),
            context: None,
        }
    }

    /// Trace the end of a job this session started (once; best effort), with
    /// what it printed; what to tell the session to cite, when recorded.
    // implements: e23a8b06aa9331b3f1ffd8df36be1392daf44e93ca20037b50cec6c3132f53e1@d9656cc142296b3c9017b9d73ca59d326c9a29abd2945a5afd4a73eb6514f593
    async fn trace_end(
        &self,
        hub: &HubClient,
        target: crate::route::Target,
        connector: &str,
        node: &str,
        id: &str,
        end: &moco_job::wire::WaitReply,
    ) -> String {
        let Some(setup) = &self.context else {
            return String::new();
        };
        if !context_tools::awaits_end(setup, id).unwrap_or(false) {
            return String::new();
        }
        // What the job printed, as the node keeps it. Output that cannot be
        // read is said so in the record (the end is still traced), and the
        // worker is not told it holds output.
        let read = jobs::tail(
            hub,
            target,
            connector,
            TailRequest {
                id: id.to_owned(),
                offset: 0,
            },
        )
        .await;
        let (output, readable) = match &read {
            Ok(t) => (context_tools::output_text(&t.bytes, t.skipped), true),
            Err(e) => (format!("(output unreadable: {e})"), false),
        };
        match context_tools::trace_job_end(
            setup,
            node,
            id,
            &format!(
                "{}{}",
                jobs::status_word(&end.status),
                jobs::end_note(&end.status)
            ),
            &jobs::verdict_word(end.verdict),
            &output,
            now(),
        ) {
            Ok(Some(kino)) if readable => {
                format!(" (recorded with its output as kino://{kino}; cite it)")
            }
            Ok(Some(kino)) => format!(
                " (its end is recorded as kino://{kino}, but its output could not be read: \
                 read it with job_tail; a claim from it stays claimed)"
            ),
            Ok(None) => String::new(),
            Err(e) => {
                eprintln!("kudo: could not trace the end of job {id}: {e}");
                String::new()
            }
        }
    }

    /// The same server, answering the context tools for `setup`.
    pub fn with_context(mut self, setup: Option<SessionSetup>) -> Self {
        self.context = setup;
        self
    }

    fn context_call(
        &self,
        f: impl FnOnce(&SessionSetup, Now) -> Result<String, String>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = match &self.context {
            Some(setup) => f(setup, now()),
            None => Err("this session is not a context-bound kudo session: \
                         context (KUDO_CONTEXT is unset)"
                .to_string()),
        };
        Ok(match result {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
        })
    }

    #[tool(
        name = "context_read",
        description = "Read the head of the context this session is bound to: where the work \
                       stands, the next action, what is established and what is open."
    )]
    async fn context_read(&self) -> Result<CallToolResult, ErrorData> {
        self.context_call(|s, _| context_tools::context_read(s))
    }

    #[tool(
        name = "evidence",
        description = "List this lease's recorded shell calls with the kino ids to cite as evidence. Use after a shell call when the harness does not deliver hook context."
    )]
    async fn evidence(&self) -> Result<CallToolResult, ErrorData> {
        self.context_call(|s, _| context_tools::evidence(s))
    }

    #[tool(
        name = "inbox",
        description = "File a rough edge you hit while working — a tool that misbehaved, a \
                       missing capability, an instruction that did not fit — in one line, \
                       with an optional body. It lands in this context's inbox for triage; \
                       it does not change the work."
    )]
    async fn inbox(
        &self,
        Parameters(args): Parameters<InboxArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.context_call(|s, now| context_tools::inbox(s, &args.line, args.body.as_deref(), now))
    }

    #[tool(
        name = "send_note",
        description = "Deliver one reviewed text note to a repository's Kinora inbox through the authenticated hub. Before calling, verify the note contains no code and no employer-specific information, and set attestation true. Returns delivered or duplicate with the kino id; unavailable means nothing was accepted, so retry later with the same id."
    )]
    async fn send_note(
        &self,
        Parameters(args): Parameters<SendNoteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let node = args.node.clone();
        let note = match args.into_note() {
            Ok(note) => note,
            Err(error) => return Ok(CallToolResult::error(vec![ContentBlock::text(error)])),
        };
        match crate::intake::send_note(&hub, &node, &note).await {
            Ok(kudo_intake::IntakeReply::Delivered { kino_id }) => Ok(CallToolResult::success(
                vec![ContentBlock::text(format!("delivered kino://{kino_id}"))],
            )),
            Ok(kudo_intake::IntakeReply::Duplicate { kino_id }) => Ok(CallToolResult::success(
                vec![ContentBlock::text(format!("duplicate kino://{kino_id}"))],
            )),
            Ok(kudo_intake::IntakeReply::Refused { reason }) => {
                Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "refused: {reason}"
                ))]))
            }
            Ok(kudo_intake::IntakeReply::Listed { .. }) => {
                Ok(CallToolResult::error(vec![ContentBlock::text(
                    "the intake connector returned the wrong reply".to_string(),
                )]))
            }
            Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "unavailable: {error}"
            ))])),
        }
    }

    #[tool(
        name = "intake_list",
        description = "List remote notes that arrived in a repository's inbox at or after an RFC 3339 time, oldest first, with unreviewed state and kino ids."
    )]
    async fn intake_list(
        &self,
        Parameters(args): Parameters<IntakeListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        match crate::intake::list(&hub, &args.node, &args.target, &args.since).await {
            Ok(kudo_intake::IntakeReply::Listed { notes }) => {
                let text = if notes.is_empty() {
                    "no arrivals since that time".to_string()
                } else {
                    notes
                        .iter()
                        .map(|note| {
                            format!(
                                "{} {} {} kino://{} unreviewed={}",
                                note.received_at,
                                note.note_id,
                                note.title,
                                note.kino_id,
                                note.unreviewed
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Ok(kudo_intake::IntakeReply::Refused { reason }) => {
                Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "refused: {reason}"
                ))]))
            }
            Ok(_) => Ok(CallToolResult::error(vec![ContentBlock::text(
                "the intake connector returned the wrong reply".to_string(),
            )])),
            Err(error) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "unavailable: {error}"
            ))])),
        }
    }

    #[tool(
        name = "session_list",
        description = "List live agent sessions on this hub and its one-hop peers, with session ids, nodes, harnesses, workspaces, and contexts. Peer sessions use qualified ids."
    )]
    async fn session_list(&self) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(hub.sessions().await.map(|sessions| {
            if sessions.is_empty() {
                return "no live sessions".to_string();
            }
            sessions
                .into_iter()
                .map(|session| {
                    format!(
                        "{} on {} · {} · {}{}",
                        session.id,
                        session.node,
                        session.harness,
                        session.workspace,
                        session
                            .context
                            .map(|context| format!(" · context {context}"))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }))
    }

    #[tool(
        name = "session_probe",
        description = "Probe a session's registration and callback without sending a message. Returns timestamped evidence and distinguishes failed, unsupported, unknown, and ok checks; listed alone does not prove reachability."
    )]
    async fn session_probe(
        &self,
        Parameters(args): Parameters<SessionProbeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let probe_id = match kudo_agent::new_lease_id() {
            Ok(id) => id,
            Err(error) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    error.to_string(),
                )]));
            }
        };
        reply(
            hub.session_probe(args.target, probe_id)
                .await
                .map(|report| crate::render_report(&report)),
        )
    }

    #[tool(
        name = "session_send",
        description = "Send a direct text message to a live session from session_list. Returns delivered only after the target accepts it; unavailable targets are errors. Reuse the same optional id when retrying."
    )]
    async fn session_send(
        &self,
        Parameters(args): Parameters<SessionSendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let id = match args.id {
            Some(id) => id,
            None => match kudo_agent::new_lease_id() {
                Ok(id) => id,
                Err(error) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        error.to_string(),
                    )]));
                }
            },
        };
        reply(
            hub.send_session(args.target, id.clone(), args.body)
                .await
                .map(|()| format!("delivered {id}")),
        )
    }

    #[tool(
        name = "session_send_file",
        description = "Send one regular file from this node to a live session from session_list, without passing file bytes through the model. Requires a root-owned, non-writable policy (/etc/kudo/send-file.json) allowing the source root and destination. The receiver stores it under its incoming directory, verifies sha256, and gets a short notification. Returns delivered with path, size, and sha256; reuse the same id when retrying."
    )]
    async fn session_send_file(
        &self,
        Parameters(args): Parameters<SessionSendFileArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let policy_path = std::env::var_os(kudo_files::POLICY_PATH_ENV)
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(kudo_files::DEFAULT_POLICY_PATH));
        let mut policy = match kudo_files::load_policy_file(&policy_path) {
            Ok(policy) => policy,
            Err(error) => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    error.to_string(),
                )]));
            }
        };
        if let Some(max_bytes) = max_bytes_override(kudo_files::SEND_MAX_BYTES_ENV) {
            policy.max_bytes = max_bytes;
        }
        let request = crate::files::SendFileRequest {
            target: args.target,
            path: args.path.into(),
            file_name: args.file_name,
            id: args.id,
            attestation: args.attestation.unwrap_or(false),
        };
        reply(
            crate::files::send_file(&hub, &policy, request)
                .await
                .map(|receipt| {
                    format!(
                        "delivered {} ({} bytes, sha256 {})",
                        receipt.path, receipt.size, receipt.sha256
                    )
                }),
        )
    }

    #[tool(
        name = "session_messages",
        description = "Retrieve and drain this session's pending direct messages. Worker messages also arrive at the next Stop-hook turn boundary; no terminal input is injected."
    )]
    async fn session_messages(&self) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(hub.take_session_messages().map(|messages| {
            if messages.is_empty() {
                "no pending messages".to_string()
            } else {
                kudo_agent::render_messages(&messages)
            }
        }))
    }

    #[tool(
        name = "nodes",
        description = "List the machines currently reachable through the hub, each link they \
                       have connected, and the capabilities (connectors) that link offers. Use \
                       this to find out what exists before addressing work to a node."
    )]
    async fn nodes(&self) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        // No arguments: reads are link-agnostic, so there is no link to select
        // and nothing for the caller to get wrong.
        match hub.topology().await {
            Ok(snapshot) => Ok(CallToolResult::success(vec![ContentBlock::text(
                render_mesh(&snapshot),
            )])),
            // Surface the failure as a tool error rather than as empty output:
            // "nothing is connected" and "the hub did not answer" must never
            // look alike to the agent.
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(
                e.to_string(),
            )])),
        }
    }

    #[tool(
        name = "job_list",
        description = "List the jobs a node's substrate knows about, with each one's state. \
                       Jobs outlive the session that started them, so work started earlier \
                       shows up here too."
    )]
    async fn job_list(
        &self,
        Parameters(args): Parameters<NodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::list(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
            )
            .await
            .map(|r| jobs::render_jobs(&r)),
        )
    }

    #[tool(
        name = "job_rules",
        description = "List a node's effective job rules: the merged seed and standing \
                       allow/deny argvs, each with its exact argv and source. Read-only; a \
                       node that does not offer the rules connector is named rather than shown \
                       as having no rules."
    )]
    async fn job_rules(
        &self,
        Parameters(args): Parameters<RulesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_RULES_CONNECTOR);
        reply(
            rules::list(&hub, target(&args.node, &args.link), connector)
                .await
                .map(|r| rules::render_rules(&r)),
        )
    }

    // implements: 697607e58bd62007b0f27e82950f08bd0ba44177fa7179ea1bd9a8293afeceb1@697607e58bd62007b0f27e82950f08bd0ba44177fa7179ea1bd9a8293afeceb1
    #[tool(
        name = "repo_status",
        description = "Inspect tracked git repositories on a fleet node via its `repo-0` \
                       connector: branch, HEAD SHA, ahead/behind counts, dirtiness, and \
                       last error."
    )]
    async fn repo_status(
        &self,
        Parameters(args): Parameters<FleetNodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_REPO_CONNECTOR);
        reply(
            fleet::repo_status(&hub, target(&args.node, &args.link), connector)
                .await
                .map(|r| fleet::render_repos(&r.repos)),
        )
    }

    #[tool(
        name = "repo_fetch",
        description = "Run `git fetch` on one or all tracked repositories on a fleet node via \
                       `repo-0` (using the node's configured proxy_env) and return refreshed \
                       repository status."
    )]
    async fn repo_fetch(
        &self,
        Parameters(args): Parameters<RepoFetchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_REPO_CONNECTOR);
        reply(
            fleet::repo_fetch(&hub, target(&args.node, &args.link), connector, args.name)
                .await
                .map(|r| fleet::render_repos(&r.repos)),
        )
    }

    #[tool(
        name = "repo_sync",
        description = "Start a guarded fast-forward `git merge --ff-only` job on a fleet \
                       node's tracked repository via `repo-0`. Set `fetch_first: true` to \
                       fetch before merging in one call. Follow progress with `job_wait` / \
                       `job_tail`."
    )]
    async fn repo_sync(
        &self,
        Parameters(args): Parameters<RepoSyncArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_REPO_CONNECTOR);
        let name = args.name.clone();
        reply(
            fleet::repo_sync(
                &hub,
                target(&args.node, &args.link),
                connector,
                args.name,
                args.target_sha,
                args.fetch_first,
            )
            .await
            .map(|r| fleet::render_sync_reply(&name, &r)),
        )
    }

    #[tool(
        name = "nix_status",
        description = "Inspect active NixOS / Darwin / Home Manager generations, active \
                       update job, and any pending rollback timer on a fleet node via `nix-0`."
    )]
    async fn nix_status(
        &self,
        Parameters(args): Parameters<FleetNodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_NIX_CONNECTOR);
        reply(
            fleet::nix_status(&hub, target(&args.node, &args.link), connector)
                .await
                .map(|r| fleet::render_nix_status(&r)),
        )
    }

    #[tool(
        name = "nix_update",
        description = "Start a guarded Nix rebuild/switch job on a fleet node via `nix-0` \
                       (using the node's configured proxy_env). Returns `job_id` and, when \
                       Tier 2 confirmation is required, `confirm_token` for `nix_confirm`."
    )]
    async fn nix_update(
        &self,
        Parameters(args): Parameters<NixUpdateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let scope = match fleet::parse_update_scope(&args.scope) {
            Ok(scope) => scope,
            Err(err) => return reply(Err(err)),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_NIX_CONNECTOR);
        let req = moco_nix::wire::UpdateRequest {
            target_sha: args.target_sha,
            scope,
            dry_build_only: args.dry_build_only,
            rollback_timeout_secs: args.rollback_timeout_secs,
        };
        reply(
            fleet::nix_update(&hub, target(&args.node, &args.link), connector, req)
                .await
                .map(|r| fleet::render_update_reply(&r)),
        )
    }

    #[tool(
        name = "nix_confirm",
        description = "Confirm an armed Tier 2 Nix rollback timer on a fleet node via `nix-0`, \
                       disarming automatic rollback."
    )]
    async fn nix_confirm(
        &self,
        Parameters(args): Parameters<NixConfirmArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let connector = args.connector.as_deref().unwrap_or(DEFAULT_NIX_CONNECTOR);
        reply(
            fleet::nix_confirm(&hub, target(&args.node, &args.link), connector, args.token)
                .await
                .map(|r| fleet::render_nix_status(&r)),
        )
    }

    #[tool(
        name = "recipes",
        description = "List a node's own recipes: named commands its manifest declares, each \
                       with what it is for, what it runs and where. Start one with job_start, \
                       node_recipe true — from any host, without knowing its exact argv."
    )]
    async fn recipes(
        &self,
        Parameters(args): Parameters<NodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let target = target(&args.node, &args.link);
        let plain = jobs::recipes(&hub, target.clone(), &connector_id(&args.connector)).await;
        let choices = puppets::list_best_effort(&hub, target, DEFAULT_PUPPETS_CONNECTOR).await;
        reply(
            plain.map(|plain_reply| {
                puppets::render_combined_recipes(&plain_reply, choices.as_ref())
            }),
        )
    }

    #[tool(
        name = "puppet_spawn",
        description = "Start a node's puppet choice recipe, wait for structured readiness and authenticated PUPPET OK, and return the paired target, code and job. No screen polling or caller sleeps. Returns pending approval, denial, exit or timeout as an error."
    )]
    async fn puppet_spawn(
        &self,
        Parameters(args): Parameters<PuppetSpawnArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let request = crate::puppet_spawn::SpawnRequest {
            node: args.node,
            variant: args.variant,
            cwd: args.cwd,
            worktree: args.worktree,
            timeout: std::time::Duration::from_secs(args.timeout_s.unwrap_or(90).max(1)),
            owner: None,
            pooled: false,
        };
        let result = crate::puppet_spawn::spawn(
            &hub,
            &crate::session::mailbox_parent(self.context.as_ref()),
            request,
        )
        .await
        .and_then(|spawned| {
            serde_json::to_string(&spawned)
                .map_err(|error| crate::ShimError::Hub(error.to_string()))
        });
        reply(result)
    }

    #[tool(
        name = "puppet_claim",
        description = "Atomically claim a fresh single-use warm puppet on the local node, or fall back to puppet_spawn. Returns after authenticated PUPPET OK and starts one replacement in the background. Pool storage is local to the node."
    )]
    async fn puppet_claim(
        &self,
        Parameters(args): Parameters<PuppetSpawnArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let key = crate::puppet_pool::PoolKey {
            node: args.node,
            variant: args.variant,
            cwd: args.cwd,
            worktree: args.worktree,
        };
        let timeout = std::time::Duration::from_secs(args.timeout_s.unwrap_or(90).max(1));
        let parent = crate::session::mailbox_parent(self.context.as_ref());
        let pool = crate::puppet_pool::default_dir();
        let result = if key.node == kudo_agent::env::node_name() {
            crate::puppet_pool::claim(&hub, &parent, &pool, &key, timeout).await
        } else {
            crate::puppet_spawn::spawn(
                &hub,
                &parent,
                crate::puppet_spawn::SpawnRequest {
                    node: key.node.clone(),
                    variant: key.variant.clone(),
                    cwd: key.cwd.clone(),
                    worktree: key.worktree,
                    timeout,
                    owner: None,
                    pooled: false,
                },
            )
            .await
        };
        if result.is_ok() && key.node == kudo_agent::env::node_name() {
            let hub = hub.clone();
            tokio::spawn(async move {
                if let Err(error) = crate::puppet_pool::fill(&hub, &pool, &key, timeout).await {
                    eprintln!("puppet pool replacement: {error}");
                }
            });
        }
        reply(result.and_then(|claimed| {
            serde_json::to_string(&claimed)
                .map_err(|error| crate::ShimError::Hub(error.to_string()))
        }))
    }

    #[tool(
        name = "puppet_pool_release",
        description = "Kill a claimed pool puppet's recorded job using its fixed pool owner. The release skill handles QUIT and peer-state release; this tool supplies the cwd-independent kill."
    )]
    async fn puppet_pool_release(
        &self,
        Parameters(args): Parameters<PoolReleaseArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let parent = crate::session::mailbox_parent(self.context.as_ref());
        let result = async {
            let driver = hub
                .session_info()
                .ok_or_else(|| crate::ShimError::Hub("no registered driver session".into()))?;
            let state = crate::puppet::load(&parent, &driver.id)
                .ok_or_else(|| crate::ShimError::Hub("puppet drive is off".into()))?;
            let peer = state
                .peers
                .iter()
                .find(|peer| peer.id == args.target)
                .ok_or_else(|| crate::ShimError::Hub("target is not recorded".into()))?;
            let owner = peer.owner.as_deref().ok_or_else(|| {
                crate::ShimError::Hub("target is not pool-owned; use job_kill".into())
            })?;
            let job = peer
                .job
                .as_deref()
                .ok_or_else(|| crate::ShimError::Hub("target has no recorded job".into()))?;
            let node = peer
                .node
                .as_deref()
                .ok_or_else(|| crate::ShimError::Hub("target has no recorded node".into()))?;
            crate::puppet_spawn::kill_with_owner(&hub, node, job, Some(owner)).await?;
            Ok(format!("killed pool job {job}"))
        }
        .await;
        reply(result)
    }

    #[tool(
        name = "job_start",
        description = "Start a job this workspace declares in its manifest, by name — or, \
                       with node_recipe, one of the node's own recipes (see `recipes`), from \
                       any host. For a choice recipe, pass `variant` and `cwd` from its listed \
                       choices. Prefer this over job_start_adhoc: a declaration is \
                       reproducible, is reviewed in version control, and carries its own \
                       lifetime, restart policy and port. The manifest is re-read on every \
                       start, so an edit takes effect immediately. Either way the node's gate \
                       decides, as for any start."
    )]
    async fn job_start(
        &self,
        Parameters(args): Parameters<StartNamedArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let has_choice_args = args.variant.is_some() || args.cwd.is_some() || args.worktree;
        if has_choice_args && !args.node_recipe {
            return reply(Err(crate::error::ShimError::Hub(
                "`variant`, `cwd`, and `worktree` are only valid with `node_recipe: true`"
                    .to_owned(),
            )));
        }
        let tgt = target(&args.node, &args.link);
        let job_conn = connector_id(&args.connector);

        let started = if args.node_recipe {
            let caller_cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            puppets::start_node_recipe(
                &hub,
                tgt.clone(),
                &job_conn,
                DEFAULT_PUPPETS_CONNECTOR,
                args.name,
                args.variant,
                args.cwd,
                args.worktree,
                jobs::session_caller(),
                caller_cwd,
            )
            .await
        } else {
            jobs::start_named_gated(
                &hub,
                tgt.clone(),
                &job_conn,
                StartNamedRequest {
                    node_recipe: false,
                    name: args.name,
                    caller: jobs::session_caller(),
                },
            )
            .await
        };
        self.finish_gated_start(&hub, tgt, &job_conn, &args.node, started, String::new())
            .await
    }

    #[tool(
        name = "job_restart",
        description = "Stop a declared job and start it again from its *current* declaration. \
                       The manifest is re-read and re-authorized, so an edit takes effect and \
                       a newly-disallowed command is refused. Ad-hoc jobs cannot be restarted \
                       — there is no declaration to re-read."
    )]
    async fn job_restart(
        &self,
        Parameters(args): Parameters<RestartArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::restart(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                RestartRequest {
                    id: args.id,
                    caller: jobs::session_caller(),
                },
            )
            .await
            .map(|r| format!("restarted as job {}", r.id)),
        )
    }

    #[tool(
        name = "job_ensure",
        description = "Start this workspace's session-autostart jobs that are not already \
                       running. Idempotent and safe to re-run: it starts what is missing and \
                       never stops or restarts anything. Run it once at the start of a session."
    )]
    async fn job_ensure(
        &self,
        Parameters(args): Parameters<NodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::ensure(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                EnsureRequest {
                    caller: jobs::session_caller(),
                },
            )
            .await
            .map(|r| {
                if r.started.is_empty() {
                    "everything declared for this session is already running".to_string()
                } else {
                    format!("started: {}", r.started.join(", "))
                }
            }),
        )
    }

    #[tool(
        name = "job_clear",
        description = "Forget this workspace's finished jobs. Only finished ones — a running \
                       job is left strictly alone, so this can never stop anything. Their \
                       output goes with them, so read anything you still need first."
    )]
    async fn job_clear(
        &self,
        Parameters(args): Parameters<NodeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::clear(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                ClearRequest {
                    caller: jobs::session_caller(),
                },
            )
            .await
            .map(|r| format!("cleared {} finished job(s)", r.removed)),
        )
    }

    #[tool(
        name = "job_start_adhoc",
        description = "Start an arbitrary command as a job, without a declaration. Use \
                       job_start instead when the workspace declares what you want — this is \
                       for one-off work. Ad-hoc jobs cannot be restarted."
    )]
    async fn job_start_adhoc(
        &self,
        Parameters(args): Parameters<StartArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        // The working directory defaults to **this shim's own** on its own
        // node — the session's project directory, inherited for free because
        // the shim runs as a child of the session — and to the node's allowed
        // root anywhere else, where this path does not exist.
        let cwd = match args.cwd {
            Some(cwd) => cwd,
            None => match jobs::adhoc_cwd(
                &args.node,
                &crate::cli::node_name(),
                std::env::current_dir(),
            ) {
                Ok(cwd) => cwd,
                Err(e) => return reply(Err(e)),
            },
        };

        let argv = args.argv.clone();
        let started = jobs::start_gated(
            &hub,
            target(&args.node, &args.link),
            &connector_id(&args.connector),
            StartRequest {
                argv: args.argv,
                cwd,
                deadline_ms: args.timeout_ms.unwrap_or(0),
                caller: jobs::session_caller(),
                env: vec![],
                human_view: moco_job::lens::HumanView::Logs,
            },
        )
        .await;
        // A context-bound session traces the jobs it starts, so its context says what ran on
        // which node under which authority; the trace kino is citable. Best
        // effort: the job is started.
        let mut cite = String::new();
        if let (Ok(s), Some(setup)) = (&started, &self.context) {
            match context_tools::trace_job_start(setup, &args.node, &s.id, s.waiting, &argv, now())
            {
                Ok(id) => cite = format!(" (recorded as kino://{id})"),
                Err(e) => eprintln!("kudo: could not trace job {}: {e}", s.id),
            }
        }
        self.finish_gated_start(
            &hub,
            target(&args.node, &args.link),
            &connector_id(&args.connector),
            &args.node,
            started,
            cite,
        )
        .await
    }

    async fn finish_gated_start(
        &self,
        hub: &HubClient,
        target: Target,
        connector: &str,
        node: &str,
        started: Result<jobs::Started, crate::error::ShimError>,
        cite: String,
    ) -> Result<CallToolResult, ErrorData> {
        // Refused at the start (a deny rule), or done already: say how it
        // ended and under which authority, not that it started.
        let ended = match &started {
            Ok(s) if s.status.is_terminal() => jobs::wait_for(
                hub,
                target.clone(),
                connector,
                &s.id,
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
            )
            .await
            .ok()
            .flatten(),
            _ => None,
        };
        let mut cite_end = String::new();
        if let (Ok(s), Some(end)) = (&started, &ended) {
            cite_end = self
                .trace_end(hub, target, connector, node, &s.id, end)
                .await;
        }
        reply(started.map(|s| {
            let wt_note = match (&s.worktree, &s.branch) {
                (Some(wt), Some(br)) => format!(" (worktree: {wt}, branch: {br})"),
                (Some(wt), None) => format!(" (worktree: {wt})"),
                _ => String::new(),
            };
            if let Some(end) = &ended {
                format!(
                    "job {} ended {}{} under {}{wt_note}{cite_end}",
                    s.id,
                    jobs::status_word(&end.status),
                    jobs::end_note(&end.status),
                    jobs::verdict_word(end.verdict)
                )
            } else if s.waiting {
                format!(
                    "job {} is waiting for the author's verdict on node {node}{wt_note}{cite}: no rule \
                     allows this exact argv there. job_wait it — it runs once approved, or \
                     comes back denied (an unanswered request is denied after the node's \
                     timeout, 30 minutes by default).",
                    s.id
                )
            } else {
                format!("started job {}{wt_note}{cite}", s.id)
            }
        }))
    }

    #[tool(
        name = "job_wait",
        description = "Wait for a job to end — including one waiting for the author's verdict — \
                       and say how it ended and under which authority (a rule, the author's \
                       approval, or a denial). Comes back after timeout_s (default 120) if it \
                       has not ended yet; wait again. Read its output with job_tail."
    )]
    async fn job_wait(
        &self,
        Parameters(args): Parameters<WaitArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let budget = std::time::Duration::from_secs(args.timeout_s.unwrap_or(120).min(1500));
        let ended = jobs::wait_for(
            &hub,
            target(&args.node, &args.link),
            &connector_id(&args.connector),
            &args.id,
            budget,
            std::time::Duration::from_secs(2),
        )
        .await;
        let mut cite = String::new();
        if let Ok(Some(end)) = &ended {
            cite = self
                .trace_end(
                    &hub,
                    target(&args.node, &args.link),
                    &connector_id(&args.connector),
                    &args.node,
                    &args.id,
                    end,
                )
                .await;
        }
        reply(ended.map(|end| match end {
            Some(end) => format!(
                "job {} ended {}{} under {}{cite}",
                args.id,
                jobs::status_word(&end.status),
                jobs::end_note(&end.status),
                jobs::verdict_word(end.verdict)
            ),
            None => format!(
                "job {} has not ended after {}s (still running, or still waiting for a \
                 verdict); wait again",
                args.id,
                budget.as_secs()
            ),
        }))
    }

    #[tool(
        name = "job_tail",
        description = "Read a job's output and its current state. Pass the previous reply's \
                       next_offset to get only what is new. This is also how you learn a job \
                       finished — the state comes back with every read."
    )]
    async fn job_tail(
        &self,
        Parameters(args): Parameters<TailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        let tailed = jobs::tail(
            &hub,
            target(&args.node, &args.link),
            &connector_id(&args.connector),
            TailRequest {
                id: args.id.clone(),
                offset: args.offset.unwrap_or(0),
            },
        )
        .await;
        // A session that sees its job end here traces the end, as job_wait does
        // — only for a job it started whose end is not traced yet, so a
        // finished job's every read costs no extra calls.
        let mut cite = String::new();
        if let Some(setup) = &self.context
            && let Ok(t) = &tailed
            && t.status.is_terminal()
            && context_tools::awaits_end(setup, &args.id).unwrap_or(false)
            && let Ok(Some(end)) = jobs::wait_for(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                &args.id,
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
            )
            .await
        {
            cite = self
                .trace_end(
                    &hub,
                    target(&args.node, &args.link),
                    &connector_id(&args.connector),
                    &args.node,
                    &args.id,
                    &end,
                )
                .await;
        }
        let opts = jobs::TailRenderOptions {
            max_bytes: match args.max_bytes {
                Some(0) => None,
                Some(n) => Some(n),
                None => Some(jobs::DEFAULT_TAIL_MAX_BYTES),
            },
            raw: args.raw,
        };
        reply(tailed.map(|r| format!("{}{cite}", jobs::render_tail_with(&r, opts))))
    }

    #[tool(
        name = "job_read",
        description = "Read a job's findings through its machine view — the structured sidecar \
                       it declares, if it declares one. **Prefer this over job_tail**: it is a \
                       few hundred bytes of answer instead of the whole terminal stream. The \
                       reply says which channel it came from, and falls back to scrollback for \
                       a job that declares no machine view."
    )]
    async fn job_read(
        &self,
        Parameters(args): Parameters<TailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::machine(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                MachineRequest {
                    id: args.id,
                    offset: args.offset.unwrap_or(0),
                },
            )
            .await
            .map(|r| jobs::render_machine(&r)),
        )
    }

    #[tool(
        name = "job_screen",
        description = "What this job's terminal looks like right now — the visible screen, not \
                       its history. Use this for anything that redraws (progress bars, TUIs, \
                       test runners): job_tail would give you every superseded frame, this \
                       gives you the current one."
    )]
    async fn job_screen(
        &self,
        Parameters(args): Parameters<KillArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::screen(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                ScreenRequest { id: args.id },
            )
            .await
            .map(|r| jobs::render_screen(&r)),
        )
    }

    #[tool(
        name = "job_stats",
        description = "What a job is consuming — CPU and memory, now and at peak over the last \
                       minute. Use this to find what is loading a machine. Limits a job declares \
                       are advisory: a breach is reported here and nothing acts on it."
    )]
    async fn job_stats(
        &self,
        Parameters(args): Parameters<KillArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::stats(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                StatsRequest { id: args.id },
            )
            .await
            .map(|r| jobs::render_stats(&r)),
        )
    }

    #[tool(
        name = "job_kill",
        description = "Stop a running job. Its record and its output stay readable afterwards, \
                       so you can still see how it ended."
    )]
    async fn job_kill(
        &self,
        Parameters(args): Parameters<KillArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let hub = match self.need_hub().await {
            Ok(hub) => hub,
            Err(no_hub) => return Ok(no_hub),
        };
        reply(
            jobs::kill(
                &hub,
                target(&args.node, &args.link),
                &connector_id(&args.connector),
                KillRequest {
                    id: args.id,
                    caller: jobs::session_caller(),
                },
            )
            .await
            .map(|r| format!("kill requested for job {}", r.id)),
        )
    }
}

/// The `tools/list` reply. Written out rather than left to the macro, which
/// omits the freshness fields MCP 2026-07-28 requires (see the test below).
/// The list depends on this session's environment, so it is private to it;
/// a zero ttl asks the client to re-list rather than trust a cache.
fn tool_list(tools: Vec<rmcp::model::Tool>) -> rmcp::model::ListToolsResult {
    let mut reply = rmcp::model::ListToolsResult::with_all_items(tools);
    reply.ttl_ms = Some(0);
    reply.cache_scope = Some(rmcp::model::CacheScope::Private);
    reply
}

/// The server's own identity and hints.
///
/// Named for **this** shim, not for the SDK that carries it: the agent sees this
/// name when choosing a tool, and "rmcp" would tell it nothing about what is on
/// the other side.
#[tool_handler]
impl ServerHandler for ShimServer {
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, ErrorData> {
        Ok(tool_list(self.listed_tools()))
    }

    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::default();
        info.protocol_version = ProtocolVersion::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info.name = "kudo-shim".to_string();
        info.server_info.version = env!("CARGO_PKG_VERSION").to_string();
        info.instructions = Some(match self.hub.as_ref() {
            HubState::Dialled(_) | HubState::Lazy { .. } => {
                "Reaches capabilities running on machines in the kudo mesh, through the hub. \
                      Start with `nodes` to see which machines are connected and what each can \
                      do; address later work to a node by name."
                    .to_string()
            }
            HubState::Absent(why) => format!(
                "This session has no hub ({why}): the context tools — context_read, evidence, \
                 pull, submit, release, inbox — work against the context store directly; the job \
                 and node tools are unavailable."
            ),
        });
        info
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compile-time assertion that the macro produced a real MCP server:
    /// without this, a change to the attribute could silently leave the tools
    /// unrouted and nothing would fail until a client connected.
    /// The agent CLI negotiates MCP 2026-07-28, which requires `ttlMs` and
    /// `cacheScope` on a `tools/list` reply. Without them it rejects the reply
    /// and the session silently has no kudo tools at all.
    #[test]
    fn the_tool_list_carries_what_2026_07_28_requires() {
        let reply = serde_json::to_value(tool_list(ShimServer::tool_router().list_all())).unwrap();
        assert!(reply["ttlMs"].is_u64(), "{reply}");
        assert!(
            matches!(reply["cacheScope"].as_str(), Some("public" | "private")),
            "{reply}"
        );
        assert!(reply["tools"].as_array().is_some_and(|t| !t.is_empty()));
    }

    /// A node's recipes are a tool, and `job_start` takes `node_recipe`.
    // implements: 7735b6fcb04483f5bb958b825bd6e7057146db208d5f5e5b9da25d4ad9dcff01
    #[test]
    fn recipes_are_a_tool_and_job_start_can_mean_one() {
        let tools = ShimServer::tool_router().list_all();
        assert!(tools.iter().any(|t| t.name == "recipes"));
        let start = tools.iter().find(|t| t.name == "job_start").unwrap();
        let schema = serde_json::to_value(&*start.input_schema).unwrap();
        assert!(schema["properties"]["node_recipe"].is_object(), "{schema}");
    }

    /// The rules capability is a tool with a node and an optional connector.
    #[test]
    fn job_rules_lists_a_nodes_effective_rules() {
        let tools = ShimServer::tool_router().list_all();
        let tool = tools.iter().find(|t| t.name == "job_rules").unwrap();
        let schema = serde_json::to_value(&*tool.input_schema).unwrap();
        assert!(schema["properties"]["node"].is_object(), "{schema}");
        assert!(schema["properties"]["connector"].is_object(), "{schema}");
    }

    /// A context-bound session sees the context tools beside the job tools.
    #[test]
    fn the_context_tools_are_routed() {
        let names: Vec<String> = ShimServer::tool_router()
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        for tool in ["context_read", "inbox", "evidence"] {
            assert!(
                names.iter().any(|n| n == tool),
                "{tool} missing from {names:?}"
            );
        }
    }

    #[test]
    fn remote_intake_tools_are_routed() {
        let tools = ShimServer::tool_router().list_all();
        for name in ["send_note", "intake_list"] {
            assert!(tools.iter().any(|tool| tool.name == name), "{name}");
        }
        let send = tools.iter().find(|tool| tool.name == "send_note").unwrap();
        let schema = serde_json::to_value(&*send.input_schema).unwrap();
        for field in ["node", "target", "title", "body", "attestation"] {
            assert!(schema["properties"].get(field).is_some(), "{schema}");
            assert!(
                schema["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|value| value == field)),
                "{field} is not required: {schema}"
            );
        }
    }

    #[test]
    fn fleet_repo_and_nix_tools_are_routed() {
        let tools = ShimServer::tool_router().list_all();
        for name in [
            "repo_status",
            "repo_fetch",
            "repo_sync",
            "nix_status",
            "nix_update",
            "nix_confirm",
        ] {
            assert!(tools.iter().any(|tool| tool.name == name), "{name}");
        }
        let sync = tools.iter().find(|t| t.name == "repo_sync").unwrap();
        let schema = serde_json::to_value(&*sync.input_schema).unwrap();
        assert!(schema["properties"]["fetch_first"].is_object(), "{schema}");
    }

    #[test]
    fn the_macro_generates_a_server_handler() {
        fn assert_handler<T: rmcp::ServerHandler>() {}
        assert_handler::<ShimServer>();
    }
}
