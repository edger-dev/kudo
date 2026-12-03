//! Puppet mode: a session that can be driven from another session.
//!
//! A target and a controller each hold a small state file keyed by session id;
//! a Stop hook running `kudo-shim wait-message` blocks on the session's
//! mailbox and exits 2 with the mail, which wakes an idle Claude Code session.
//!
//! implements: 062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008@062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008
//! implements: f2aab41ad185ec4028247ea20707874608ad4a0f59d050eeded1957b3a608df0@f2aab41ad185ec4028247ea20707874608ad4a0f59d050eeded1957b3a608df0

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hub_protocol::SessionMessage;
use kudo_worker::SessionMailbox;

/// Where puppet state and generations live under the mailbox parent.
const STATE_DIR: &str = "puppet";
/// Where the shim records which session belongs to which CLI process.
const BY_CLI_DIR: &str = "by-cli";
/// How often the waiter looks at the mailbox.
const POLL: Duration = Duration::from_millis(250);
/// How far up the process tree the shim writes its session to.
const REMEMBER_DEPTH: usize = 3;
/// How far up the hook reads it. One more than the writer, so an exec'd
/// wrapper and a shell-spawned hook still meet.
const RESOLVE_DEPTH: usize = 4;

/// What a session is in puppet mode for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Publishes a code and runs a controller's prompts.
    Target,
    /// Forwards prompts to a target and shows its replies.
    Drive,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Drive => "drive",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "target" => Some(Self::Target),
            "drive" => Some(Self::Drive),
            _ => None,
        }
    }
}

/// The state one session keeps while in puppet mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub role: Option<Role>,
    /// The target's six-digit code; none for a controller.
    pub code: Option<String>,
    /// The controller a target accepted, if any.
    pub controller: Option<String>,
    /// The target a controller drives, if any.
    pub target: Option<String>,
    /// The last prompt number a target ran.
    pub seq: u64,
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
            _ => {}
        }
    }
    Some(state)
}

/// Replace the session's state.
pub fn save(parent: &Path, session: &str, state: &State) -> std::io::Result<()> {
    let path = state_path(parent, session);
    let dir = path.parent().unwrap_or(parent);
    std::fs::create_dir_all(dir)?;
    let text = format!(
        "role={}\ncode={}\ncontroller={}\ntarget={}\nseq={}\n",
        state.role.map_or("", Role::as_str),
        state.code.as_deref().unwrap_or(""),
        state.controller.as_deref().unwrap_or(""),
        state.target.as_deref().unwrap_or(""),
        state.seq
    );
    let tmp = dir.join(format!(".{}.tmp", token(session)));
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
    let state = State {
        role: Some(role),
        code: match role {
            Role::Target => Some(code.unwrap_or_else(new_code)),
            Role::Drive => None,
        },
        controller: None,
        target: None,
        seq: 0,
    };
    save(parent, session, &state)?;
    let _ = std::fs::remove_file(generation_path(parent, session));
    Ok(state)
}

/// Leave puppet mode.
pub fn disable(parent: &Path, session: &str) {
    let _ = std::fs::remove_file(state_path(parent, session));
    let _ = std::fs::remove_file(generation_path(parent, session));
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

/// Parse `/proc/<pid>/stat` after the command name: (parent pid, start time).
fn proc_stat(pid: u32) -> Option<(u32, String)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = text.get(text.rfind(')')? + 1..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Field 3 is the state, so the parent is the second number here and the
    // start time (overall field 22) is the twentieth.
    Some((fields.get(1)?.parse().ok()?, (fields.get(19)?).to_string()))
}

/// The session's ancestors as (pid, start time), nearest first.
fn ancestors(depth: usize) -> Vec<(u32, String)> {
    let mut chain = Vec::new();
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 && chain.len() < depth {
        let Some((parent, start)) = proc_stat(pid) else {
            break;
        };
        chain.push((pid, start));
        pid = parent;
    }
    chain
}

fn by_cli_path(parent: &Path, pid: u32, start: &str) -> PathBuf {
    parent.join(BY_CLI_DIR).join(format!("{pid}-{start}"))
}

/// Record `session` against this process's ancestors, so a hook spawned by the
/// same CLI can find the mailbox without `KUDO_SESSION_ID`.
pub fn remember_session(parent: &Path, session: &str) {
    for (pid, start) in ancestors(REMEMBER_DEPTH) {
        let path = by_cli_path(parent, pid, &start);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, session);
    }
}

/// The session id: the argument, then `KUDO_SESSION_ID`, then the by-CLI
/// mapping.
pub fn resolve_session(
    arg: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    parent: &Path,
) -> Option<String> {
    if let Some(arg) = arg.map(str::trim).filter(|arg| !arg.is_empty()) {
        return Some(arg.to_owned());
    }
    if let Some(id) = env(crate::SESSION_ID_ENV)
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
    {
        return Some(id);
    }
    ancestors(RESOLVE_DEPTH)
        .into_iter()
        .find_map(|(pid, start)| {
            std::fs::read_to_string(by_cli_path(parent, pid, &start))
                .ok()
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty())
        })
}

/// Wait for mail on `session`, if it is in puppet mode. `None` waits forever.
pub async fn wait(parent: &Path, session: &str, window: Option<Duration>) -> std::io::Result<Wait> {
    if load(parent, session).is_none() {
        return Ok(Wait::Disabled);
    }
    let generation = generation_path(parent, session);
    if let Some(dir) = generation.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mine = kudo_worker::new_lease_id().map_err(std::io::Error::other)?;
    std::fs::write(&generation, &mine)?;
    let mailbox = SessionMailbox::new(parent, session);
    let deadline = window.map(|window| Instant::now() + window);
    loop {
        let current = std::fs::read_to_string(&generation).unwrap_or_default();
        if current.trim() != mine {
            return Ok(Wait::Superseded);
        }
        let messages = mailbox.take()?;
        if !messages.is_empty() {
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
    kudo_worker::render_messages(messages)
}
