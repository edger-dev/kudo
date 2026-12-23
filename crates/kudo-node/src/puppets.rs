//! Choice recipes: node-owned recipes whose harness variant and working
//! directory are chosen from fixed lists in `<MOCO_DIR>/puppets.styx`.
//!
//! Re-read on every list/start so editing the file needs no daemon restart or
//! flake switch. Every start expands to a concrete `(argv, cwd)` and goes
//! through the normal governed `JobRegistry::start` gate (never vouched):
//! exact-argv rules apply to the expanded argv, while `cwd` choices add no
//! rules.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hub_protocol::{Connector as ConnectorDescriptor, ConnectorKind, NodeError};
use kudo_agent::puppet_progress::{ProgressRecord, ProgressReply, ProgressRequest, session_token};
use moco_job::lens::HumanView;
use moco_job::{JobRegistry, JobRequest, Scope};
use node::connector::Connector;
use serde::{Deserialize, Serialize};

use crate::puppet_gc::{CONTROLLER_FILE_ENV, GcConfig, GcStatusReply, PuppetGc};
use crate::worktree::WorktreeManager;

/// The connector id a node offers choice recipes under.
pub const PUPPETS_CONNECTOR: &str = "puppets-0";

/// The Styx file inside `<MOCO_DIR>` declaring choice recipes.
pub const PUPPETS_FILE: &str = "puppets.styx";

/// One choice recipe parsed from `puppets.styx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRecipe {
    pub name: String,
    pub about: String,
    pub human_view: HumanView,
    pub variants: BTreeMap<String, Vec<String>>,
    pub cwds: Vec<String>,
}

/// Wire summary of one choice recipe, for `recipes`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRecipeSummary {
    pub name: String,
    pub about: String,
    pub human_view: String,
    pub variants: BTreeMap<String, Vec<String>>,
    pub cwds: Vec<String>,
}

/// Wire reply for `puppets-0` `list`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct ChoiceRecipesReply {
    pub recipes: Vec<ChoiceRecipeSummary>,
}

/// Wire request for `puppets-0` `start`.
// implements: 94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e@94a4b7f8a22776ff21d2f4bae775a83953e57f8f0576c8b1ba75d629d48b333e
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct StartChoiceRequest {
    pub name: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub caller_cwd: String,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub pooled: bool,
}

/// Wire reply for `puppets-0` `start`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct StartChoiceReply {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl ChoiceRecipe {
    fn summary(&self) -> ChoiceRecipeSummary {
        ChoiceRecipeSummary {
            name: self.name.clone(),
            about: self.about.clone(),
            human_view: match self.human_view {
                HumanView::Terminal => "terminal".to_owned(),
                HumanView::Logs => "logs".to_owned(),
            },
            variants: self.variants.clone(),
            cwds: self.cwds.clone(),
        }
    }

    /// Validate `(variant, cwd)` against the declared choices and return the
    /// expanded `(argv, cwd)`. Never accepts free text.
    pub fn expand(
        &self,
        variant: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<(Vec<String>, PathBuf), String> {
        let allowed_variants: Vec<&str> = self.variants.keys().map(String::as_str).collect();
        let chosen_variant = match variant.filter(|v| !v.is_empty()) {
            Some(v) => v,
            None => {
                return Err(format!(
                    "recipe '{}' requires a variant; allowed: {}",
                    self.name,
                    allowed_variants.join(", ")
                ));
            }
        };
        let Some(argv) = self.variants.get(chosen_variant) else {
            return Err(format!(
                "recipe '{}': unknown variant {:?}; allowed: {}",
                self.name,
                chosen_variant,
                allowed_variants.join(", ")
            ));
        };

        let chosen_cwd = match cwd.filter(|c| !c.is_empty()) {
            Some(c) => c,
            None => {
                return Err(format!(
                    "recipe '{}' requires a cwd; allowed: {}",
                    self.name,
                    self.cwds.join(", ")
                ));
            }
        };
        if !self.cwds.iter().any(|allowed| allowed == chosen_cwd) {
            return Err(format!(
                "recipe '{}': cwd {:?} is not in its allowed list: {}",
                self.name,
                chosen_cwd,
                self.cwds.join(", ")
            ));
        }

        Ok((argv.clone(), PathBuf::from(chosen_cwd)))
    }
}

/// Load `<dir>/puppets.styx`. A missing file is empty; a broken file is an error.
pub fn load_file(dir: &Path) -> Result<Vec<ChoiceRecipe>, String> {
    let path = dir.join(PUPPETS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    parse_styx(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parse the `puppets.styx` config file.
///
/// This is a **deliberate Styx subset**, not a full `facet-styx` parser:
/// `kudo-node` sits on `hub`'s `facet` 0.50 line while `moco-job` and `kinora`
/// carry older `facet` majors (see `Cargo.toml` and RFC-0006), so pulling
/// `facet-styx` directly into `kudo-node` would introduce another facet
/// version boundary for a single small config file.
///
/// Supported syntax:
/// - `//` line comments, optional commas, bare tokens, and `"..."` strings
///   with `\"`, `\\`, `\n`, `\t` escapes
/// - Top-level `recipes ( { name …, about …, human_view @Terminal|@Logs,
///   variants { <key> (argv…) }, cwds (path…) } )`
///
/// Explicitly **not** supported:
/// - Arbitrary nested objects/lists outside `recipes` / `variants` / `cwds`
/// - Styx `@tag(...)` payloads (only bare `@Terminal` / `@Logs` enum tags)
/// - Raw strings, heredocs, multiline strings, or unicode/hex escapes
/// - `=` key-value separators or block comments
pub fn parse_styx(input: &str) -> Result<Vec<ChoiceRecipe>, String> {
    let tokens = tokenize(input)?;
    let mut parser = Parser::new(&tokens);
    let mut recipes = Vec::new();
    let mut seen_names = BTreeSet::new();

    while !parser.at_end() {
        let key = parser.expect_atom("top-level key")?;
        if key != "recipes" {
            return Err(format!(
                "unexpected top-level key {key:?}; expected `recipes`"
            ));
        }
        parser.expect(Token::LParen, "`(` after `recipes`")?;
        while !parser.eat(Token::RParen) {
            if parser.at_end() {
                return Err("unterminated `recipes (` list".to_owned());
            }
            let entry = parse_recipe(&mut parser)?;
            if !seen_names.insert(entry.name.clone()) {
                return Err(format!("duplicate recipe name {:?}", entry.name));
            }
            recipes.push(entry);
        }
    }
    Ok(recipes)
}

fn parse_recipe(p: &mut Parser<'_>) -> Result<ChoiceRecipe, String> {
    p.expect(Token::LBrace, "`{` starting recipe")?;
    let mut name: Option<String> = None;
    let mut about = String::new();
    let mut human_view = HumanView::Logs;
    let mut variants: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cwds: Vec<String> = Vec::new();

    while !p.eat(Token::RBrace) {
        if p.at_end() {
            return Err("unterminated `{` in recipe".to_owned());
        }
        let field = p.expect_atom("recipe field name")?;
        match field.as_str() {
            "name" => name = Some(p.expect_atom("recipe name")?),
            "about" => about = p.expect_atom("recipe about")?,
            "human_view" => {
                let tag = p.expect_atom("human_view (@Terminal or @Logs)")?;
                human_view = match tag.as_str() {
                    "@Terminal" | "Terminal" | "terminal" => HumanView::Terminal,
                    "@Logs" | "Logs" | "logs" => HumanView::Logs,
                    other => {
                        return Err(format!(
                            "unknown human_view {other:?}; expected `@Terminal` or `@Logs`"
                        ));
                    }
                };
            }
            "variants" => {
                p.expect(Token::LBrace, "`{` after `variants`")?;
                while !p.eat(Token::RBrace) {
                    if p.at_end() {
                        return Err("unterminated `variants {` block".to_owned());
                    }
                    let key = p.expect_atom("variant name")?;
                    let argv = parse_string_list(p, "variant argv")?;
                    if argv.is_empty() {
                        return Err(format!("variant {key:?} has an empty argv"));
                    }
                    if variants.insert(key.clone(), argv).is_some() {
                        return Err(format!("duplicate variant {key:?}"));
                    }
                }
            }
            "cwds" => {
                cwds = parse_string_list(p, "cwds")?;
            }
            other => return Err(format!("unknown recipe field {other:?}")),
        }
    }

    let name = name
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "recipe is missing `name`".to_owned())?;
    if variants.is_empty() {
        return Err(format!("recipe {name:?} must declare at least one variant"));
    }
    if cwds.is_empty() {
        return Err(format!("recipe {name:?} must declare at least one cwd"));
    }

    Ok(ChoiceRecipe {
        name,
        about,
        human_view,
        variants,
        cwds,
    })
}

fn parse_string_list(p: &mut Parser<'_>, what: &str) -> Result<Vec<String>, String> {
    p.expect(Token::LParen, &format!("`(` starting {what}"))?;
    let mut items = Vec::new();
    while !p.eat(Token::RParen) {
        if p.at_end() {
            return Err(format!("unterminated `(` in {what}"));
        }
        items.push(p.expect_atom(what)?);
    }
    Ok(items)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    LBrace,
    RBrace,
    Atom(String),
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b',' {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            b'"' => {
                i += 1;
                let mut out = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = input[i..]
                        .chars()
                        .next()
                        .ok_or("unexpected EOF in string")?;
                    i += ch.len_utf8();
                    if ch == '"' {
                        closed = true;
                        break;
                    }
                    if ch == '\\' {
                        let esc = input[i..]
                            .chars()
                            .next()
                            .ok_or("unterminated escape in string")?;
                        i += esc.len_utf8();
                        match esc {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            'n' => out.push('\n'),
                            't' => out.push('\t'),
                            other => return Err(format!("unknown string escape `\\{other}`")),
                        }
                    } else {
                        out.push(ch);
                    }
                }
                if !closed {
                    return Err("unterminated quoted string".to_owned());
                }
                tokens.push(Token::Atom(out));
            }
            _ => {
                let start = i;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_whitespace()
                        || matches!(c, b'(' | b')' | b'{' | b'}' | b',' | b'"')
                    {
                        break;
                    }
                    i += 1;
                }
                tokens.push(Token::Atom(input[start..i].to_owned()));
            }
        }
    }
    Ok(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn eat(&mut self, expected: Token) -> bool {
        if self.tokens.get(self.pos) == Some(&expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: Token, what: &str) -> Result<(), String> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(format!(
                "expected {what}, got {:?}",
                self.tokens.get(self.pos)
            ))
        }
    }

    fn expect_atom(&mut self, what: &str) -> Result<String, String> {
        match self.tokens.get(self.pos) {
            Some(Token::Atom(s)) => {
                self.pos += 1;
                Ok(s.clone())
            }
            other => Err(format!("expected {what}, got {other:?}")),
        }
    }
}

/// Offers choice recipes (`<MOCO_DIR>/puppets.styx`) over the hub.
pub struct PuppetsConnector {
    id: String,
    registry: Arc<JobRegistry>,
    worktrees: Arc<WorktreeManager>,
    gc: Arc<PuppetGc>,
    puppet_state_dir: PathBuf,
    home_override: Option<PathBuf>,
}

/// Resolve the local puppet state directory where `kudo-shim` writes `.progress` files.
pub fn default_puppet_state_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("KUDO_PUPPET_STATE_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    let store = std::env::var(kudo_agent::env::STORE_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    std::env::var("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|_| std::env::temp_dir())
                        .join(".local/state")
                })
                .join("kudo/sessions")
        });
    store.join("leases").join("puppet")
}

impl PuppetsConnector {
    pub fn new(id: impl Into<String>, registry: Arc<JobRegistry>) -> Self {
        let allowed_root = registry
            .policy()
            .map(|p| p.allowed_root().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));
        let worktrees = Arc::new(WorktreeManager::new(registry.dir(), None, allowed_root));
        let gc = Arc::new(PuppetGc::new(registry.dir(), GcConfig::default()));
        Self {
            id: id.into(),
            registry,
            worktrees,
            gc,
            puppet_state_dir: default_puppet_state_dir(),
            home_override: None,
        }
    }

    pub fn with_worktrees(mut self, worktrees: Arc<WorktreeManager>) -> Self {
        self.worktrees = worktrees;
        self
    }

    pub fn with_gc(mut self, gc: Arc<PuppetGc>) -> Self {
        self.gc = gc;
        self
    }

    pub fn with_puppet_state_dir(mut self, dir: PathBuf) -> Self {
        self.puppet_state_dir = dir;
        self
    }

    #[cfg(test)]
    fn with_home(mut self, home: PathBuf) -> Self {
        self.home_override = Some(home);
        self
    }

    fn home_dir(&self) -> Result<PathBuf, String> {
        self.home_override
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .ok_or_else(|| "cannot resolve HOME for harness trust preflight".to_owned())
    }

    /// Return the launcher readiness record allocated to one tracked job.
    pub fn ready(
        &self,
        req: kudo_agent::puppet_ready::ReadyRequest,
    ) -> Result<kudo_agent::puppet_ready::ReadyReply, String> {
        let controller = self
            .gc
            .tracked()
            .into_iter()
            .find(|entry| entry.job_id == req.job_id)
            .map(|entry| entry.controller_file);
        let ready = match controller {
            Some(path) => kudo_agent::puppet_ready::read(&path)
                .map_err(|error| format!("cannot read ready record for {}: {error}", req.job_id))?,
            None => None,
        };
        Ok(kudo_agent::puppet_ready::ReadyReply { ready })
    }

    /// List choice recipes currently declared in `<MOCO_DIR>/puppets.styx`.
    pub fn list(&self) -> Result<ChoiceRecipesReply, String> {
        let recipes = load_file(&self.registry.dir())?;
        Ok(ChoiceRecipesReply {
            recipes: recipes.iter().map(ChoiceRecipe::summary).collect(),
        })
    }

    /// Validate choices, canonicalize `cwd`, check harness trust preflight, and
    /// start through the normal governed `JobRegistry::start` gate.
    pub fn start(&self, req: StartChoiceRequest) -> Result<StartChoiceReply, String> {
        let recipes = load_file(&self.registry.dir())?;
        let Some(recipe) = recipes.iter().find(|r| r.name == req.name) else {
            let names: Vec<&str> = recipes.iter().map(|r| r.name.as_str()).collect();
            return Err(if names.is_empty() {
                format!(
                    "unknown choice recipe {:?} (no choice recipes declared in {})",
                    req.name,
                    self.registry.dir().join(PUPPETS_FILE).display()
                )
            } else {
                format!(
                    "unknown choice recipe {:?}; declared: {}",
                    req.name,
                    names.join(", ")
                )
            });
        };
        if self
            .registry
            .recipes()
            .is_ok_and(|plain| plain.iter().any(|p| p.name == req.name))
        {
            return Err(format!(
                "recipe '{}' is declared in both {} and {}; remove the duplicate name",
                req.name,
                moco_job::MANIFEST_FILE,
                PUPPETS_FILE
            ));
        }
        let (argv, raw_cwd) = recipe.expand(req.variant.as_deref(), req.cwd.as_deref())?;
        let source_cwd = std::fs::canonicalize(&raw_cwd)
            .map_err(|e| format!("cannot canonicalize cwd {}: {e}", raw_cwd.display()))?;
        if let Some(program) = argv.first() {
            let home = self.home_dir()?;
            check_trust(program, &source_cwd, &home)?;
        }
        let scope = if req.caller_cwd.is_empty() {
            Scope::resolve(&source_cwd)
        } else {
            Scope::resolve(Path::new(&req.caller_cwd))
        };

        let created = if req.worktree {
            let variant = req.variant.as_deref().unwrap_or("puppet");
            Some(self.worktrees.create(&source_cwd, variant)?)
        } else {
            None
        };
        let job_cwd = created
            .as_ref()
            .map(|wt| wt.worktree_path.clone())
            .unwrap_or(source_cwd);
        let controller_file = match self.gc.allocate_controller_file() {
            Ok(path) => path,
            Err(e) => {
                if let Some(wt) = &created {
                    self.worktrees.rollback_unstarted(wt);
                }
                return Err(e);
            }
        };
        // Every choice start goes through the normal governed `registry.start`
        // gate (never vouched). `KUDO_PUPPET_CONTROLLER_FILE` is passed via
        // in-process `with_node_env` (allowlisted on `JobRegistry` by `kudo-node`).
        let job = JobRequest::new(argv, job_cwd)
            .with_human_view(recipe.human_view)
            .with_node_env(vec![(
                CONTROLLER_FILE_ENV.to_owned(),
                controller_file.display().to_string(),
            )])
            .in_scope(scope);
        let id = match self.registry.start(job) {
            Ok(id) => id,
            Err(e) => {
                let _ = std::fs::remove_file(&controller_file);
                if let Some(wt) = &created {
                    self.worktrees.rollback_unstarted(wt);
                }
                return Err(e.to_string());
            }
        };
        let is_denied = matches!(
            self.registry.status_of(&id),
            Some(moco_job::JobStatus::Denied { .. })
        );
        if is_denied {
            let _ = std::fs::remove_file(&controller_file);
        } else {
            let registered = if req.pooled {
                self.gc.register_pooled(id.0.clone(), controller_file)
            } else {
                self.gc.register(id.0.clone(), controller_file)
            };
            if let Err(e) = registered {
                eprintln!("puppet-gc: failed to record job {}: {e}", id.0);
            }
        }
        let (worktree, branch) = match created {
            Some(wt) => {
                let wt_str = wt.worktree_path.display().to_string();
                let br_str = wt.branch.clone();
                if let Err(e) = self.worktrees.register(id.0.clone(), wt) {
                    eprintln!("puppet-worktree: failed to record job {}: {e}", id.0);
                }
                (Some(wt_str), Some(br_str))
            }
            None => (None, None),
        };
        Ok(StartChoiceReply {
            id: id.0,
            worktree,
            branch,
        })
    }

    /// Report-only scan of orphan worktrees under `KUDO_NODE_WORKTREE_ROOT`
    /// plus read-only puppet GC tracking state.
    // implements: 7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97@7035f2f24f01fba1924bcc7c2fca3b8a865904707a24fa2933086196d9547f97
    // implements: 325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf@325bf35d2d3dbb1fe7761a2db6e2fabb9a528d782e3b0277b92a774e2fbecedf
    pub fn orphans(&self) -> Result<crate::worktree::OrphansReply, String> {
        let extra_repos: Vec<PathBuf> = load_file(&self.registry.dir())
            .unwrap_or_default()
            .into_iter()
            .flat_map(|r| r.cwds)
            .map(PathBuf::from)
            .collect();
        let mut reply = self.worktrees.orphans(&self.registry, &extra_repos)?;
        reply.gc = self.gc.tracked();
        Ok(reply)
    }

    /// Read-only view of puppet controller GC state.
    pub fn gc_status(&self) -> GcStatusReply {
        self.gc.status()
    }

    /// Read-only lookup of per-session `.progress` records on this node.
    // implements: f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b@f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b
    pub fn progress(&self, req: ProgressRequest) -> ProgressReply {
        let mut records = BTreeMap::new();
        for session in req.sessions {
            let tok = session_token(&session);
            if tok.is_empty() {
                continue;
            }
            let path = self.puppet_state_dir.join(format!("{tok}.progress"));
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(record) = serde_json::from_str::<ProgressRecord>(&text) {
                records.insert(session, record);
            }
        }
        ProgressReply { records }
    }
}

/// Fail closed before spawning if `program` is a known interactive harness
/// (`claude*` or `codex*`) whose trust store does not trust `canonical_cwd`.
pub fn check_trust(program: &str, canonical_cwd: &Path, home: &Path) -> Result<(), String> {
    let bin = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    let cwd_str = canonical_cwd
        .to_str()
        .ok_or_else(|| format!("cwd {} is not valid UTF-8", canonical_cwd.display()))?;

    if bin == "claude" || bin.starts_with("claude-") {
        let claude_json = home.join(".claude.json");
        let trusted = std::fs::read_to_string(&claude_json)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|v| {
                v.get("projects")?
                    .get(cwd_str)?
                    .get("hasTrustDialogAccepted")?
                    .as_bool()
            })
            .unwrap_or(false);
        if !trusted {
            return Err(format!(
                "cwd {cwd_str} is not trusted by Claude Code ({} hasTrustDialogAccepted != true); \
                 open claude in {cwd_str} once to trust it before spawning a puppet",
                claude_json.display()
            ));
        }
    } else if bin == "codex" || bin.starts_with("codex-") {
        let codex_toml = home.join(".codex").join("config.toml");
        let trusted = std::fs::read_to_string(&codex_toml)
            .ok()
            .is_some_and(|text| codex_config_trusts(&text, cwd_str));
        if !trusted {
            return Err(format!(
                "cwd {cwd_str} is not trusted by Codex ({} needs [projects.\"{cwd_str}\"] with \
                 trust_level = \"trusted\"); trust it before spawning a puppet",
                codex_toml.display()
            ));
        }
    }
    Ok(())
}

/// True if a Codex `config.toml` declares `[projects."<cwd>"]` (or single-quoted)
/// with `trust_level = "trusted"`.
fn codex_config_trusts(toml: &str, cwd: &str) -> bool {
    let target_double = format!("[projects.\"{cwd}\"]");
    let target_single = format!("[projects.'{cwd}']");
    let mut in_section = false;

    for raw_line in toml.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_section = line == target_double || line == target_single;
            continue;
        }
        if in_section
            && let Some((key, val)) = line.split_once('=')
            && key.trim() == "trust_level"
        {
            let v = val.trim();
            if v == "\"trusted\"" || v == "'trusted'" {
                return true;
            }
        }
    }
    false
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

impl Connector for PuppetsConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: self.id.clone(),
            kind: ConnectorKind::Other("choice-recipes".to_owned()),
        }
    }

    fn call(&self, method: &str, payload: &[u8]) -> Result<Vec<u8>, NodeError> {
        match method {
            "list" => {
                let reply = self.list().map_err(NodeError::Rejected)?;
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode recipes reply: {e}")))
            }
            "start" => {
                let req: StartChoiceRequest = serde_json::from_slice(payload)
                    .map_err(|e| NodeError::Rejected(format!("invalid start request: {e}")))?;
                let reply = self.start(req).map_err(NodeError::Rejected)?;
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode start reply: {e}")))
            }
            "orphans" => {
                let reply = self.orphans().map_err(NodeError::Rejected)?;
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode orphans reply: {e}")))
            }
            "gc" => {
                let reply = self.gc_status();
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode gc reply: {e}")))
            }
            "ready" => {
                let req: kudo_agent::puppet_ready::ReadyRequest = serde_json::from_slice(payload)
                    .map_err(|e| NodeError::Rejected(format!("invalid ready request: {e}")))?;
                let reply = self.ready(req).map_err(NodeError::Rejected)?;
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode ready reply: {e}")))
            }
            "progress" => {
                let req: ProgressRequest = serde_json::from_slice(payload)
                    .map_err(|e| NodeError::Rejected(format!("invalid progress request: {e}")))?;
                let reply = self.progress(req);
                serde_json::to_vec(&reply)
                    .map_err(|e| NodeError::Rejected(format!("cannot encode progress reply: {e}")))
            }
            other => Err(NodeError::Rejected(format!(
                "unknown choice-recipes method {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;
    use moco_job::{JobStatus, NodePolicy, RuleSet, SeedConfig};

    const SAMPLE: &str = r#"
// Puppet choice recipes
recipes (
  {
    name puppet
    about "spawn a yolo puppet session"
    human_view @Terminal
    variants {
      deepseek (claude-deepseek --dangerously-skip-permissions /kudo-puppet-enter)
      kimi (claude-kimi --dangerously-skip-permissions /kudo-puppet-enter)
      codex (codex --dangerously-bypass-approvals-and-sandbox "$kudo-puppet-enter")
    }
    cwds (
      "/tmp"
      "/var/tmp"
    )
  }
)
"#;

    #[test]
    fn parses_choice_recipes_styx() {
        let parsed = parse_styx(SAMPLE).unwrap();
        assert_eq!(parsed.len(), 1);
        let r = &parsed[0];
        assert_eq!(r.name, "puppet");
        assert_eq!(r.about, "spawn a yolo puppet session");
        assert_eq!(r.human_view, HumanView::Terminal);
        assert_eq!(
            r.variants["codex"],
            vec![
                "codex",
                "--dangerously-bypass-approvals-and-sandbox",
                "$kudo-puppet-enter",
            ]
        );
        assert_eq!(r.cwds, vec!["/tmp", "/var/tmp"]);
    }

    #[test]
    fn expand_rejects_missing_or_unlisted_choices_and_names_allowed_values() {
        let r = &parse_styx(SAMPLE).unwrap()[0];

        let err = r.expand(None, Some("/tmp")).unwrap_err();
        assert!(
            err.contains("deepseek") && err.contains("kimi") && err.contains("codex"),
            "{err}"
        );

        let err = r.expand(Some("bash -c evil"), Some("/tmp")).unwrap_err();
        assert!(
            err.contains("unknown variant") && err.contains("deepseek"),
            "{err}"
        );

        let err = r.expand(Some("deepseek"), None).unwrap_err();
        assert!(err.contains("/tmp") && err.contains("/var/tmp"), "{err}");

        let err = r.expand(Some("deepseek"), Some("/etc")).unwrap_err();
        assert!(
            err.contains("not in its allowed list") && err.contains("/tmp"),
            "{err}"
        );

        let (argv, cwd) = r.expand(Some("deepseek"), Some("/tmp")).unwrap();
        assert_eq!(
            argv,
            vec![
                "claude-deepseek",
                "--dangerously-skip-permissions",
                "/kudo-puppet-enter"
            ]
        );
        assert_eq!(cwd, PathBuf::from("/tmp"));
    }

    #[test]
    fn missing_file_is_empty_and_malformed_file_is_rejected() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        let connector = PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone());
        assert!(connector.list().unwrap().recipes.is_empty());

        std::fs::write(registry.dir().join(PUPPETS_FILE), "recipes ( { bad").unwrap();
        assert!(connector.list().is_err());
    }

    /// The node returns the ready record belonging to the requested job.
    /// implements: 535549be98266c055385281f0aff1911fcc3da7131229923650f348ca2325be5
    #[test]
    fn ready_lookup_is_scoped_to_the_job_controller_record() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/")).unwrap(),
        );
        let gc = Arc::new(PuppetGc::new(registry.dir().join("gc"), GcConfig::default()));
        let controller = gc.allocate_controller_file().unwrap();
        gc.register_at("job-1".into(), controller.clone(), 10)
            .unwrap();
        std::fs::write(
            controller.with_extension("ready.json"),
            r#"{"session":"target-1","code":"123456","shim":"/nix/store/shim","config":"v1","entered_at":10}"#,
        )
        .unwrap();
        let connector = PuppetsConnector::new(PUPPETS_CONNECTOR, registry).with_gc(gc);

        let bytes = connector
            .call("ready", br#"{"job_id":"job-1"}"#)
            .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["ready"]["session"], "target-1");
        assert_eq!(reply["ready"]["code"], "123456");
        let missing = connector
            .call("ready", br#"{"job_id":"other"}"#)
            .unwrap();
        let missing: serde_json::Value = serde_json::from_slice(&missing).unwrap();
        assert_eq!(missing["ready"], serde_json::Value::Null);
    }

    #[test]
    fn choice_start_goes_through_exact_argv_gate_and_uses_terminal_view() {
        let seed = RuleSet::from_seed(SeedConfig {
            allow: vec![vec!["echo".into(), "seeded".into()]],
            deny: vec![vec!["echo".into(), "barred".into()]],
        });
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(seed, "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        std::fs::write(
            registry.dir().join(PUPPETS_FILE),
            r#"recipes (
  {
    name test-choice
    about "test"
    human_view @Terminal
    variants {
      ok (echo seeded)
      pending (echo needs-verdict)
      barred (echo barred)
    }
    cwds ("/tmp")
  }
)
"#,
        )
        .unwrap();

        let connector = PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone());

        let pending = connector
            .start(StartChoiceRequest {
                name: "test-choice".into(),
                variant: Some("pending".into()),
                cwd: Some("/tmp".into()),
                caller_cwd: "/tmp".into(),
                worktree: false,
                pooled: false,
            })
            .unwrap();
        let tail = registry
            .tail(&moco_job::JobId(pending.id), u64::MAX)
            .unwrap();
        assert_eq!(tail.status, JobStatus::PendingApproval);

        let denied = connector
            .start(StartChoiceRequest {
                name: "test-choice".into(),
                variant: Some("barred".into()),
                cwd: Some("/tmp".into()),
                caller_cwd: "/tmp".into(),
                worktree: false,
                pooled: false,
            })
            .unwrap();
        let tail = registry
            .tail(&moco_job::JobId(denied.id), u64::MAX)
            .unwrap();
        assert!(matches!(tail.status, JobStatus::Denied { .. }));

        let allowed = connector
            .start(StartChoiceRequest {
                name: "test-choice".into(),
                variant: Some("ok".into()),
                cwd: Some("/tmp".into()),
                caller_cwd: "/tmp".into(),
                worktree: false,
                pooled: false,
            })
            .unwrap();
        let tail = registry
            .tail(&moco_job::JobId(allowed.id), u64::MAX)
            .unwrap();
        assert!(!matches!(
            tail.status,
            JobStatus::PendingApproval | JobStatus::Denied { .. }
        ));
    }

    #[test]
    fn claude_trust_preflight_canonicalizes_symlinks_and_refuses_untrusted_before_spawn() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        let root = registry.dir();
        let home = root.join("home");
        let real_repo = root.join("real-repo");
        let link_repo = root.join("link-repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&real_repo).unwrap();
        std::os::unix::fs::symlink(&real_repo, &link_repo).unwrap();
        let canonical = std::fs::canonicalize(&real_repo).unwrap();

        std::fs::write(
            root.join(PUPPETS_FILE),
            format!(
                r#"recipes (
  {{
    name puppet
    about "test"
    human_view @Terminal
    variants {{
      deepseek (claude-deepseek --dangerously-skip-permissions /kudo-puppet-enter)
    }}
    cwds ("{}")
  }}
)
"#,
                link_repo.display()
            ),
        )
        .unwrap();

        let connector =
            PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone()).with_home(home.clone());

        // Untrusted: refused BEFORE spawning (no job created in registry).
        let err = connector
            .start(StartChoiceRequest {
                name: "puppet".into(),
                variant: Some("deepseek".into()),
                cwd: Some(link_repo.display().to_string()),
                caller_cwd: String::new(),
                worktree: false,
                pooled: false,
            })
            .unwrap_err();
        assert!(
            err.contains("not trusted by Claude Code")
                && err.contains(&canonical.display().to_string()),
            "{err}"
        );
        assert!(
            registry.list().is_empty(),
            "untrusted start must not create a job"
        );

        // Trusted under the canonical path: symlink cwd passes preflight and enters gate.
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "projects": {
                    canonical.to_str().unwrap(): { "hasTrustDialogAccepted": true }
                }
            })
            .to_string(),
        )
        .unwrap();

        let started = connector
            .start(StartChoiceRequest {
                name: "puppet".into(),
                variant: Some("deepseek".into()),
                cwd: Some(link_repo.display().to_string()),
                caller_cwd: String::new(),
                worktree: false,
                pooled: false,
            })
            .unwrap();
        let tail = registry
            .tail(&moco_job::JobId(started.id), u64::MAX)
            .unwrap();
        assert_eq!(tail.status, JobStatus::PendingApproval);
    }

    #[test]
    fn codex_trust_preflight_checks_config_toml_section() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        let root = registry.dir();
        let home = root.join("home");
        let repo = root.join("repo");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let canonical = std::fs::canonicalize(&repo).unwrap();

        // Missing config.toml -> refused.
        let err = check_trust("codex", &canonical, &home).unwrap_err();
        assert!(err.contains("not trusted by Codex"), "{err}");

        // Untrusted level -> refused.
        std::fs::write(
            home.join(".codex/config.toml"),
            format!(
                "[projects.\"{}\"]\ntrust_level = \"untrusted\"\n",
                canonical.display()
            ),
        )
        .unwrap();
        assert!(check_trust("codex", &canonical, &home).is_err());

        // Trusted level (with comment) -> allowed.
        std::fs::write(
            home.join(".codex/config.toml"),
            format!(
                "[projects.\"{}\"]\ntrust_level = \"trusted\" # ok\n",
                canonical.display()
            ),
        )
        .unwrap();
        assert!(check_trust("codex", &canonical, &home).is_ok());
    }

    #[test]
    fn choice_start_refuses_name_declared_in_both_manifests() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        std::fs::write(
            registry.dir().join(moco_job::MANIFEST_FILE),
            r#"proc (
  {name clash, argv (echo plain), cwd "/tmp"}
)
"#,
        )
        .unwrap();
        std::fs::write(
            registry.dir().join(PUPPETS_FILE),
            r#"recipes (
  {
    name clash
    about "choice"
    human_view @Terminal
    variants { a (echo choice) }
    cwds ("/tmp")
  }
)
"#,
        )
        .unwrap();

        let connector = PuppetsConnector::new(PUPPETS_CONNECTOR, registry);
        let err = connector
            .start(StartChoiceRequest {
                name: "clash".into(),
                variant: Some("a".into()),
                cwd: Some("/tmp".into()),
                caller_cwd: "/tmp".into(),
                worktree: false,
                pooled: false,
            })
            .unwrap_err();
        assert!(err.contains("declared in both"), "{err}");
    }

    #[test]
    fn choice_start_with_worktree_returns_path_branch_and_reaps_clean_exit() {
        let seed = RuleSet::from_seed(SeedConfig {
            allow: vec![vec!["true".into()]],
            deny: vec![],
        });
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(seed, "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        let base = registry.dir();
        let repo = base.join("sample-repo");
        let wt_root = base.join("wt-root");
        std::fs::create_dir_all(&repo).unwrap();

        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "t@t"]);
        run_git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("README.md"), "hi\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);

        std::fs::write(
            base.join(PUPPETS_FILE),
            format!(
                r#"recipes (
  {{
    name puppet
    about "test"
    human_view @Terminal
    variants {{ ok (true) }}
    cwds ("{}")
  }}
)
"#,
                repo.display()
            ),
        )
        .unwrap();

        let worktrees = Arc::new(WorktreeManager::new(
            base.clone(),
            Some(wt_root.clone()),
            base.clone(),
        ));
        let connector = PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone())
            .with_worktrees(worktrees.clone());

        let started = connector
            .start(StartChoiceRequest {
                name: "puppet".into(),
                variant: Some("ok".into()),
                cwd: Some(repo.display().to_string()),
                caller_cwd: "/tmp".into(),
                worktree: true,
                pooled: false,
            })
            .unwrap();
        let wt_path = PathBuf::from(started.worktree.as_deref().unwrap());
        let branch = started.branch.as_deref().unwrap();
        assert!(wt_path.exists());
        assert!(branch.starts_with("puppet/"));
        assert_eq!(
            registry.cwd_of(&moco_job::JobId(started.id.clone())),
            Some(wt_path.clone())
        );

        registry.wait(&moco_job::JobId(started.id)).unwrap();
        let reaped = worktrees.reap(&registry);
        assert_eq!(reaped.len(), 1);
        assert!(!wt_path.exists());
    }

    #[test]
    fn choice_start_passes_controller_file_env_and_exposes_gc_state_in_orphans() {
        let seed = RuleSet::from_seed(SeedConfig {
            allow: vec![vec![
                "sh".into(),
                "-c".into(),
                "printf %s \"$KUDO_PUPPET_CONTROLLER_FILE\" && sleep 60".into(),
            ]],
            deny: vec![],
        });
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(seed, "/"))
                .unwrap()
                .with_allowed_node_env([CONTROLLER_FILE_ENV]),
        );
        let base = registry.dir();
        std::fs::write(
            base.join(PUPPETS_FILE),
            r#"recipes (
  {
    name puppet
    about "test"
    human_view @Logs
    variants { ok (sh -c "printf %s \"$KUDO_PUPPET_CONTROLLER_FILE\" && sleep 60") }
    cwds ("/tmp")
  }
)
"#,
        )
        .unwrap();

        let gc = Arc::new(PuppetGc::new(base.clone(), GcConfig::default()));
        let connector =
            PuppetsConnector::new(PUPPETS_CONNECTOR, registry.clone()).with_gc(gc.clone());

        let started = connector
            .start(StartChoiceRequest {
                name: "puppet".into(),
                variant: Some("ok".into()),
                cwd: Some("/tmp".into()),
                caller_cwd: "/tmp".into(),
                worktree: false,
                pooled: false,
            })
            .unwrap();

        // Exposed read-only in both orphans() and gc_status().
        let orphans = connector.orphans().unwrap();
        assert_eq!(orphans.gc.len(), 1);
        assert_eq!(orphans.gc[0].job_id, started.id);
        assert!(
            orphans.gc[0]
                .controller_file
                .starts_with(base.join("puppet-controllers"))
        );
        assert!(orphans.gc[0].controller_file.exists());
        assert_eq!(connector.gc_status().tracked.len(), 1);

        // Verify the spawned process actually received KUDO_PUPPET_CONTROLLER_FILE.
        let expected_path = orphans.gc[0].controller_file.display().to_string();
        let mut saw_env = false;
        for _ in 0..40 {
            if let Ok(tail) = registry.tail(&moco_job::JobId(started.id.clone()), 0)
                && String::from_utf8_lossy(&tail.bytes).contains(&expected_path)
            {
                saw_env = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            saw_env,
            "spawned puppet did not receive KUDO_PUPPET_CONTROLLER_FILE"
        );

        let _ = registry.kill(&moco_job::JobId(started.id), &moco_job::Caller::Console);
    }

    #[test]
    fn progress_method_reads_session_files_and_handles_peer_qualified_ids() {
        let registry =
            Arc::new(JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/")).unwrap());
        let state_dir = registry.dir().join("puppet-state");
        std::fs::create_dir_all(&state_dir).unwrap();

        let rec = ProgressRecord {
            version: kudo_agent::puppet_progress::PROGRESS_VERSION,
            session: "sess-abc".into(),
            seq: 4,
            in_flight: true,
            started_at: 1000,
            last_tool_at: Some(1120),
            last_tool: Some("Bash".into()),
            last_target: Some("cargo test".into()),
            diff_hash: Some("0123456789abcdef".into()),
            diff_changed_at: 1050,
            calls: Vec::new(),
        };
        std::fs::write(
            state_dir.join("sess-abc.progress"),
            serde_json::to_vec(&rec).unwrap(),
        )
        .unwrap();

        let connector =
            PuppetsConnector::new(PUPPETS_CONNECTOR, registry).with_puppet_state_dir(state_dir);
        let payload = serde_json::to_vec(&ProgressRequest {
            sessions: vec!["hub::sess-abc".into(), "hub::missing".into()],
        })
        .unwrap();
        let bytes = connector.call("progress", &payload).unwrap();
        let reply: ProgressReply = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply.records.len(), 1);
        assert_eq!(reply.records.get("hub::sess-abc"), Some(&rec));
        assert!(!reply.records.contains_key("hub::missing"));
    }
}
