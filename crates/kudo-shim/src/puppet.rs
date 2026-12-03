//! Puppet mode: a session that can be driven from another session.
//!
//! A target and a controller each hold a small state file keyed by session id;
//! a Stop hook running `kudo-shim wait-message` blocks on the session's
//! mailbox and exits 2 with the mail, which wakes an idle Claude Code session;
//! run as a background command, its completion wakes an idle agy session.
//!
//! implements: 062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008@062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008
//! implements: f2aab41ad185ec4028247ea20707874608ad4a0f59d050eeded1957b3a608df0@eff3164ee0b1fb0893f49d1e39d6db3c3d4ae7a2ad8c73955ba3188d4f7dc930

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hub_protocol::SessionMessage;
use kudo_worker::SessionMailbox;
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
    /// A fresh random token per pairing. Message ids carry it, so re-entering
    /// with the same code does not collide with ids the mailbox has seen.
    pub nonce: Option<String>,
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
            Some(("nonce", value)) if !value.is_empty() => state.nonce = Some(value.to_owned()),
            _ => {}
        }
    }
    // A file with no role is not puppet mode; do not wait on it.
    state.role?;
    Some(state)
}

/// A value as one state-file line: no newlines, no carriage returns.
fn one_line(value: &str) -> String {
    value
        .chars()
        .map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c })
        .collect()
}

/// Replace the session's state.
pub fn save(parent: &Path, session: &str, state: &State) -> std::io::Result<()> {
    let path = state_path(parent, session);
    let dir = path.parent().unwrap_or(parent);
    std::fs::create_dir_all(dir)?;
    let text = format!(
        "role={}\ncode={}\ncontroller={}\ntarget={}\nseq={}\nnonce={}\n",
        state.role.map_or("", Role::as_str),
        one_line(state.code.as_deref().unwrap_or("")),
        one_line(state.controller.as_deref().unwrap_or("")),
        one_line(state.target.as_deref().unwrap_or("")),
        state.seq,
        one_line(state.nonce.as_deref().unwrap_or(""))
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
            // A controller keeps the code it was given, for QUIT and status.
            Role::Drive => code,
        },
        controller: None,
        target: None,
        seq: 0,
        nonce: kudo_worker::new_lease_id().ok(),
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
    remember_session_at(&cli_dir(), parent, session);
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
        if current.trim() != mine {
            return Ok(Wait::Superseded);
        }
        let mut messages = mailbox.take()?;
        if !messages.is_empty() {
            // Mail can land between the check above and the take: a waiter
            // that lost the race must hand it back, not swallow it.
            if std::fs::read_to_string(&generation)
                .unwrap_or_default()
                .trim()
                != mine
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
    kudo_worker::render_messages(messages)
}

/// The command every wake hook runs.
pub const WAKE_COMMAND: &str = "kudo-shim wait-message";
/// How long the Stop hook may wait (24 h).
pub const WAKE_TIMEOUT: u64 = 86_400;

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

/// Install or update the `wait-message` Stop hook in `settings`, preserving
/// everything else. `command` is the full command line the hook runs.
// implements: ae010e2cfab75fb7628f64debd517a7b9de15aef07ffc9cc95baeee0b691bf65@69f91e9de2ab367ff593ad1256d7eff1fdb86a13028f570b453ee51801d2726c
pub fn install_wake_hook(settings: &Path, command: &str) -> std::io::Result<HookChange> {
    let _lock = lock_settings(settings)?;
    let mut value = read_settings(settings)?;
    let change = merge_wake_hook(&mut value, command)?;
    if change != HookChange::Unchanged {
        write_settings(settings, &value)?;
    }
    Ok(change)
}

/// Remove every wake hook from `settings`, preserving everything else.
pub fn remove_wake_hook(settings: &Path) -> std::io::Result<HookChange> {
    let _lock = lock_settings(settings)?;
    let mut value = read_settings(settings)?;
    let removed = drop_wake_hooks(&mut value)?;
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
    let tmp = path.with_extension(format!("{}.tmp", kudo_worker::new_lease_id()?));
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

/// Whether a hook actually runs the waiter: `kudo-shim wait-message` as the
/// program and first argument. A command that merely mentions the phrase (an
/// echo, a comment, another program's argument) is a different hook.
fn is_wake_hook(hook: &Value) -> bool {
    let Some(command) = hook_command(hook) else {
        return false;
    };
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    name == "kudo-shim" && words.next() == Some("wait-message")
}

fn wake_hook(command: &str) -> Value {
    json!({
        "type": "command",
        "command": command,
        "timeout": WAKE_TIMEOUT,
        "asyncRewake": true,
    })
}

fn merge_wake_hook(root: &mut Value, command: &str) -> std::io::Result<HookChange> {
    let root = as_object(root, "the settings file")?;
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    let hooks = as_object(hooks, "hooks")?;
    let stop = hooks.entry("Stop").or_insert_with(|| json!([]));
    let Some(stop) = stop.as_array_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "hooks.Stop is not a JSON array",
        ));
    };

    let wanted = wake_hook(command);
    let mut seen = false;
    let mut changed = false;
    for group in stop.iter_mut() {
        let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        inner.retain_mut(|hook| {
            if !is_wake_hook(hook) {
                return true;
            }
            if !seen {
                seen = true;
                if *hook != wanted {
                    *hook = wanted.clone();
                    changed = true;
                }
                true
            } else {
                // One wake hook per settings file: drop duplicates.
                changed = true;
                false
            }
        });
    }
    if seen {
        return Ok(if changed {
            HookChange::Updated
        } else {
            HookChange::Unchanged
        });
    }
    stop.push(json!({ "hooks": [wake_hook(command)] }));
    Ok(HookChange::Added)
}

fn drop_wake_hooks(root: &mut Value) -> std::io::Result<usize> {
    let Ok(root) = as_object(root, "the settings file") else {
        return Ok(0);
    };
    let Some(hooks) = root.get_mut("hooks") else {
        return Ok(0);
    };
    let hooks = as_object(hooks, "hooks")?;
    let Some(stop) = hooks.get_mut("Stop") else {
        return Ok(0);
    };
    let Some(stop) = stop.as_array_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "hooks.Stop is not a JSON array",
        ));
    };
    let mut removed = 0;
    for group in stop.iter_mut() {
        let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        let before = inner.len();
        inner.retain(|hook| !is_wake_hook(hook));
        removed += before - inner.len();
    }
    stop.retain(|group| {
        group
            .get("hooks")
            .and_then(Value::as_array)
            .is_none_or(|inner| !inner.is_empty())
    });
    if stop.is_empty() {
        hooks.remove("Stop");
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(removed)
}
