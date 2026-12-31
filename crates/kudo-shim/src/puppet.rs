//! Puppet mode: a session that can be driven from another session.
//!
//! A target and a controller each hold a small state file keyed by session id;
//! a Stop hook running `kudo-shim wait-message` blocks on the session's
//! mailbox and exits 2 with the mail, which wakes an idle Claude Code session;
//! run as a background command, its completion wakes an idle agy session.
//!
//! implements: 062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008@062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008
//! implements: f2aab41ad185ec4028247ea20707874608ad4a0f59d050eeded1957b3a608df0@35d90b8b1bc4cfbf0436cf41a8371ebe91caa6901903c73df0ae73bc8bb16345
//! implements: 0fd8dc8692b2bd6f9280e52d894fa40933b87eeed4b4c6c5de88f7b80764bd18@756eb1c5c5cd5997c2c951d015e9b4258db45dd0f7a414e4ebc447ff4203e070

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hub_protocol::SessionMessage;
use kudo_agent::SessionMailbox;
use kudo_agent::puppet_progress::{
    CallSample, PROGRESS_RING_CAP, PROGRESS_VERSION, ProgressRecord, extract_target,
    fingerprint_call, is_mutating_tool, short_sha256_hex,
};
use serde_json::{Map, Value, json};

/// Where puppet state and generations live under the mailbox parent.
const STATE_DIR: &str = "puppet";
/// How often the waiter looks at the mailbox.
const POLL: Duration = Duration::from_millis(250);
/// The shim records only its direct parent, the CLI. Writing shared ancestors
/// (a tmux server, a login shell) would let one session resolve to another.
const REMEMBER_DEPTH: usize = 1;
/// The hook may read through a shell between it and the CLI.
const RESOLVE_DEPTH: usize = 4;

/// What a session is in puppet mode for: inbound target, outbound
/// controller, or both at once.
// implements: 37f37525776c90d0ba6c498def6b492d4305260f9345940a17443782d76b81a6@37f37525776c90d0ba6c498def6b492d4305260f9345940a17443782d76b81a6
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Publishes a code and runs a controller's prompts.
    Target,
    /// Forwards prompts to a target and shows its replies.
    Drive,
    /// Inbound target and outbound controller at the same time.
    Both,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Drive => "drive",
            Self::Both => "both",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "target" => Some(Self::Target),
            "drive" => Some(Self::Drive),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    /// Whether this role holds the inbound target capability.
    pub fn is_target(self) -> bool {
        matches!(self, Self::Target | Self::Both)
    }

    /// Whether this role holds the outbound controller capability.
    pub fn is_drive(self) -> bool {
        matches!(self, Self::Drive | Self::Both)
    }

    /// Whether a session holds both capabilities at once.
    pub fn is_both(self) -> bool {
        matches!(self, Self::Both)
    }

    /// Add the target capability, promoting to `Both` when drive is present.
    pub fn with_target(self) -> Self {
        match self {
            Self::Drive | Self::Both => Self::Both,
            Self::Target => Self::Target,
        }
    }

    /// Add the drive capability, promoting to `Both` when target is present.
    pub fn with_drive(self) -> Self {
        match self {
            Self::Target | Self::Both => Self::Both,
            Self::Drive => Self::Drive,
        }
    }

    /// Remove one capability; `None` when no capability remains.
    pub fn without_target(self) -> Option<Self> {
        match self {
            Self::Target => None,
            Self::Both => Some(Self::Drive),
            Self::Drive => Some(Self::Drive),
        }
    }

    /// Remove the drive capability; `None` when no capability remains.
    pub fn without_drive(self) -> Option<Self> {
        match self {
            Self::Drive => None,
            Self::Both => Some(Self::Target),
            Self::Target => Some(Self::Target),
        }
    }
}

/// One target a controller drives: its session id, pass code, last sent
/// prompt number, optional spawned job id + node, and optional isolated
/// worktree path + branch.
// implements: ed27586339a56999472940bf08ae8e202b6bcdee1f1af9eeb2ad9e3db72abb9c
// implements: 94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e@94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub code: Option<String>,
    pub seq: u64,
    pub job: Option<String>,
    pub node: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub owner: Option<String>,
}

/// The state one session keeps while in puppet mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub role: Option<Role>,
    /// The target's six-digit code; for a controller, the mirrored code of the
    /// most recently recorded target.
    pub code: Option<String>,
    /// The controller a target accepted, if any.
    pub controller: Option<String>,
    /// For a controller, the most recently recorded target.
    pub target: Option<String>,
    /// The last prompt number a target ran, or the mirrored sequence of the
    /// most recently recorded target on a controller.
    pub seq: u64,
    /// On a both-role session, the target's own prompt number kept apart from
    /// the controller's mirrored `seq`.
    pub target_seq: u64,
    /// On a both-role session, the target's own six-digit code kept apart from
    /// the controller's mirrored `code`.
    pub target_code: Option<String>,
    /// The last prompt number a `UserPromptSubmit` hook saw start; kept apart
    /// from `seq` so the model's done-marker is never advanced by a hook.
    pub started_seq: u64,
    /// A fresh random token per pairing. Message ids carry it, so re-entering
    /// with the same code does not collide with ids the mailbox has seen.
    pub nonce: Option<String>,
    /// Every target a controller drives, in insertion order.
    pub peers: Vec<Peer>,
}

impl State {
    /// A fresh target-role state (no drive capability).
    pub fn new_target(code: Option<String>) -> Self {
        Self {
            role: Some(Role::Target),
            code: Some(code.unwrap_or_else(new_code)),
            controller: None,
            target: None,
            seq: 0,
            target_seq: 0,
            target_code: None,
            started_seq: 0,
            nonce: kudo_agent::new_lease_id().ok(),
            peers: Vec::new(),
        }
    }

    /// A fresh drive-role state with no peers.
    pub fn new_drive(code: Option<String>) -> Self {
        Self {
            role: Some(Role::Drive),
            code,
            controller: None,
            target: None,
            seq: 0,
            target_seq: 0,
            target_code: None,
            started_seq: 0,
            nonce: kudo_agent::new_lease_id().ok(),
            peers: Vec::new(),
        }
    }

    /// Add the target capability to an existing session state and return the
    /// resulting state. Adding target to a drive state preserves every peer
    /// and the controller's nonce; it does not mint a new code when one is
    /// already present unless an explicit code is requested.
    pub fn with_target_added(mut self, requested_code: Option<String>) -> Self {
        match self.role {
            None => {
                self.role = Some(Role::Target);
                self.code = requested_code.or(self.code).or_else(|| Some(new_code()));
            }
            Some(role) => {
                self.role = Some(role.with_target());
                // On a drive-only state the top-level `code`/`seq` belong to
                // the mirrored peer; the target side starts empty and mints
                // (or takes) its own code, leaving the drive mirror untouched.
                if !role.is_target() {
                    self.target_seq = 0;
                    self.target_code = Some(requested_code.unwrap_or_else(new_code));
                } else if let Some(code) = requested_code {
                    self.set_target_code(code);
                }
            }
        }
        self
    }

    /// Add the drive capability to an existing session state. A paired
    /// target keeps its code, controller, seq, started_seq, nonce and
    /// readiness; peers stay as they were.
    pub fn with_drive_added(mut self) -> Self {
        match self.role {
            None => {
                self.role = Some(Role::Drive);
            }
            Some(role) => {
                let was_target_only = role.is_target() && !role.is_drive();
                let next = role.with_drive();
                self.role = Some(next);
                if was_target_only && next.is_both() && self.target_code.is_none() {
                    // Keep the inbound target's own code apart from the drive
                    // mirror once it becomes `both`.
                    self.target_code = self.code.clone();
                }
            }
        }
        self
    }

    /// The six-digit code a target side uses.
    pub fn status_code(&self) -> Option<&str> {
        match self.role {
            Some(role) if role.is_target() => self.target_code.as_deref().or(self.code.as_deref()),
            _ => self.code.as_deref(),
        }
    }

    /// The target's prompt cursor, kept apart from a both-role controller
    /// mirror.
    pub fn target_seq_value(&self) -> u64 {
        match self.role {
            Some(role) if role.is_both() => self.target_seq,
            _ => self.seq,
        }
    }

    /// Set the target's prompt cursor without touching a controller mirror.
    pub fn set_target_seq(&mut self, seq: u64) {
        match self.role {
            Some(role) if role.is_both() => self.target_seq = seq,
            _ => self.seq = seq,
        }
    }

    /// Set the target code, writing the target slot on a both-role session.
    pub fn set_target_code(&mut self, code: String) {
        match self.role {
            Some(role) if role.is_both() => self.target_code = Some(code),
            _ => self.code = Some(code),
        }
    }

    /// Record or update one target and mirror it to the top-level fields.
    /// Without an explicit `seq`, an unchanged code keeps the target's last
    /// sequence while a new code starts again at 0.
    pub fn record_peer(&mut self, id: &str, code: Option<String>, seq: Option<u64>) {
        let existing = self.peers.iter().position(|peer| peer.id == id);
        let (code, seq) = match existing {
            Some(index) => {
                let code = match code {
                    Some(new_code) if Some(&new_code) != self.peers[index].code.as_ref() => {
                        Some(new_code)
                    }
                    _ => self.peers[index].code.clone(),
                };
                let reset = self.peers[index].code != code;
                let seq = seq.unwrap_or(if reset { 0 } else { self.peers[index].seq });
                (code, seq)
            }
            None => {
                // Keep a code minted by `enable --code` or left on a legacy
                // single-target state when the first peer is recorded without
                // an explicit `--code`.
                let fallback = if self.target.is_none() || self.target.as_deref() == Some(id) {
                    self.code.clone()
                } else {
                    None
                };
                (code.or(fallback), seq.unwrap_or(0))
            }
        };
        let (job, node, worktree, branch, owner) = match existing {
            Some(index) => (
                self.peers[index].job.clone(),
                self.peers[index].node.clone(),
                self.peers[index].worktree.clone(),
                self.peers[index].branch.clone(),
                self.peers[index].owner.clone(),
            ),
            None => (None, None, None, None, None),
        };
        let peer = Peer {
            id: id.to_owned(),
            code: code.clone(),
            seq,
            job,
            node,
            worktree,
            branch,
            owner,
        };
        if let Some(index) = existing {
            self.peers[index] = peer;
        } else {
            self.peers.push(peer);
        }
        self.target = Some(id.to_owned());
        self.code = code;
        self.seq = seq;
    }

    /// Record the spawned job id and/or node for an already-recorded target.
    pub fn set_peer_spawn(&mut self, id: &str, job: Option<String>, node: Option<String>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.id == id) {
            if let Some(job) = job {
                peer.job = Some(job);
            }
            if let Some(node) = node {
                peer.node = Some(node);
            }
        }
    }

    /// Record the isolated worktree path and/or branch for an already-recorded target.
    pub fn set_peer_worktree(
        &mut self,
        id: &str,
        worktree: Option<String>,
        branch: Option<String>,
    ) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.id == id) {
            if let Some(worktree) = worktree {
                peer.worktree = Some(worktree);
            }
            if let Some(branch) = branch {
                peer.branch = Some(branch);
            }
        }
    }

    /// Remove one target and re-mirror the last remaining one, or clear the
    /// mirrored fields when none remain.
    pub fn set_peer_owner(&mut self, id: &str, owner: Option<String>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.id == id) {
            peer.owner = owner;
        }
    }

    pub fn remove_peer(&mut self, id: &str) -> Option<Peer> {
        let index = self.peers.iter().position(|peer| peer.id == id)?;
        let removed = self.peers.remove(index);
        if self.target.as_deref() == Some(id) {
            if let Some(last) = self.peers.last() {
                self.target = Some(last.id.clone());
                self.code = last.code.clone();
                self.seq = last.seq;
            } else {
                self.target = None;
                self.code = None;
                self.seq = 0;
            }
        }
        Some(removed)
    }
}

/// What a waiter found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// No puppet state: the hook is inert.
    Disabled,
    /// The window passed with nothing.
    TimedOut,
    /// A newer waiter took over.
    Superseded,
    /// Mail arrived; the session should wake.
    Woke(Vec<SessionMessage>),
}

/// The directory that holds puppet state for `parent` (the mailbox parent).
pub fn state_dir(parent: &Path) -> PathBuf {
    parent.join(STATE_DIR)
}

fn token(session: &str) -> String {
    session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The state file for one session.
pub fn state_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.state", token(session)))
}

/// The newest-waiter token for one session.
fn generation_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.gen", token(session)))
}

/// Read the session's state, if it is in puppet mode.
pub fn load(parent: &Path, session: &str) -> Option<State> {
    let text = std::fs::read_to_string(state_path(parent, session)).ok()?;
    let mut state = State::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("role", value)) => state.role = Role::parse(value),
            Some(("code", value)) => state.code = Some(value.to_owned()),
            Some(("controller", value)) if !value.is_empty() => {
                state.controller = Some(value.to_owned());
            }
            Some(("target", value)) if !value.is_empty() => {
                state.target = Some(value.to_owned());
            }
            Some(("seq", value)) => state.seq = value.parse().unwrap_or(0),
            Some(("started_seq", value)) => state.started_seq = value.parse().unwrap_or(0),
            Some(("nonce", value)) if !value.is_empty() => state.nonce = Some(value.to_owned()),
            Some(("target_seq", value)) => state.target_seq = value.parse().unwrap_or(0),
            Some(("target_code", value)) if !value.is_empty() => {
                state.target_code = Some(value.to_owned());
            }
            Some(("peer", value)) => {
                let mut fields = value.split('\t');
                let (Some(id), Some(code), Some(seq)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                let job = fields.next();
                let node = fields.next();
                let worktree = fields.next();
                let branch = fields.next();
                let owner = fields.next();
                if !id.is_empty() && fields.next().is_none() {
                    state.peers.push(Peer {
                        id: id.to_owned(),
                        code: (!code.is_empty()).then(|| code.to_owned()),
                        seq: seq.parse().unwrap_or(0),
                        job: job.filter(|s| !s.is_empty()).map(str::to_owned),
                        node: node.filter(|s| !s.is_empty()).map(str::to_owned),
                        worktree: worktree.filter(|s| !s.is_empty()).map(str::to_owned),
                        branch: branch.filter(|s| !s.is_empty()).map(str::to_owned),
                        owner: owner.filter(|s| !s.is_empty()).map(str::to_owned),
                    });
                }
            }
            _ => {}
        }
    }
    // A file with no role is not puppet mode; do not wait on it.
    let role = state.role?;
    // A hand-written or legacy both-role state without separate target fields
    // keeps the mirrored code/seq as its target side.
    if role.is_both() {
        if state.target_code.is_none() {
            state.target_code = state.code.clone();
        }
    }
    // Migrate a pre-multi-target controller state into its first peer record.
    if role.is_drive()
        && state.peers.is_empty()
        && let Some(id) = state.target.clone()
    {
        state.peers.push(Peer {
            id,
            code: state.code.clone(),
            seq: state.seq,
            job: None,
            node: None,
            worktree: None,
            branch: None,
            owner: None,
        });
    }
    Some(state)
}

/// A value as one state-file line: no newlines, carriage returns, or tabs.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Replace the session's state.
pub fn save(parent: &Path, session: &str, state: &State) -> std::io::Result<()> {
    let path = state_path(parent, session);
    let dir = path.parent().unwrap_or(parent);
    std::fs::create_dir_all(dir)?;
    let mut text = format!(
        "role={}\ncode={}\ncontroller={}\ntarget={}\nseq={}\nstarted_seq={}\nnonce={}\ntarget_seq={}\ntarget_code={}\n",
        state.role.map_or("", Role::as_str),
        one_line(state.code.as_deref().unwrap_or("")),
        one_line(state.controller.as_deref().unwrap_or("")),
        one_line(state.target.as_deref().unwrap_or("")),
        state.seq,
        state.started_seq,
        one_line(state.nonce.as_deref().unwrap_or("")),
        state.target_seq,
        one_line(state.target_code.as_deref().unwrap_or(""))
    );
    for peer in &state.peers {
        text.push_str(&format!(
            "peer={}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            one_line(&peer.id),
            one_line(peer.code.as_deref().unwrap_or("")),
            peer.seq,
            one_line(peer.job.as_deref().unwrap_or("")),
            one_line(peer.node.as_deref().unwrap_or("")),
            one_line(peer.worktree.as_deref().unwrap_or("")),
            one_line(peer.branch.as_deref().unwrap_or("")),
            one_line(peer.owner.as_deref().unwrap_or(""))
        ));
    }
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        token(session),
        kudo_agent::new_lease_id()?
    ));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

/// Enter puppet mode, minting a code for a target unless one is given.
pub fn enable(
    parent: &Path,
    session: &str,
    role: Role,
    code: Option<String>,
) -> std::io::Result<State> {
    let code = match role {
        Role::Target | Role::Both => Some(code.unwrap_or_else(new_code)),
        // A controller keeps the code it was given, for QUIT and status.
        Role::Drive => code,
    };
    let state = State {
        role: Some(role),
        code: code.clone(),
        controller: None,
        target: None,
        seq: 0,
        target_seq: 0,
        target_code: role.is_both().then_some(code).flatten(),
        started_seq: 0,
        nonce: kudo_agent::new_lease_id().ok(),
        peers: Vec::new(),
    };
    save(parent, session, &state)?;
    let _ = std::fs::remove_file(generation_path(parent, session));
    Ok(state)
}

/// Leave puppet mode.
pub fn disable(parent: &Path, session: &str) {
    let _ = std::fs::remove_file(state_path(parent, session));
    let _ = std::fs::remove_file(generation_path(parent, session));
    let _ = std::fs::remove_file(hub_hint_path(parent, session));
    let _ = std::fs::remove_file(notify_dedupe_path(parent, session));
    let _ = std::fs::remove_file(notify_lock_path(parent, session));
    let _ = std::fs::remove_file(progress_path(parent, session));
    let _ = std::fs::remove_file(line_cache_path(parent, session));
    if let Some(controller) = std::env::var_os("KUDO_PUPPET_CONTROLLER_FILE") {
        let _ = std::fs::remove_file(kudo_agent::puppet_ready::ready_path(&PathBuf::from(
            controller,
        )));
    }
}

/// A six-digit code: four bytes from the kernel, or the clock as a fallback.
fn new_code() -> String {
    let mut bytes = [0u8; 4];
    let value = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map(|()| u32::from_le_bytes(bytes))
        .unwrap_or_else(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos())
        });
    format!("{:06}", value % 1_000_000)
}

/// Where the shim records its CLI session. Under `$HOME`, not the store: the
/// shim and a hook may resolve the store path differently, and this mapping is
/// how the hook learns both the session and the shim's store.
fn cli_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(".local/state/kudo/cli")
}

fn by_cli_path(cli_dir: &Path, pid: u32, start: &str) -> PathBuf {
    cli_dir.join(format!("{pid}-{start}"))
}

/// One by-CLI mapping: the session, and the store its shim writes mail under.
struct CliRecord {
    session: String,
    store: Option<PathBuf>,
}

fn read_cli_record(cli_dir: &Path, pid: u32, start: &str) -> Option<CliRecord> {
    let text = std::fs::read_to_string(by_cli_path(cli_dir, pid, start)).ok()?;
    let mut session = None;
    let mut store = None;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("id", value)) if !value.is_empty() => session = Some(value.to_owned()),
            Some(("store", value)) if !value.is_empty() => {
                store = Some(PathBuf::from(value));
            }
            _ => {}
        }
    }
    if session.is_none() {
        // An older mapping was just the id, with no store.
        let bare = text.trim();
        if !bare.is_empty() && !bare.contains('=') {
            session = Some(bare.to_owned());
        }
    }
    Some(CliRecord {
        session: session?,
        store,
    })
}

/// Record `session` against this process's direct parent — the CLI — so a hook
/// it spawns can find the mailbox without `KUDO_SESSION_ID`. Only the direct
/// parent: writing shared ancestors (a tmux server, a login shell) would let
/// one session resolve to another.
pub fn remember_session(parent: &Path, session: &str) {
    remember_full(&cli_dir(), parent, session, None);
}

/// Record a bare session and its hub hints, including its `SessionInfo` so a
/// status hook can send with the target's authenticated identity.
pub fn remember_session_info(parent: &Path, info: &hub_protocol::SessionInfo) {
    remember_full(&cli_dir(), parent, &info.id, Some(info));
}

fn remember_full(
    cli_dir: &Path,
    parent: &Path,
    session: &str,
    info: Option<&hub_protocol::SessionInfo>,
) {
    for (pid, start) in crate::process::ancestors(REMEMBER_DEPTH) {
        let path = by_cli_path(cli_dir, pid, &start);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut text = format!("id={}\nstore={}\n", one_line(session), parent.display());
        if let Ok(addr) = std::env::var("KUDO_HUB_ADDR")
            && !addr.is_empty()
        {
            text.push_str(&format!("hub_addr={}\n", one_line(&addr)));
        }
        if let Some(env_file) = default_hub_env() {
            text.push_str(&format!(
                "hub_env={}\n",
                one_line(&env_file.display().to_string())
            ));
        }
        let _ = std::fs::write(path, text);
    }
    if let Ok(addr) = std::env::var("KUDO_HUB_ADDR") {
        let _ = save_hub_hint(parent, session, &addr, default_hub_env().as_deref(), info);
    }
}

/// [`remember_session`] against an explicit mapping directory.
pub fn remember_session_at(cli_dir: &Path, parent: &Path, session: &str) {
    for (pid, start) in crate::process::ancestors(REMEMBER_DEPTH) {
        let path = by_cli_path(cli_dir, pid, &start);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            path,
            format!("id={}\nstore={}\n", one_line(session), parent.display()),
        );
    }
}

/// The default env file a node deployment writes for the shim.
pub fn default_hub_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join(".config/kudo/hub.env"))
        .filter(|path| path.is_file())
}

/// Where a session's hub connection hints live, so a `--session <id>` hook can
/// dial without a by-CLI mapping lookup.
fn hub_hint_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.hub", token(session)))
}

/// Record the hub address, env file, and session identity a hook uses.
pub fn save_hub_hint(
    parent: &Path,
    session: &str,
    addr: &str,
    env_file: Option<&Path>,
    info: Option<&hub_protocol::SessionInfo>,
) -> std::io::Result<()> {
    if addr.is_empty() {
        return Ok(());
    }
    let path = hub_hint_path(parent, session);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = format!("addr={}\n", one_line(addr));
    if let Some(env_file) = env_file {
        text.push_str(&format!(
            "env={}\n",
            one_line(&env_file.display().to_string())
        ));
    }
    if let Some(info) = info
        && let Ok(encoded) = facet_json::to_string(info)
    {
        text.push_str(&format!("session_info={}\n", one_line(&encoded)));
    }
    std::fs::write(path, text)
}

/// The hub address, env file, and session identity recorded for `session`.
pub fn load_hub_hint(
    parent: &Path,
    session: &str,
) -> (
    Option<String>,
    Option<PathBuf>,
    Option<hub_protocol::SessionInfo>,
) {
    let Ok(text) = std::fs::read_to_string(hub_hint_path(parent, session)) else {
        return (None, None, None);
    };
    let mut addr = None;
    let mut env_file = None;
    let mut info = None;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("addr", value)) if !value.is_empty() => addr = Some(value.to_owned()),
            Some(("env", value)) if !value.is_empty() => env_file = Some(PathBuf::from(value)),
            Some(("session_info", value)) => {
                info = facet_json::from_str(value).ok();
            }
            _ => {}
        }
    }
    (addr, env_file, info)
}

/// What a target's `puppet notify` hook wants to tell its controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyStatus {
    Started { seq: u64 },
    Waiting { seq: u64, message: String },
}

impl NotifyStatus {
    pub fn body(&self) -> String {
        match self {
            Self::Started { seq } => format!("PUPPET STATUS #{seq}: started"),
            Self::Waiting { seq, message } => format!("PUPPET STATUS #{seq}: waiting — {message}"),
        }
    }
}

/// Classify one hook payload against this session's puppet state. Pure and
/// hub-free: returns `None` for anything that must not send a status message.
pub fn classify_notify(state: &State, event: &str, input: &Value) -> Option<NotifyStatus> {
    if !state.role.is_some_and(Role::is_target) {
        return None;
    }
    state.controller.as_ref()?;
    match event {
        "user-prompt-submit" => {
            let prompt = input.get("prompt")?.as_str()?;
            let code = state.status_code()?;
            let trimmed = prompt.trim_start();
            // Claude Code wraps an asyncRewake wake in <task-notification>…
            // Stop hook blocking error…; only scan lines when that wrapper is
            // present so a pasted log in an ordinary prompt never matches.
            let candidate = if trimmed.starts_with("PUPPET ") {
                trimmed
            } else if (prompt.contains("<task-notification>") || prompt.contains("Stop hook"))
                && let Some(line) = prompt
                    .lines()
                    .find(|line| line.trim_start().starts_with("PUPPET "))
            {
                line.trim_start()
            } else {
                return None;
            };
            let rest = candidate.strip_prefix("PUPPET ")?;
            parse_puppet_prompt_seq_after_prefix(rest, code)
                .map(|seq| NotifyStatus::Started { seq })
        }
        "notification" => {
            // Only report `waiting` while a driven prompt is in flight
            // (`started_seq > seq`). Once the target records `--seq n` after
            // replying, Claude's normal idle notification is not a blocker.
            if state.started_seq <= state.seq {
                return None;
            }
            let raw = input.get("message")?.as_str()?;
            let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.is_empty() {
                return None;
            }
            let message: String = collapsed.chars().take(200).collect();
            Some(NotifyStatus::Waiting {
                seq: state.started_seq,
                message,
            })
        }
        _ => None,
    }
}

fn notify_dedupe_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.notify", token(session)))
}

fn notify_lock_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.notify.lock", token(session)))
}

/// Try to take the per-session notification lock without blocking the CLI.
/// The caller holds the returned file until after the send completes.
pub fn try_lock_notify(parent: &Path, session: &str) -> Option<std::fs::File> {
    let path = notify_lock_path(parent, session);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok()?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Whether `(seq, message)` was already sent for the current prompt number.
/// Callers hold [`try_lock_notify`].
pub fn waiting_already_sent(parent: &Path, session: &str, seq: u64, message: &str) -> bool {
    let hash = kudo_files::sha256_hex(message.as_bytes());
    std::fs::read_to_string(notify_dedupe_path(parent, session))
        .ok()
        .is_some_and(|text| {
            let mut lines = text.lines();
            lines.next() == Some(&format!("seq={seq}")[..]) && lines.any(|line| line == hash)
        })
}

/// Record a successfully sent `(seq, message)` after the send returns `Ok`.
/// Keeps every hash sent for `seq` (resetting when the prompt number changes)
/// and publishes atomically. Callers hold [`try_lock_notify`].
pub fn record_waiting_sent(parent: &Path, session: &str, seq: u64, message: &str) {
    let hash = kudo_files::sha256_hex(message.as_bytes());
    let path = notify_dedupe_path(parent, session);
    let mut hashes: Vec<String> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&path) {
        let mut lines = text.lines();
        if lines.next() == Some(&format!("seq={seq}")[..]) {
            hashes.extend(lines.map(str::to_owned));
        }
    }
    if !hashes.iter().any(|old| old == &hash) {
        hashes.push(hash);
    }
    let mut text = format!("seq={seq}\n");
    for hash in hashes {
        text.push_str(&hash);
        text.push('\n');
    }
    let tmp = path.with_extension(format!(
        "notify.{}.tmp",
        kudo_agent::new_lease_id().unwrap_or_default()
    ));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

/// The session id: the argument, then `KUDO_SESSION_ID`, then the by-CLI
/// mapping.
pub fn resolve_session(
    arg: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    parent: &Path,
) -> Option<String> {
    resolve_with_parent(arg, env, parent).map(|(session, _)| session)
}

/// The session id and the store it actually uses. The by-CLI mapping carries
/// the shim's store, so a hook whose own environment points elsewhere still
/// finds the state and mailbox the session really has.
pub fn resolve_with_parent(
    arg: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    default_parent: &Path,
) -> Option<(String, PathBuf)> {
    resolve_with_parent_at(&cli_dir(), arg, env, default_parent)
}

/// [`resolve_with_parent`] against an explicit mapping directory.
pub fn resolve_with_parent_at(
    cli_dir: &Path,
    arg: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    default_parent: &Path,
) -> Option<(String, PathBuf)> {
    if let Some(arg) = arg.map(str::trim).filter(|arg| !arg.is_empty()) {
        return Some((arg.to_owned(), default_parent.to_path_buf()));
    }
    if let Some(id) = env(crate::SESSION_ID_ENV)
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
    {
        return Some((id, default_parent.to_path_buf()));
    }
    crate::process::ancestors(RESOLVE_DEPTH)
        .into_iter()
        .find_map(|(pid, start)| {
            let record = read_cli_record(cli_dir, pid, &start)?;
            let store = record
                .store
                .filter(|store| store.is_dir())
                .unwrap_or_else(|| default_parent.to_path_buf());
            Some((record.session, store))
        })
}

fn pairing_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.pairing", token(session)))
}

/// Holds off the normal mail waiter while a synchronous spawn waits for OK.
pub struct PairingGuard {
    _file: std::fs::File,
}

fn pairing_active(parent: &Path, session: &str) -> bool {
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(pairing_path(parent, session))
    else {
        return false;
    };
    file.try_lock().is_err()
}

pub fn pair_mailbox(parent: &Path, session: &str) -> std::io::Result<PairingGuard> {
    let path = pairing_path(parent, session);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()?;
    Ok(PairingGuard { _file: file })
}

/// Which mail a waiter accepts. Pure target and pure drive sessions keep the
/// unfiltered default (every message wakes them); a both-role session waits
/// for its authenticated upstream controller by default so lower-peer replies
/// and unrelated mail stay queued, while `Lower` selects the recorded drive
/// peers instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitFilter {
    Default,
    Lower,
}

/// Decide whether a message should wake the waiter for `state`.
// implements: ad197bc686f4deca0361095a249be7bbe8e67daa7ec0329ee330ee4e399dd754@ad197bc686f4deca0361095a249be7bbe8e67daa7ec0329ee330ee4e399dd754
pub fn accepts_wake(state: &State, message: &SessionMessage, filter: WaitFilter) -> bool {
    let Some(role) = state.role else {
        return false;
    };
    if role.is_both() {
        match filter {
            WaitFilter::Default => {
                // Authenticated upstream controller only: the envelope sender
                // id must equal the controller recorded from HELLO/pairing.
                // A valid HELLO (with any body) from that controller passes so
                // the pairing/reconnect path is preserved; a body claiming
                // `FROM <controller>` from another envelope sender never does.
                state
                    .controller
                    .as_deref()
                    .is_some_and(|controller| message.from.id == controller)
            }
            WaitFilter::Lower => state.peers.iter().any(|peer| peer.id == message.from.id),
        }
    } else if filter == WaitFilter::Lower {
        role.is_drive() && state.peers.iter().any(|peer| peer.id == message.from.id)
    } else {
        // Pure target or pure drive keep waking on any mail.
        true
    }
}

/// Wait for mail on `session`, if it is in puppet mode. `None` waits forever.
pub async fn wait(parent: &Path, session: &str, window: Option<Duration>) -> std::io::Result<Wait> {
    wait_with_filter(parent, session, window, WaitFilter::Default).await
}

/// [`wait`] with an explicit mail filter.
pub async fn wait_with_filter(
    parent: &Path,
    session: &str,
    window: Option<Duration>,
    filter: WaitFilter,
) -> std::io::Result<Wait> {
    let Some(state) = load(parent, session) else {
        return Ok(Wait::Disabled);
    };
    let generation = generation_path(parent, session);
    if let Some(dir) = generation.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mine = kudo_agent::new_lease_id().map_err(std::io::Error::other)?;
    std::fs::write(&generation, &mine)?;
    let mailbox = SessionMailbox::new(parent, session);
    let deadline = match window {
        Some(window) => Some(Instant::now().checked_add(window).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the wait window is too long",
            )
        })?),
        None => None,
    };
    loop {
        let current = std::fs::read_to_string(&generation).unwrap_or_default();
        if current.trim() != mine || pairing_active(parent, session) {
            return Ok(Wait::Superseded);
        }
        // Bounded predicate take under the mailbox lock: unmatched mail never
        // leaves its file, keeps its position/order/seen marker, and cannot be
        // reordered by a drain-and-put-back cycle.
        let mut messages =
            mailbox.take_where(1, |message| accepts_wake(&state, message, filter))?;
        if !messages.is_empty() {
            // Mail can land between the check above and the take: a waiter
            // that lost the race must hand it back, not swallow it.
            if std::fs::read_to_string(&generation)
                .unwrap_or_default()
                .trim()
                != mine
                || pairing_active(parent, session)
            {
                mailbox.put_back(&messages)?;
                return Ok(Wait::Superseded);
            }
            // One prompt per wake: the rest stay pending for the next stop.
            if messages.len() > 1 {
                mailbox.put_back(&messages[1..])?;
                messages.truncate(1);
            }
            return Ok(Wait::Woke(messages));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(Wait::TimedOut);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Render mail as the wake message: sender and reply address, one block each.
pub fn render(messages: &[SessionMessage]) -> String {
    kudo_agent::render_messages(messages)
}

/// The command every wake hook runs.
pub const WAKE_COMMAND: &str = "kudo-shim wait-message";
/// How long the Stop hook may wait (24 h).
pub const WAKE_TIMEOUT: u64 = 86_400;
/// The prefix for target status hooks.
pub const NOTIFY_COMMAND: &str = "kudo-shim puppet notify";
/// How long a status hook may run (bounded by a 3 s hub budget inside).
pub const NOTIFY_TIMEOUT: u64 = 10;

/// The four Claude Code hook events puppet mode manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PuppetHook {
    Wake,
    Started,
    Waiting,
    PostToolUse,
}

impl PuppetHook {
    const ALL: [Self; 4] = [Self::Wake, Self::Started, Self::Waiting, Self::PostToolUse];

    fn event(self) -> &'static str {
        match self {
            Self::Wake => "Stop",
            Self::Started => "UserPromptSubmit",
            Self::Waiting => "Notification",
            Self::PostToolUse => "PostToolUse",
        }
    }

    fn matches(self, hook: &Value) -> bool {
        let Some(command) = hook_command(hook) else {
            return false;
        };
        let mut words = command.split_whitespace();
        let Some(program) = words.next() else {
            return false;
        };
        if program.rsplit('/').next().unwrap_or(program) != "kudo-shim" {
            return false;
        }
        match self {
            Self::Wake => words.next() == Some("wait-message"),
            Self::Started | Self::Waiting | Self::PostToolUse => {
                let wanted = match self {
                    Self::Started => "user-prompt-submit",
                    Self::Waiting => "notification",
                    Self::PostToolUse => "post-tool-use",
                    Self::Wake => unreachable!(),
                };
                words.next() == Some("puppet")
                    && words.next() == Some("notify")
                    && words.next() == Some(wanted)
            }
        }
    }

    fn definition(self, session: Option<&str>) -> Value {
        let suffix = match session {
            Some(session) => format!(" --session {session}"),
            None => String::new(),
        };
        match self {
            Self::Wake => json!({
                "type": "command",
                "command": format!("{WAKE_COMMAND}{suffix}"),
                "timeout": WAKE_TIMEOUT,
                "asyncRewake": true,
            }),
            Self::Started | Self::Waiting | Self::PostToolUse => {
                let event = match self {
                    Self::Started => "user-prompt-submit",
                    Self::Waiting => "notification",
                    Self::PostToolUse => "post-tool-use",
                    Self::Wake => unreachable!(),
                };
                json!({
                    "type": "command",
                    "command": format!("{NOTIFY_COMMAND} {event}{suffix}"),
                    "timeout": NOTIFY_TIMEOUT,
                })
            }
        }
    }
}

/// Whether a session id can ride in a shell command unharmed: letters,
/// digits, `-` and `_` only. A hook command is a shell command line, so
/// anything else (spaces, quotes, `;`, `$`, newlines) is refused rather than
/// quoted.
pub fn hook_safe_session(session: &str) -> bool {
    !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What installing or removing the wake hook changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookChange {
    Added,
    Updated,
    Unchanged,
    Removed(usize),
}

/// Install or update the Stop, UserPromptSubmit, and Notification puppet hooks
/// in `settings`, preserving every unrelated hook.
// implements: ae010e2cfab75fb7628f64debd517a7b9de15aef07ffc9cc95baeee0b691bf65@69f91e9de2ab367ff593ad1256d7eff1fdb86a13028f570b453ee51801d2726c
pub fn install_puppet_hooks(settings: &Path, session: Option<&str>) -> std::io::Result<HookChange> {
    let _lock = lock_settings(settings)?;
    let mut value = read_settings(settings)?;
    let change = merge_puppet_hooks(&mut value, session)?;
    if change != HookChange::Unchanged {
        write_settings(settings, &value)?;
    }
    Ok(change)
}

/// Remove all three puppet hooks from `settings`, preserving everything else.
pub fn remove_puppet_hooks(settings: &Path) -> std::io::Result<HookChange> {
    let _lock = lock_settings(settings)?;
    let mut value = read_settings(settings)?;
    let removed = drop_puppet_hooks(&mut value)?;
    if removed > 0 {
        write_settings(settings, &value)?;
    }
    Ok(HookChange::Removed(removed))
}

fn read_settings(path: &Path) -> std::io::Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => {
            let value: Value = serde_json::from_str(&text).map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?;
            if !value.is_object() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{}: the settings root is not a JSON object", path.display()),
                ));
            }
            Ok(value)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error),
    }
}

/// Serialize writers of one settings file: it is edited read-modify-write.
fn lock_settings(path: &Path) -> std::io::Result<std::fs::File> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings");
    let lock = dir.join(format!(".{name}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    file.lock()?;
    Ok(file)
}

fn write_settings(path: &Path, value: &Value) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut text = serde_json::to_string_pretty(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    text.push('\n');
    let tmp = path.with_extension(format!("{}.tmp", kudo_agent::new_lease_id()?));
    let mode = std::fs::metadata(path)
        .map(|metadata| metadata.permissions().mode())
        .unwrap_or(0o600);
    // From the first byte, the file is at least owner-only and as private as
    // the file it replaces.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(mode | 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(tmp, path)
}

fn as_object<'a>(value: &'a mut Value, what: &str) -> std::io::Result<&'a mut Map<String, Value>> {
    value.as_object_mut().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{what} is not a JSON object"),
        )
    })
}

fn hook_command(hook: &Value) -> Option<&str> {
    hook.get("command").and_then(Value::as_str)
}

fn merge_puppet_hooks(root: &mut Value, session: Option<&str>) -> std::io::Result<HookChange> {
    let root = as_object(root, "the settings file")?;
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    let hooks = as_object(hooks, "hooks")?;
    let mut added = false;
    let mut updated = false;

    for kind in PuppetHook::ALL {
        let event_name = kind.event();
        let list = hooks.entry(event_name).or_insert_with(|| json!([]));
        let Some(list) = list.as_array_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("hooks.{event_name} is not a JSON array"),
            ));
        };
        let wanted = kind.definition(session);
        let mut seen = false;
        for group in list.iter_mut() {
            let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            inner.retain_mut(|hook| {
                if !kind.matches(hook) {
                    return true;
                }
                if !seen {
                    seen = true;
                    if *hook != wanted {
                        *hook = wanted.clone();
                        updated = true;
                    }
                    true
                } else {
                    updated = true;
                    false
                }
            });
        }
        if !seen {
            list.push(json!({ "hooks": [wanted] }));
            added = true;
        }
    }
    if added {
        Ok(HookChange::Added)
    } else if updated {
        Ok(HookChange::Updated)
    } else {
        Ok(HookChange::Unchanged)
    }
}

fn drop_puppet_hooks(root: &mut Value) -> std::io::Result<usize> {
    let Ok(root) = as_object(root, "the settings file") else {
        return Ok(0);
    };
    let Some(hooks) = root.get_mut("hooks") else {
        return Ok(0);
    };
    let hooks = as_object(hooks, "hooks")?;
    let mut removed = 0;
    for kind in PuppetHook::ALL {
        let event_name = kind.event();
        let Some(list) = hooks.get_mut(event_name) else {
            continue;
        };
        let Some(list) = list.as_array_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("hooks.{event_name} is not a JSON array"),
            ));
        };
        for group in list.iter_mut() {
            let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = inner.len();
            inner.retain(|hook| !kind.matches(hook));
            removed += before - inner.len();
        }
        list.retain(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .is_none_or(|inner| !inner.is_empty())
        });
        if list.is_empty() {
            hooks.remove(event_name);
        }
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(removed)
}

/// Maximum zellij session name length (keeps socket paths under Unix limits).
pub const ZELLIJ_NAME_MAX: usize = 60;

fn sanitize_zellij_part(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn short_id_part(id: &str) -> String {
    let bare = id.rsplit_once("::").map_or(id, |(_, rest)| rest);
    sanitize_zellij_part(bare).chars().take(8).collect()
}

/// Compute the target zellij session name when a target puppet pairs with
/// `controller`. Returns `None` when not inside a `puppet.*` zellij session,
/// when `KUDO_PUPPET_LABEL` is unset, or when the environment or durable name
/// file already records the computed name.
// implements: 78596d9e4dec7d76906140f5a45ffd022835690833c4b2453b78a7a561f8f208@78596d9e4dec7d76906140f5a45ffd022835690833c4b2453b78a7a561f8f208
pub fn zellij_session_name(
    controller: &str,
    self_id: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    env("ZELLIJ").filter(|v| !v.is_empty())?;
    let current = env("ZELLIJ_SESSION_NAME")?;
    if !current.starts_with("puppet.") {
        return None;
    }
    let label = env("KUDO_PUPPET_LABEL").filter(|v| !v.is_empty())?;
    let label = sanitize_zellij_part(&label);
    let driver8 = short_id_part(controller);
    let self8 = short_id_part(self_id);
    if driver8.is_empty() || self8.is_empty() {
        return None;
    }
    let dir = env("KUDO_PUPPET_DIR")
        .filter(|v| !v.is_empty())
        .map(|v| sanitize_zellij_part(&v));
    let mut name = match dir {
        Some(dir) => format!("puppet.{driver8}.{self8}.{label}.{dir}"),
        None => format!("puppet.{driver8}.{self8}.{label}"),
    };
    if name.len() > ZELLIJ_NAME_MAX {
        name.truncate(ZELLIJ_NAME_MAX);
    }
    if name == current {
        return None;
    }
    if env("KUDO_PUPPET_NAME_FILE")
        .filter(|path| !path.is_empty())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|recorded| recorded == name)
    {
        return None;
    }
    Some(name)
}

/// Env var set by `kudo-node` when spawning a puppet so `puppet state --controller`
/// can atomically record the authenticated controller id for node-side GC.
// implements: b8d444e65d9c4437c5daf25d3fb0af669c87423744a4cea6aea416371964d56a@3871035e6bae0f0ba1cb08e0245397211f8695ed6c9a1ad555546d82a3533416
pub const CONTROLLER_FILE_ENV: &str = "KUDO_PUPPET_CONTROLLER_FILE";

/// Best-effort atomic write of the authenticated controller id to
/// `KUDO_PUPPET_CONTROLLER_FILE` when set. Never fails the caller; logs one
/// line to stderr on error.
pub fn write_controller_file_best_effort(controller: &str) {
    let Ok(path) = std::env::var(CONTROLLER_FILE_ENV) else {
        return;
    };
    if path.is_empty() {
        return;
    }
    if let Err(error) = write_file_atomic(Path::new(&path), controller) {
        eprintln!("kudo-shim puppet state: failed to update {CONTROLLER_FILE_ENV} {path}: {error}");
    }
}

/// Best-effort rename of the enclosing `puppet.*` zellij session when a target
/// records its controller. Never fails the caller; logs one line to stderr on
/// error. A child still running after five seconds is killed and reaped. On
/// success, if `KUDO_PUPPET_NAME_FILE` is set, atomically writes the new session
/// name there so the wrapper's cleanup trap can delete it by name.
// implements: cf29a23e5ca2cb0b35adb84a7ff9b03e74e920cf0d3d983c504b92f754fff219@cf29a23e5ca2cb0b35adb84a7ff9b03e74e920cf0d3d983c504b92f754fff219
pub fn rename_zellij_session_best_effort(controller: &str, self_id: &str) {
    const TIMEOUT: Duration = Duration::from_secs(5);
    const POLL: Duration = Duration::from_millis(20);

    let Some(name) = zellij_session_name(controller, self_id, |k| std::env::var(k).ok()) else {
        return;
    };
    let mut child = match std::process::Command::new("zellij")
        .args(["action", "rename-session", &name])
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("kudo-shim puppet state: zellij rename-session failed: {error}");
            return;
        }
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= TIMEOUT => {
                if let Err(error) = child.kill() {
                    let _ = child.try_wait();
                    eprintln!(
                        "kudo-shim puppet state: zellij rename-session timed out; kill failed: {error}"
                    );
                    return;
                }
                let _ = child.wait();
                eprintln!(
                    "kudo-shim puppet state: zellij rename-session timed out after 5s; killed"
                );
                return;
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("kudo-shim puppet state: zellij rename-session failed: {error}");
                return;
            }
        }
    };
    if status.success() {
        if let Ok(path) = std::env::var("KUDO_PUPPET_NAME_FILE")
            && !path.is_empty()
            && let Err(error) = write_file_atomic(Path::new(&path), &name)
        {
            eprintln!(
                "kudo-shim puppet state: failed to update KUDO_PUPPET_NAME_FILE {path}: {error}"
            );
        }
    } else {
        eprintln!("kudo-shim puppet state: zellij rename-session exited with {status}");
    }
}

fn write_file_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("puppet-file");
    let nonce = kudo_agent::new_lease_id()?;
    let tmp = dir.join(format!(".{file_name}.{nonce}.tmp"));
    std::fs::write(&tmp, content)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Path to the per-session `.progress` JSON file next to `.state` and `.notify`.
// implements: 129e270bb39c4f994aa18f54a34fe77a32cb311616b479a848818ec2e500f55c@3dcd3a0c2bdc99eb292af231ad1747826661f3d4d3122a61f2c0c5b0e3e55686
pub fn progress_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.progress", token(session)))
}

/// Path to the driver's cached `puppet line` output.
pub fn line_cache_path(parent: &Path, session: &str) -> PathBuf {
    state_dir(parent).join(format!("{}.line-cache", token(session)))
}

/// Load a session's `.progress` record if present and valid.
pub fn load_progress(parent: &Path, session: &str) -> Option<ProgressRecord> {
    let text = std::fs::read_to_string(progress_path(parent, session)).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_progress(parent: &Path, session: &str, record: &ProgressRecord) {
    if let Ok(json) = serde_json::to_string_pretty(record) {
        let _ = write_file_atomic(&progress_path(parent, session), &json);
    }
}

/// Initialize/reset `.progress` when a target prompt starts (`UserPromptSubmit`).
pub fn start_progress(parent: &Path, session: &str, seq: u64, now: u64) {
    let record = ProgressRecord {
        version: PROGRESS_VERSION,
        session: session.to_owned(),
        seq,
        in_flight: true,
        started_at: now,
        last_tool_at: None,
        last_tool: None,
        last_target: None,
        diff_hash: None,
        diff_changed_at: now,
        calls: Vec::new(),
    };
    save_progress(parent, session, &record);
}

/// Mark `.progress` idle when a target completes its prompt (`puppet state --seq`).
pub fn mark_progress_idle(parent: &Path, session: &str) {
    let Some(mut record) = load_progress(parent, session) else {
        return;
    };
    if record.in_flight {
        record.in_flight = false;
        save_progress(parent, session, &record);
    }
}

/// Compute a 16-hex hash of `git diff --stat` + untracked file count in `cwd`.
/// Returns `None` outside a git worktree or if git fails.
pub fn compute_git_diff_hash(cwd: &Path) -> Option<String> {
    let diff = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["diff", "--stat"])
        .output()
        .ok()?;
    if !diff.status.success() {
        return None;
    }
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["status", "--porcelain"])
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let untracked = String::from_utf8_lossy(&status.stdout)
        .lines()
        .filter(|line| line.starts_with("?? "))
        .count();
    let mut payload = diff.stdout;
    payload.extend_from_slice(format!("\0untracked={untracked}\n").as_bytes());
    Some(short_sha256_hex(&payload))
}

/// Record one `PostToolUse` hook event locally to `<session token>.progress`.
///
/// Accepts both Claude Code / Codex snake_case (`tool_name`, `tool_input`, `cwd`)
/// and agy protojson camelCase (`hookEventName`, `toolCall.{name,args}`, `cwd`,
/// `workspacePaths`). When `hookEventName` is present, never falls back to
/// process `current_dir()` (agy runs hooks with cwd = dir of `hooks.json`).
///
/// Only runs when the state has target capability and a prompt is in flight
/// (`state.started_seq > state.seq`). Never dials the hub or sends mail.
pub fn record_post_tool_use(parent: &Path, session: &str, state: &State, input: &Value, now: u64) {
    if !state.role.is_some_and(Role::is_target) || state.started_seq <= state.target_seq_value() {
        return;
    }
    let tool_name = input.get("tool_name").and_then(Value::as_str).or_else(|| {
        input
            .get("toolCall")
            .and_then(|tc| tc.get("name"))
            .and_then(Value::as_str)
    });
    let Some(tool_name) = tool_name else {
        return;
    };
    let tool_input = input
        .get("tool_input")
        .or_else(|| input.get("toolCall").and_then(|tc| tc.get("args")))
        .unwrap_or(&Value::Null);

    let is_agy = input.get("hookEventName").is_some();
    let cwd = if is_agy {
        // agy sets process cwd to hooks.json's dir; use workspacePaths or stdin cwd only.
        input
            .get("workspacePaths")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                input
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map(PathBuf::from)
    } else {
        input
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
    };

    let mut record = load_progress(parent, session)
        .filter(|rec| rec.seq == state.started_seq)
        .unwrap_or_else(|| ProgressRecord {
            version: PROGRESS_VERSION,
            session: session.to_owned(),
            seq: state.started_seq,
            in_flight: true,
            started_at: now,
            last_tool_at: None,
            last_tool: None,
            last_target: None,
            diff_hash: None,
            diff_changed_at: now,
            calls: Vec::new(),
        });

    if is_mutating_tool(tool_name)
        && let Some(dir) = cwd.as_deref()
        && let Some(new_hash) = compute_git_diff_hash(dir)
        && record.diff_hash.as_deref() != Some(new_hash.as_str())
    {
        record.diff_hash = Some(new_hash);
        record.diff_changed_at = now;
    }

    let fp = fingerprint_call(tool_name, tool_input);
    record.calls.push(CallSample {
        ts: now,
        fingerprint: fp,
        diff_hash: record.diff_hash.clone(),
    });
    if record.calls.len() > PROGRESS_RING_CAP {
        let excess = record.calls.len() - PROGRESS_RING_CAP;
        record.calls.drain(0..excess);
    }

    record.in_flight = true;
    record.last_tool_at = Some(now);
    record.last_tool = Some(tool_name.to_owned());
    record.last_target = extract_target(tool_name, tool_input);

    save_progress(parent, session, &record);
}

/// Read the cached `puppet line` output if younger than `ttl_secs`.
pub fn read_line_cache(parent: &Path, session: &str, now: u64, ttl_secs: u64) -> Option<String> {
    if ttl_secs == 0 {
        return None;
    }
    let text = std::fs::read_to_string(line_cache_path(parent, session)).ok()?;
    let (ts_line, body) = text.split_once('\n')?;
    let ts: u64 = ts_line.trim().parse().ok()?;
    if now.saturating_sub(ts) < ttl_secs {
        Some(body.to_owned())
    } else {
        None
    }
}

/// Atomically write the cached `puppet line` output.
pub fn write_line_cache(parent: &Path, session: &str, now: u64, line: &str) {
    let payload = format!("{now}\n{line}");
    let _ = write_file_atomic(&line_cache_path(parent, session), &payload);
}

fn parse_puppet_prompt_seq_after_prefix(after_puppet: &str, code: &str) -> Option<u64> {
    let rest = after_puppet.strip_prefix(code)?;
    let rest = rest.trim_start().strip_prefix('#')?;
    let digits: usize = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits == 0 || !rest[digits..].starts_with(':') {
        return None;
    }
    match rest[..digits].parse::<u64>() {
        Ok(seq) if seq > 0 => Some(seq),
        _ => None,
    }
}

/// Record prompt-in-flight (`started_seq` + initial `.progress`) when
/// `kudo-shim wait-message` delivers an authenticated `PUPPET <code> #<n>:`
/// prompt to a target session. Idempotent per `seq`, so Claude Code's
/// `UserPromptSubmit` hook will not double-count or reset `started_at`.
pub fn record_delivered_prompt(
    parent: &Path,
    session: &str,
    messages: &[SessionMessage],
    now: u64,
) {
    let Some(mut state) = load(parent, session) else {
        return;
    };
    if !state.role.is_some_and(Role::is_target) {
        return;
    }
    let code = state.status_code().map(str::to_owned);
    let (Some(controller), Some(code)) = (state.controller.as_deref(), code) else {
        return;
    };
    for msg in messages {
        if msg.from.id != controller {
            continue;
        }
        let Some(after_puppet) = msg.body.trim_start().strip_prefix("PUPPET ") else {
            continue;
        };
        let Some(seq) = parse_puppet_prompt_seq_after_prefix(after_puppet, &code) else {
            continue;
        };
        if seq > state.started_seq {
            state.started_seq = seq;
            let _ = save(parent, session, &state);
            start_progress(parent, session, seq, now);
        }
    }
}

/// Fallback session resolver for hooks (like agy's) whose workspace is reported
/// in stdin JSON (`workspacePaths` / `cwd`): scans `<puppet state dir>/*.state`
/// for a unique target-capable session whose recorded `session_info.workspace`
/// matches one of `workspaces`. Returns `None` if zero or multiple match.
pub fn resolve_target_by_workspace(parent: &Path, workspaces: &[String]) -> Option<String> {
    let canonical_wanted: Vec<PathBuf> = workspaces
        .iter()
        .filter(|w| !w.trim().is_empty())
        .map(|w| std::fs::canonicalize(w).unwrap_or_else(|_| PathBuf::from(w)))
        .collect();
    if canonical_wanted.is_empty() {
        return None;
    }
    let dir = state_dir(parent);
    let entries = std::fs::read_dir(dir).ok()?;
    let mut matched: Option<String> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("state") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(state) = load(parent, stem) else {
            continue;
        };
        if !state.role.is_some_and(Role::is_target) {
            continue;
        }
        let (_, _, Some(info)) = load_hub_hint(parent, stem) else {
            continue;
        };
        if info.workspace.is_empty() {
            continue;
        }
        let info_ws = std::fs::canonicalize(&info.workspace)
            .unwrap_or_else(|_| PathBuf::from(&info.workspace));
        if canonical_wanted.iter().any(|w| w == &info_ws) {
            if matched.is_some() {
                // Ambiguous: multiple target puppets in the same workspace.
                return None;
            }
            matched = Some(info.id);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;

    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn zellij_name_strips_peer_prefixes_sanitizes_and_caps_at_60() {
        let name = zellij_session_name(
            "hub::5da9edfc-fc26-46fb-8108-415d2bad62dc",
            "edger::f9ffe14ea69538d482c32a5d05d87727",
            env_from(&[
                ("ZELLIJ", "0"),
                ("ZELLIJ_SESSION_NAME", "puppet.claude-deepseek.kudo.1a2b"),
                ("KUDO_PUPPET_LABEL", "claude/deepseek.v4"),
                ("KUDO_PUPPET_DIR", "my repo.1"),
            ]),
        );
        assert_eq!(
            name.as_deref(),
            Some("puppet.5da9edfc.f9ffe14e.claude-deepseek-v4.my-repo-1")
        );

        let long_name = zellij_session_name(
            "5da9edfc-1111",
            "f9ffe14e-2222",
            env_from(&[
                ("ZELLIJ", "0"),
                ("ZELLIJ_SESSION_NAME", "puppet.initial"),
                ("KUDO_PUPPET_LABEL", "very-long-harness-variant-name"),
                ("KUDO_PUPPET_DIR", "very-long-workspace-directory-name"),
            ]),
        )
        .expect("should produce a capped name");
        assert_eq!(long_name.len(), ZELLIJ_NAME_MAX);
        assert!(long_name.starts_with("puppet.5da9edfc.f9ffe14e."));
    }

    #[test]
    fn zellij_name_skips_when_env_missing_non_puppet_or_unchanged() {
        assert_eq!(
            zellij_session_name(
                "driver1234",
                "self1234",
                env_from(&[
                    ("ZELLIJ_SESSION_NAME", "puppet.x"),
                    ("KUDO_PUPPET_LABEL", "claude"),
                ]),
            ),
            None
        );
        assert_eq!(
            zellij_session_name(
                "driver1234",
                "self1234",
                env_from(&[
                    ("ZELLIJ", "0"),
                    ("ZELLIJ_SESSION_NAME", "main"),
                    ("KUDO_PUPPET_LABEL", "claude"),
                ]),
            ),
            None
        );
        assert_eq!(
            zellij_session_name(
                "driver1234",
                "self1234",
                env_from(&[("ZELLIJ", "0"), ("ZELLIJ_SESSION_NAME", "puppet.x")]),
            ),
            None
        );
        assert_eq!(
            zellij_session_name(
                "driver1234",
                "self1234",
                env_from(&[
                    ("ZELLIJ", "0"),
                    (
                        "ZELLIJ_SESSION_NAME",
                        "puppet.driver12.self1234.claude.kudo"
                    ),
                    ("KUDO_PUPPET_LABEL", "claude"),
                    ("KUDO_PUPPET_DIR", "kudo"),
                ]),
            ),
            None
        );
    }

    #[test]
    fn both_role_state_keeps_target_and_drive_fields_separate() {
        let dir = std::env::temp_dir().join(format!(
            "kudo-puppet-both-{}",
            kudo_agent::new_lease_id().unwrap()
        ));
        let mut state = enable(&dir, "both-1", Role::Drive, None).unwrap();
        state.record_peer("lower", Some("111111".into()), Some(4));
        let mut state = state.with_target_added(Some("222222".into()));
        assert_eq!(state.role, Some(Role::Both));
        assert_eq!(state.status_code(), Some("222222"));
        assert_eq!(state.peers.len(), 1);
        assert_eq!(state.peers[0].code.as_deref(), Some("111111"));
        assert_eq!(state.peers[0].seq, 4);
        state.set_target_seq(3);
        state.started_seq = 3;
        save(&dir, "both-1", &state).unwrap();
        let loaded = load(&dir, "both-1").unwrap();
        assert_eq!(loaded.role, Some(Role::Both));
        assert_eq!(loaded.target_code.as_deref(), Some("222222"));
        assert_eq!(loaded.code.as_deref(), Some("111111"));
        assert_eq!(loaded.target_seq, 3);
        assert_eq!(loaded.seq, 4);
        assert_eq!(loaded.started_seq, 3);
        assert_eq!(loaded.peers[0].seq, 4);

        // Dropping target keeps drive and the peer; dropping drive keeps target.
        let drive_only = loaded.clone();
        assert_eq!(drive_only.role.unwrap().without_target(), Some(Role::Drive));
        let target_only = loaded.clone();
        assert_eq!(
            target_only.role.unwrap().without_drive(),
            Some(Role::Target)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepts_wake_filters_both_role_and_keeps_legacy_roles_unfiltered() {
        let make = |from: &str, body: &str| SessionMessage {
            id: format!("m-{from}-{body}"),
            from: hub_protocol::SessionInfo {
                id: from.into(),
                node: "n".into(),
                harness: "h".into(),
                workspace: "/w".into(),
                context: None,
            },
            body: body.into(),
        };
        let mut both = State {
            role: Some(Role::Both),
            controller: Some("hub::ctrl".into()),
            target_code: Some("222222".into()),
            ..State::default()
        };
        both.record_peer("lower", Some("111111".into()), Some(0));
        assert!(accepts_wake(
            &both,
            &make("hub::ctrl", "PUPPET 222222 #1: go"),
            WaitFilter::Default
        ));
        assert!(accepts_wake(
            &both,
            &make("hub::ctrl", "PUPPET HELLO 222222 FROM hub::ctrl"),
            WaitFilter::Default
        ));
        assert!(!accepts_wake(
            &both,
            &make("hub::spoof", "PUPPET HELLO 222222 FROM hub::ctrl"),
            WaitFilter::Default
        ));
        assert!(!accepts_wake(
            &both,
            &make("lower", "PUPPET REPLY #1: hi"),
            WaitFilter::Default
        ));
        assert!(accepts_wake(
            &both,
            &make("lower", "PUPPET REPLY #1: hi"),
            WaitFilter::Lower
        ));
        assert!(
            accepts_wake(
                &both,
                &make("hub::ctrl", "PUPPET 222222 #2: go"),
                WaitFilter::Lower
            ) == false
        );

        // Pure target/drive keep the unfiltered default.
        let target = State {
            role: Some(Role::Target),
            ..State::default()
        };
        assert!(accepts_wake(
            &target,
            &make("anyone", "hello"),
            WaitFilter::Default
        ));
        let drive = State {
            role: Some(Role::Drive),
            ..State::default()
        };
        assert!(accepts_wake(
            &drive,
            &make("anyone", "hello"),
            WaitFilter::Default
        ));
        assert!(!accepts_wake(
            &drive,
            &make("anyone", "hello"),
            WaitFilter::Lower
        ));
    }

    #[test]
    fn peer_worktree_and_branch_persist_across_save_and_seq_updates() {
        let dir = std::env::temp_dir().join(format!(
            "kudo-puppet-wt-state-{}",
            kudo_agent::new_lease_id().unwrap()
        ));
        let mut state = enable(&dir, "driver-1", Role::Drive, None).unwrap();
        state.record_peer("target-a", Some("123456".into()), Some(0));
        state.set_peer_spawn("target-a", Some("job-1".into()), Some("yolo".into()));
        state.set_peer_worktree(
            "target-a",
            Some("/home/yj/agents/_wt/kudo-claude-abcdef12".into()),
            Some("puppet/abcdef12".into()),
        );
        save(&dir, "driver-1", &state).unwrap();

        let mut loaded = load(&dir, "driver-1").unwrap();
        loaded.record_peer("target-a", None, Some(3));
        save(&dir, "driver-1", &loaded).unwrap();

        let reloaded = load(&dir, "driver-1").unwrap();
        assert_eq!(reloaded.peers.len(), 1);
        let peer = &reloaded.peers[0];
        assert_eq!(peer.seq, 3);
        assert_eq!(peer.job.as_deref(), Some("job-1"));
        assert_eq!(peer.node.as_deref(), Some("yolo"));
        assert_eq!(
            peer.worktree.as_deref(),
            Some("/home/yj/agents/_wt/kudo-claude-abcdef12")
        );
        assert_eq!(peer.branch.as_deref(), Some("puppet/abcdef12"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
