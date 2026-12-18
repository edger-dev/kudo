//! The shim's local commands: create and drive a context. A thin face over the context engine — every answer is the
//! engine's.

use std::path::{Path, PathBuf};

use kudo_context::{ContextId, ContextStore, Repo, TraceEvent};

const USAGE: &str = "usage: kudo-shim context new [--worktree] <title>\n       \
                     kudo-shim context enqueue <context> [--due <when>] [--after <item>]… <ask>\n       \
                     kudo-shim context check <context> <what> --pass <condition> [--window <window>] [--due <when>]\n       \
                     kudo-shim context wake-node <context> <node>\n       \
                     kudo-shim context show <context>\n       \
                     kudo-shim context list\n       \
                     kudo-shim context trace <context>\n       \
                     kudo-shim context why <context> [head-version]\n       \
                     kudo-shim context repo add <context> <name> [path] [--node <node>]";

/// Where the context store lives: `KUDO_CONTEXT_STORE`, else
/// `$XDG_STATE_HOME/kudo/contexts`, else `~/.local/state/kudo/contexts`.
pub fn default_store_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var(kudo_agent::env::STORE_ENV) {
        return Some(PathBuf::from(dir));
    }
    let state = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| Path::new(&h).join(".local/state"))
        })?;
    Some(state.join("kudo/contexts"))
}

/// A due time as typed: `+<n>m`, `+<n>h`, `+<n>d` from now, or an RFC 3339
/// time.
// implements: 716432a845eb22babf957938aaa9a9c0f3cd3bea3ebee24c89a5147a795e7e2b@80a3c962223cc4b37ffceccfdfb83cb9d143fd3e956d4cbe19c7ec3e93774ffd
pub fn parse_when(when: &str, now: i64) -> Result<i64, String> {
    let bad = || format!("{when:?} is not a time: write +30m, +2h, +1d, or an RFC 3339 time");
    if let Some(rel) = when.strip_prefix('+') {
        let Some((cut, _)) = rel.char_indices().last() else {
            return Err(bad());
        };
        let (n, unit) = rel.split_at(cut);
        let n: i64 = n.parse().map_err(|_| bad())?;
        if n <= 0 {
            return Err(bad());
        }
        let secs = match unit {
            "m" => 60,
            "h" => 3600,
            "d" => 86_400,
            _ => return Err(bad()),
        };
        return n
            .checked_mul(secs)
            .and_then(|d| now.checked_add(d))
            .ok_or_else(bad);
    }
    when.parse::<jiff::Timestamp>()
        .map(|t| t.as_second())
        .map_err(|_| bad())
}

/// Run `kudo-shim context <args…>` against the store in `store_dir`; the text
/// to print, or an error.
pub fn context(store_dir: &Path, args: &[String], now: i64) -> Result<String, String> {
    context_with(
        store_dir,
        mirror_from_env().as_deref(),
        crate::hub_addr_from_env().as_deref(),
        args,
        now,
    )
}

/// [`context`], with the mirror and the hub (for its events) given rather
/// than read from the environment.
pub fn context_with(
    store_dir: &Path,
    mirror: Option<&str>,
    hub: Option<&str>,
    args: &[String],
    now: i64,
) -> Result<String, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["new", "--worktree", title @ ..] if !title.is_empty() => {
            let title = title.join(" ");
            let store = open_or_init_with(store_dir, mirror)?;
            let head = format!(
                "# {title}\nstate:       active — new\nwhere:       nothing done yet\n\
                 next_action: choose the first item · who: agent\n"
            );
            let id = store
                .create_context_with_options(
                    &title,
                    &head,
                    kudo_context::ContextOptions { worktree: true },
                    now,
                )
                .map_err(|e| e.to_string())?;
            Ok(format!("{}\n", id.0))
        }
        ["new", title @ ..] if !title.is_empty() => {
            let title = title.join(" ");
            let store = open_or_init_with(store_dir, mirror)?;
            let head = format!(
                "# {title}\nstate:       active — new\nwhere:       nothing done yet\n\
                 next_action: choose the first item · who: agent\n"
            );
            let id = store
                .create_context(&title, &head, now)
                .map_err(|e| e.to_string())?;
            Ok(format!("{}\n", id.0))
        }
        ["check", ctx, what, flags @ ..] => {
            let mut check = kudo_context::Check {
                what: (*what).to_owned(),
                ..Default::default()
            };
            let mut due = None;
            let mut rest = flags;
            while let [flag, value, tail @ ..] = rest {
                match *flag {
                    "--pass" => check.pass = (*value).to_owned(),
                    "--window" => check.window = (*value).to_owned(),
                    "--due" => due = Some(parse_when(value, now)?),
                    _ => return Err(USAGE.to_owned()),
                }
                rest = tail;
            }
            if !rest.is_empty() {
                return Err(USAGE.to_owned());
            }
            if check.window.is_empty() {
                check.window = "now".to_owned();
            }
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let item = store
                .enqueue_check(&ctx, &check, due, now)
                .map_err(|e| e.to_string())?;
            Ok(format!("{}\n", item.0))
        }
        ["wake-node", ctx, node] => {
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            store
                .declare_wake_node(&ctx, node, now)
                .map_err(|e| e.to_string())?;
            Ok(format!("{} wakes on {node}\n", ctx.0))
        }
        ["enqueue", ctx, rest @ ..] => {
            if let Some(flag) = rest
                .last()
                .filter(|word| matches!(**word, "--due" | "--after"))
            {
                return Err(format!("{flag} needs a value"));
            }
            let mut due = None;
            let mut after = Vec::new();
            let mut rest = rest;
            while let [flag, value, tail @ ..] = rest {
                match *flag {
                    "--due" => due = Some(parse_when(value, now)?),
                    "--after" => after.push(kudo_context::ItemId((*value).to_owned())),
                    _ => break,
                }
                rest = tail;
            }
            if rest.is_empty() || rest.join(" ").trim().is_empty() {
                return Err("an empty ask: say what to do".to_owned());
            }
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let item = store
                .enqueue_with_dependencies(&ctx, &rest.join(" "), due, &after, now)
                .map_err(|e| e.to_string())?;
            // No lease made it: the event goes under `enqueue`.
            if let Some(hub) = hub {
                let _ = crate::events::publish(
                    hub,
                    crate::events::topic(&ctx.0, "enqueue", "enqueued"),
                    format!("enqueued {}", item.0).into_bytes(),
                );
            }
            Ok(format!("enqueued {}\n", item.0))
        }
        ["show", ctx] => {
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let head = store.head(&ctx).map_err(|e| e.to_string())?;
            let ready = store.ready_count(&ctx, now).map_err(|e| e.to_string())?;
            let waiting = store.waiting_count(&ctx, now).map_err(|e| e.to_string())?;
            let submitted = store.submitted_count(&ctx).map_err(|e| e.to_string())?;
            let log = store.log(&ctx).map_err(|e| e.to_string())?;
            let inbox = store.inbox(&ctx).map_err(|e| e.to_string())?;
            let mut out = format!(
                "{}
-- {ready} ready, {waiting} waiting, {submitted} submitted, {} in the inbox
",
                head.body.trim_end(),
                inbox.len()
            );
            let later = store.not_yet_due(&ctx, now).map_err(|e| e.to_string())?;
            if let Some(next) = later.first() {
                let at = next
                    .due
                    .and_then(|d| jiff::Timestamp::from_second(d).ok())
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                out.push_str(&format!("{} not yet due (next at {at})\n", later.len()));
            }
            if let Some(node) = store.wake_node(&ctx).map_err(|e| e.to_string())? {
                out.push_str(&format!("wakes on {node}\n"));
            }
            for repo in store.repos(&ctx).map_err(|e| e.to_string())? {
                out.push_str(&format!(
                    "repo {} @ {}: {}\n",
                    repo.name,
                    repo.node,
                    repo.path.display()
                ));
            }
            for (n, entry) in log.iter().enumerate() {
                out.push_str(&format!("\n[{}] {}\n", n + 1, entry.trim_end()));
            }
            for entry in &inbox {
                out.push_str(&format!("\ninbox: {} ({})\n", entry.line, entry.lease));
            }
            Ok(out)
        }
        ["repo", "add", ctx, name, rest @ ..] => {
            let (node, path) = match rest {
                [] => (node_name(), None),
                [path] => (node_name(), Some(*path)),
                ["--node", node] => ((*node).to_owned(), None),
                [path, "--node", node] => ((*node).to_owned(), Some(*path)),
                _ => return Err(USAGE.to_owned()),
            };
            let path = match path {
                Some(p) => PathBuf::from(p),
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let repo = Repo {
                name: (*name).to_owned(),
                node,
                path,
            };
            store
                .declare_repo(&ctx, &repo, now)
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "declared repo {} @ {}: {}\n",
                repo.name,
                repo.node,
                repo.path.display()
            ))
        }
        ["trace", ctx] => {
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let mut out = String::new();
            for t in store.trace(&ctx).map_err(|e| e.to_string())? {
                let short = |id: &str| id.get(..SHORT_ID).unwrap_or(id).to_owned();
                let what = match &t.event {
                    TraceEvent::LeaseStart | TraceEvent::Wait => t.event.name().to_owned(),
                    TraceEvent::Handoff(c) => format!("handoff {}", short(&c.0)),
                    TraceEvent::Pull(c) => format!("pull {}", short(&c.0)),
                    TraceEvent::Refused(c) => format!("refused {}", short(&c.0)),
                    TraceEvent::Release(c) => format!("release {}", short(&c.0)),
                    TraceEvent::Submit { claim, submission } => {
                        format!("submit {} -> {}", short(&claim.0), short(&submission.0))
                    }
                    TraceEvent::LeaseEnd(why) => format!("lease-end {why}"),
                    TraceEvent::JobStart { .. }
                    | TraceEvent::JobEnd { .. }
                    | TraceEvent::ToolCall { .. } => t.event.to_line(),
                };
                let lease = t.lease.get(..8).unwrap_or(&t.lease);
                out.push_str(&format!("{}  {lease} #{}  {what}\n", t.at, t.seq));
            }
            if out.is_empty() {
                out.push_str("no trace yet\n");
            }
            Ok(out)
        }
        ["why", ctx, version @ ..] if version.len() <= 1 => {
            let store = open_store(store_dir, mirror, true)?;
            let ctx = named(&store, ctx)?;
            let version = match version.first() {
                Some(v) => (*v).to_owned(),
                None => store.head(&ctx).map_err(|e| e.to_string())?.version,
            };
            Ok(
                match store
                    .provenance(&ctx, &version)
                    .map_err(|e| e.to_string())?
                {
                    None => format!("head {version}: the first head, no submission wrote it\n"),
                    Some(p) => format!(
                        "head {version}\n  written by submission {}\n  for claim {} (attempt {})\n  \
                         answering item: {}\n  held by lease {}  (kudo-shim context trace shows it)\n",
                        p.submission.0,
                        p.claim.0,
                        p.attempt,
                        p.item.ask.lines().next().unwrap_or_default(),
                        p.lease
                    ),
                },
            )
        }
        ["list"] => {
            if mirror.is_none() && !store_dir.join(".kinora").is_dir() {
                return Ok(NO_CONTEXTS.to_owned());
            }
            let store = open_store(store_dir, mirror, true)?;
            let all = store.contexts().map_err(|e| e.to_string())?;
            if all.is_empty() {
                return Ok(NO_CONTEXTS.to_owned());
            }
            let mut out = String::new();
            for c in &all {
                let ready = store.ready_count(&c.id, now).map_err(|e| e.to_string())?;
                let submitted = store.submitted_count(&c.id).map_err(|e| e.to_string())?;
                let short = c.id.0.get(..SHORT_ID).unwrap_or(&c.id.0);
                out.push_str(&format!(
                    "{short}  {}  ({ready} ready, {submitted} submitted, created {})\n",
                    c.title, c.created
                ));
            }
            Ok(out)
        }
        _ => Err(USAGE.to_owned()),
    }
}

const NO_CONTEXTS: &str = "no contexts yet: kudo-shim context new <title>\n";

/// How much of a context id `list` shows; any unique prefix is accepted back.
const SHORT_ID: usize = 12;

/// The context a full id or a unique prefix names.
fn named(store: &ContextStore, id_or_prefix: &str) -> Result<ContextId, String> {
    store
        .resolve_context(id_or_prefix)
        .map_err(|e| e.to_string())
}

/// Open the store in `dir`, mirrored to `mirror` (a URL) when given. With a
/// mirror, a store this machine has never held is created and filled from it.
// implements: fc473f56b1b8bdbae4a31e54e7281c4aeed3c08bd03804b256ca37e1937fe66f@61632ce8ff602a5a85acd48cc9208e1ca388d7a696ce46d8459e27b85426538e
pub fn open_store(dir: &Path, mirror: Option<&str>, create: bool) -> Result<ContextStore, String> {
    if !create && !dir.join(".kinora").is_dir() {
        return Err(format!("no context store at {}", dir.display()));
    }
    let Some(url) = mirror else {
        return ContextStore::open(dir).map_err(|e| e.to_string());
    };
    let mirror = kudo_context::Mirror::from_url(url).map_err(|e| e.to_string())?;
    Ok(init_if_missing(dir)?.with_mirror(mirror))
}

/// The mirror this machine is configured with: `KUDO_CONTEXT_MIRROR`.
pub fn mirror_from_env() -> Option<String> {
    std::env::var(kudo_agent::env::MIRROR_ENV)
        .ok()
        .filter(|url| !url.trim().is_empty())
}

/// Open the store in `dir` with this machine's mirror, if it has one.
pub fn open_configured(dir: &Path) -> Result<ContextStore, String> {
    open_store(dir, mirror_from_env().as_deref(), true)
}

fn open_or_init_with(dir: &Path, mirror: Option<&str>) -> Result<ContextStore, String> {
    match mirror {
        Some(url) => open_store(dir, Some(url), true),
        None => init_if_missing(dir),
    }
}

fn init_if_missing(dir: &Path) -> Result<ContextStore, String> {
    if dir.join(".kinora").is_dir() {
        return ContextStore::open(dir).map_err(|e| e.to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    ContextStore::init(dir).map_err(|e| e.to_string())
}

/// The mirror settings to hand on by name, from these variables.
// implements: 43ae98dc4242c77f160692e13068cc9de5ac7399bd89999ddb9380d25aaea0ed@43ae98dc4242c77f160692e13068cc9de5ac7399bd89999ddb9380d25aaea0ed
pub fn mirror_settings_from(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    // Only what is not secret: keys reach the session by inheritance (the
    // agent CLI hands its environment to MCP servers), never on a command line
    // anyone on the machine can read.
    vars.into_iter()
        .filter(|(k, _)| {
            k == kudo_agent::env::MIRROR_ENV
                || k == kudo_agent::env::MIRROR_PROXY_ENV
                || k == "AWS_ENDPOINT"
                || k == "AWS_REGION"
        })
        .collect()
}

/// This machine's node name: `KUDO_NODE` (the node sets it for its sessions),
/// else the name the node itself goes by — `NODE_ID`, else the hostname — so a
/// shim and its node never disagree on which node is this one.
pub fn node_name() -> String {
    node_name_from(
        |name| std::env::var(name).ok(),
        |path| std::fs::read_to_string(path).ok(),
    )
}

/// [`node_name`] over a given environment and file system.
pub fn node_name_from(
    var: impl Fn(&str) -> Option<String>,
    read: impl Fn(&str) -> Option<String>,
) -> String {
    match var("KUDO_NODE").map(|n| n.trim().to_owned()) {
        Some(node) if !node.is_empty() => node,
        _ => kudo_agent::env::node_name_from(var, read),
    }
}
