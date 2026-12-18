//! The context store: a local kinora store holding contexts, items, claims,
//! settlements and submissions, each a kino. Nothing is edited in place: a
//! head moves by a new version, an item moves by a claim and a settlement.
//!
//! The shapes, all distinguished by `kudo::kind` metadata:
//!
//! - **context** — born as a card (a random marker, title, creation time —
//!   the marker keeps two same-title, same-second contexts apart); every head is a
//!   version of that identity, so the supersedes chain is the head history.
//! - **item** — write-once; the ask as typed, under a one-line marker that
//!   makes two identical asks two distinct kinos.
//! - **claim** — write-once, its content `(item, attempt)` only, so the same
//!   attempt can be claimed once; lease and deadline ride in metadata.
//! - **settle** — write-once, one per claim: `submitted`, `released`, or `blocked`.
//! - **submission** — write-once; the typed submission rendered in fixed
//!   sections (established lines whose evidence did not resolve land as
//!   claimed), linked to its claim, item, head and cited kinos.
//!
//! implements: 6f2cfc2264e8f880d1300d1d79b96c597b995b36b756a03d6871a945b986f2dd@6f2cfc2264e8f880d1300d1d79b96c597b995b36b756a03d6871a945b986f2dd
//! implements: 3a472b4021f7b7496dd37779f3d0c76cafe1c95e8e80b1b236786a81e4c7d0ab@aaddfc2e7ee067ea5780ce6ee2dfe4587bfb47b0c067b2670a31308c019a7e21
//! implements: 4e67251bc978f34e7d6ce4278eb1503f9e803e51f0057d4d5954c701830f22b9@8962f87f281eae287580211f68aadf1d069e1c0709d60e5ddbe1281f41599de4
//! implements: b53b7abd832f2cd0e58e5084f5733af5d56f762c52cd6fd404913911920a6de9@c868baa4981cfe04640653e676360b77dd1a6a69c253a7b60da7a3d43b0b9605
//! implements: a6751902e8e01e5d7d5983196da9170f33f40d0d74246b5746977ea1c5e45098@a6751902e8e01e5d7d5983196da9170f33f40d0d74246b5746977ea1c5e45098

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kinora::event::Event;
use kinora::hash::Hash;
use kinora::kino::{StoreKinoParams, store_kino};
use kinora::paths::kinora_root;
use kinora::resolve::Resolver;
use kinora::schema::{SCHEMA_KIND, SchemaDoc};
use kinora::store::ContentStore;
use kinora_index::{
    EdgeSource, Index, IndexOptions, IndexedEvent, KeyType, Pred, PredScope, StoreFingerprint,
};

use crate::{
    Claim, ClaimId, ContextId, ContextSummary, Error, Head, InboxEntry, Item, ItemId, Now,
    PaneRecord, Provenance, Repo, Submission, SubmissionId, Submitted, TraceEntry, TraceEvent,
};

const KIND: &str = "kudo::kind";
const CONTEXT: &str = "kudo::context";
const ITEM: &str = "kudo::item";
const CLAIM: &str = "kudo::claim";
const SEQ: &str = "kudo::seq";
const ATTEMPT: &str = "kudo::attempt";
const LEASE: &str = "kudo::lease";
const DEADLINE: &str = "kudo::deadline";
const OUTCOME: &str = "kudo::outcome";
const HEAD: &str = "kudo::head";
const BASE: &str = "kudo::base";
const EVIDENCE: &str = "kudo::evidence";
const ORIGIN: &str = "kudo::origin";
const EVENT: &str = "kudo::event";
const NODE: &str = "kudo::node";
const JOB: &str = "kudo::job";
const BY: &str = "kudo::by";
const SUBMISSION: &str = "kudo::submission";
const REASON: &str = "kudo::reason";
const ORIGIN_ID: &str = "kudo::origin_id";
const DUE: &str = "kudo::due";
const AFTER: &str = "kudo::after";
const BLOCKED_ON: &str = "kudo::blocked_on";
const CHECK: &str = "kudo::check";
const CHECK_PASS: &str = "kudo::check_pass";
const CHECK_WINDOW: &str = "kudo::check_window";
const SNOOZED_FROM: &str = "kudo::snoozed_from";
const VERDICT: &str = "kudo::verdict";
const WORKTREE: &str = "kudo::worktree";
const TOOL: &str = "kudo::tool";
const REQUEST: &str = "kudo::request";
const DOWNGRADED: &str = "kudo::downgraded";
const DERIVED_FROM: &str = "kudo::derived-from";
const ARCHIVED: &str = "kudo::archived";

const SUBMITTED: &str = "submitted";
const RELEASED: &str = "released";
const BLOCKED: &str = "blocked";

/// A context store rooted at a directory.
pub struct ContextStore {
    /// The `.kinora` directory inside the store's directory.
    kinora: PathBuf,
    /// The object store this one syncs with, if any.
    mirror: Option<crate::Mirror>,
    /// The least time between two pulls a read may trigger.
    spacing: std::time::Duration,
    /// After the mirror could not be reached, how long to work locally.
    backoff: std::time::Duration,
    /// When the mirror was last pulled, last failed, last written to.
    sync_state: std::sync::Mutex<SyncState>,
    /// Cached derived index; lock ordering: `sync()` acquires and releases
    /// `sync_state` before this mutex is ever locked.
    index: std::sync::Mutex<Option<Arc<Index>>>,
}

/// The mirror's recent history within this process.
#[derive(Default)]
struct SyncState {
    last_pull: Option<std::time::Instant>,
    failed_at: Option<std::time::Instant>,
    last_write: Option<std::time::Instant>,
}

/// A pull this recent, with no local write since, makes a forced one
/// redundant (two calls of one operation, milliseconds apart).
const FRESH: std::time::Duration = std::time::Duration::from_millis(200);

#[derive(Default)]
struct NewItem<'a> {
    due: Option<Now>,
    check: Option<&'a crate::Check>,
    snoozed_from: Option<&'a ItemId>,
    after: &'a [ItemId],
}

/// What a failed sync means for the store.
enum Failure {
    /// The mirror cannot be reached: work locally for a while.
    Offline,
    /// The mirror refused this machine: an error to surface.
    Refused(String),
    /// Something local (an unreadable file): report it, sync the rest.
    Local,
}

fn failure(e: &kinora_remote::RemoteError) -> Failure {
    use kinora_remote::RemoteError as R;
    match e {
        e if e.is_refused() => Failure::Refused(e.to_string()),
        R::Io(_) => Failure::Local,
        _ => Failure::Offline,
    }
}

impl ContextStore {
    /// Create a new store in `dir` (which must not hold one yet).
    pub fn init(dir: &Path) -> Result<Self, Error> {
        kinora::init::init(dir, "kudo-context").map_err(kin)?;
        Self::open(dir)
    }

    /// Open an existing store in `dir`.
    pub fn open(dir: &Path) -> Result<Self, Error> {
        let kinora = kinora_root(dir);
        if !kinora.is_dir() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no context store at {}", dir.display()),
            )));
        }
        ensure_kudo_schema(&kinora)?;
        Ok(Self {
            kinora,
            mirror: None,
            spacing: std::time::Duration::from_secs(1),
            backoff: std::time::Duration::from_secs(30),
            sync_state: std::sync::Mutex::new(SyncState::default()),
            index: std::sync::Mutex::new(None),
        })
    }

    /// Mirror this store: every operation pulls the mirror before it reads,
    /// and every write is pushed as it lands.
    pub fn with_mirror(mut self, mirror: crate::Mirror) -> Self {
        self.mirror = Some(mirror);
        self
    }

    /// The least time between two pulls a plain read may trigger (a second
    /// by default). A claim, a submit, a release and a repo declaration
    /// always pull first, whatever the spacing.
    pub fn with_sync_spacing(mut self, spacing: std::time::Duration) -> Self {
        self.spacing = spacing;
        self
    }

    /// After the mirror could not be reached, how long this process works
    /// locally before trying it again (30 seconds by default).
    pub fn with_offline_backoff(mut self, backoff: std::time::Duration) -> Self {
        self.backoff = backoff;
        self
    }

    /// Submit for `lease`: refused unless `lease` holds the claim.
    pub fn submit_as(
        &self,
        lease: &str,
        claim: &ClaimId,
        submission: &Submission,
        now: Now,
    ) -> Result<Submitted, Error> {
        self.submit_checked(Some(lease), claim, submission, now)
    }

    /// Release for `lease`: refused unless `lease` holds the claim.
    pub fn release_as(&self, lease: &str, claim: &ClaimId, now: Now) -> Result<(), Error> {
        self.release_checked(Some(lease), claim, now)
    }

    /// Push what this store has not sent, then pull what it lacks. A mirror
    /// that cannot be reached is reported on stderr and the store goes on
    /// locally; what it could not send goes on the next sync.
    // implements: fc473f56b1b8bdbae4a31e54e7281c4aeed3c08bd03804b256ca37e1937fe66f@61632ce8ff602a5a85acd48cc9208e1ca388d7a696ce46d8459e27b85426538e
    fn sync(&self, force: bool) -> Result<(), Error> {
        let Some(mirror) = &self.mirror else {
            return Ok(());
        };
        let mut state = self
            .sync_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .failed_at
            .is_some_and(|at| at.elapsed() < self.backoff)
        {
            return Ok(()); // offline a moment ago: work locally
        }
        let wrote_since = match (state.last_write, state.last_pull) {
            (Some(w), Some(p)) => w > p,
            (Some(_), None) => true,
            _ => false,
        };
        if let Some(at) = state.last_pull {
            let spaced = !force && at.elapsed() < self.spacing;
            let redundant = force && !wrote_since && at.elapsed() < FRESH;
            if spaced || redundant {
                return Ok(());
            }
        }
        if let Err(e) = kinora_remote::blocking::push(mirror, &self.kinora) {
            match failure(&e) {
                Failure::Refused(why) => return Err(Error::Mirror(why)),
                Failure::Offline => {
                    state.failed_at = Some(std::time::Instant::now());
                    eprintln!(
                        "kudo: context store mirror unreachable, working locally (push: {e})"
                    );
                    return Ok(());
                }
                // A local file it could not send: the pull still runs.
                Failure::Local => eprintln!("kudo: context store mirror push incomplete: {e}"),
            }
        }
        match kinora_remote::blocking::pull(mirror, &self.kinora) {
            Ok(_) => {
                state.last_pull = Some(std::time::Instant::now());
                state.failed_at = None;
                Ok(())
            }
            Err(e) => match failure(&e) {
                Failure::Refused(why) => Err(Error::Mirror(why)),
                Failure::Offline | Failure::Local => {
                    state.failed_at = Some(std::time::Instant::now());
                    eprintln!(
                        "kudo: context store mirror unreachable, working locally (pull: {e})"
                    );
                    Ok(())
                }
            },
        }
    }

    /// Push what was just written; offline, it waits for the next sync.
    fn push_now(&self) -> Result<(), Error> {
        let Some(mirror) = &self.mirror else {
            return Ok(());
        };
        let mut state = self
            .sync_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.last_write = Some(std::time::Instant::now());
        if state
            .failed_at
            .is_some_and(|at| at.elapsed() < self.backoff)
        {
            return Ok(());
        }
        if let Err(e) = kinora_remote::blocking::push(mirror, &self.kinora) {
            match failure(&e) {
                Failure::Refused(why) => return Err(Error::Mirror(why)),
                Failure::Offline => {
                    state.failed_at = Some(std::time::Instant::now());
                    eprintln!("kudo: context store mirror unreachable, kept locally (push: {e})");
                }
                Failure::Local => eprintln!("kudo: context store mirror push incomplete: {e}"),
            }
        }
        Ok(())
    }

    /// Birth a context whose first head is `head`.
    pub fn create_context(&self, title: &str, head: &str, now: Now) -> Result<ContextId, Error> {
        self.create_context_with_options(title, head, crate::ContextOptions::default(), now)
    }

    /// Birth a context with its immutable launch options.
    // implements: e45b144bd8c7b8efbc9ab9e0be43e549540b4da58859ba765a7ae53567349e34
    pub fn create_context_with_options(
        &self,
        title: &str,
        head: &str,
        options: crate::ContextOptions,
        now: Now,
    ) -> Result<ContextId, Error> {
        // The marker makes the card unique: a title and a second do not.
        let card = format!(
            "<!-- kudo context {} -->\n# {title}\n\nkudo context, created {}\n",
            nonce()?,
            ts(now)
        );
        let mut metadata = meta([(KIND, "context")]);
        if options.worktree {
            metadata.insert(WORKTREE.to_owned(), "lease".to_owned());
        }
        let born = self.put("markdown", card.into_bytes(), metadata, None, now)?;
        let ctx = ContextId(born.id.clone());
        self.put(
            "markdown",
            head_content(&format!("{} new", ctx.0), head),
            meta([(KIND, "head")]),
            Some((born.id, vec![born.hash])),
            now,
        )?;
        Ok(ctx)
    }

    /// Every active (not archived) context in the store, newest first.
    pub fn contexts(&self) -> Result<Vec<ContextSummary>, Error> {
        self.contexts_with_archived(false)
    }

    /// Every archived context in the store, newest first.
    // implements: 59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53@59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53
    pub fn archived_contexts(&self) -> Result<Vec<ContextSummary>, Error> {
        self.contexts_with_archived(true)
    }

    fn contexts_with_archived(&self, archived: bool) -> Result<Vec<ContextSummary>, Error> {
        let view = self.view()?;
        let mut cards = view.cards();
        cards.retain(|card| view.is_archived_id(&card.id) == archived);
        cards.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| a.id.cmp(&b.id)));
        cards
            .into_iter()
            .map(|card| {
                let content = self.read(&card.version)?;
                let title = strip_marker(&content)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches("# ")
                    .to_owned();
                Ok(ContextSummary {
                    id: ContextId(card.id.clone()),
                    title,
                    created: card.ts.clone(),
                })
            })
            .collect()
    }

    /// Archive a context without deleting it. The record is append-only and
    /// the latest archive/unarchive record wins.
    // implements: 59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53@59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53
    pub fn archive_context(&self, ctx: &ContextId, now: Now) -> Result<(), Error> {
        self.set_archived(ctx, true, now)
    }

    /// Restore an archived context to active listings by appending a record.
    // implements: 59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53@59cb963717611b52e04fcf77a182d3fa3b63ea488878ba0018bd7c48e1714d53
    pub fn unarchive_context(&self, ctx: &ContextId, now: Now) -> Result<(), Error> {
        self.set_archived(ctx, false, now)
    }

    /// Whether the context's latest archive record says it is archived.
    pub fn is_archived(&self, ctx: &ContextId) -> Result<bool, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view.is_archived_id(&ctx.0))
    }

    fn set_archived(&self, ctx: &ContextId, archived: bool, now: Now) -> Result<(), Error> {
        self.sync(true)?;
        let view = self.view()?;
        view.require_context(ctx)?;
        if view.is_archived_id(&ctx.0) == archived {
            return Ok(());
        }
        let seq = (view.of_kind_in("archive", ctx).len() + 1).to_string();
        let state = if archived { "true" } else { "false" };
        let content = format!(
            "<!-- kudo archive {} {} {} -->\narchived: {state}\n",
            ctx.0,
            seq,
            nonce()?
        );
        self.put(
            "text",
            content.into_bytes(),
            meta([
                (KIND, "archive"),
                (CONTEXT, &ctx.0),
                (SEQ, &seq),
                (ARCHIVED, state),
            ]),
            None,
            now,
        )?;
        Ok(())
    }

    /// Whether this context gives each lease its own worktree.
    pub fn worktree_per_lease(&self, ctx: &ContextId) -> Result<bool, Error> {
        let view = self.view()?;
        let card = view
            .birth_of(&ctx.0)
            .filter(|card| field(card, KIND) == "context")
            .ok_or_else(|| Error::UnknownContext(ctx.0.clone()))?;
        Ok(field(card, WORKTREE) == "lease")
    }

    /// The context `id_or_prefix` names: its full id, or a prefix of it that
    /// no other context shares (ids are all one length, so a full id is
    /// always unique).
    pub fn resolve_context(&self, id_or_prefix: &str) -> Result<ContextId, Error> {
        if id_or_prefix.is_empty() {
            return Err(Error::UnknownContext(String::new()));
        }
        let view = self.view()?;
        let matches: Vec<String> = view.context_ids_with_prefix(id_or_prefix);
        match matches.as_slice() {
            [one] => Ok(ContextId(one.clone())),
            [] => Err(Error::UnknownContext(id_or_prefix.to_owned())),
            many => Err(Error::AmbiguousContext(id_or_prefix.to_owned(), many.len())),
        }
    }

    /// Declare a repo the context spans; a repo of the same name on the same
    /// node moves to the new path.
    pub fn declare_repo(&self, ctx: &ContextId, repo: &Repo, now: Now) -> Result<(), Error> {
        self.sync(true)?;
        validate(repo)?;
        let view = self.view()?;
        view.require_context(ctx)?;
        let birth = format!("<!-- kudo repos {} -->\n# Repos\n", ctx.0);
        let id = Hash::of_content(birth.as_bytes()).as_hex().to_owned();
        let tips: Vec<String> = match view.contains_id(&id) {
            true => view
                .tips_of(&id)
                .iter()
                .map(|e| e.version.clone())
                .collect(),
            false => vec![
                self.put(
                    "markdown",
                    birth.into_bytes(),
                    meta([(KIND, "repos"), (CONTEXT, &ctx.0)]),
                    None,
                    now,
                )?
                .hash,
            ],
        };
        let mut repos = self.repos_in(&view, ctx)?;
        repos.retain(|r| !(r.name == repo.name && r.node == repo.node));
        repos.push(repo.clone());
        repos.sort();
        // A marker of its own per version: a declaration that returns to an
        // earlier one's text is a new version, never a loop.
        let mut content = format!("<!-- kudo repos {} {} -->\n# Repos\n\n", ctx.0, nonce()?);
        for r in &repos {
            content.push_str(&format!(
                "- {} @ {}: {}\n",
                r.name,
                r.node,
                r.path.display()
            ));
        }
        self.put(
            "markdown",
            content.into_bytes(),
            meta([(KIND, "repos"), (CONTEXT, &ctx.0)]),
            Some((id, tips)),
            now,
        )?;
        Ok(())
    }

    /// The repos the context declares, by name then node.
    pub fn repos(&self, ctx: &ContextId) -> Result<Vec<Repo>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        self.repos_in(&view, ctx)
    }

    /// The repo of this name on this node, matching a qualified node's final segment.
    // implements: b53b7abd832f2cd0e58e5084f5733af5d56f762c52cd6fd404913911920a6de9@c868baa4981cfe04640653e676360b77dd1a6a69c253a7b60da7a3d43b0b9605
    pub fn repo_on(&self, ctx: &ContextId, name: &str, node: &str) -> Result<Repo, Error> {
        self.repos(ctx)?
            .into_iter()
            .find(|r| {
                r.name == name && (r.node == node || r.node.rsplit("::").next() == Some(node))
            })
            .ok_or_else(|| Error::UnknownRepo {
                name: name.to_owned(),
                node: node.to_owned(),
            })
    }

    fn repos_in(&self, view: &View, ctx: &ContextId) -> Result<Vec<Repo>, Error> {
        let birth = format!("<!-- kudo repos {} -->\n# Repos\n", ctx.0);
        let id = Hash::of_content(birth.as_bytes()).as_hex().to_owned();
        // Every tip, newest first: a raced declaration forks the kino, and no
        // entry of either tip may be lost (on a clash the newer path wins).
        let mut repos: Vec<Repo> = Vec::new();
        for tip in view.tips_of(&id) {
            for line in self.read(&tip.version)?.lines() {
                let Some((name, rest)) = line.strip_prefix("- ").and_then(|l| l.split_once(" @ "))
                else {
                    continue;
                };
                let Some((node, path)) = rest.split_once(": ") else {
                    continue;
                };
                if !repos.iter().any(|r| r.name == name && r.node == node) {
                    repos.push(Repo {
                        name: name.to_owned(),
                        node: node.to_owned(),
                        path: PathBuf::from(path),
                    });
                }
            }
        }
        repos.sort();
        Ok(repos)
    }

    /// Copy into this store every kino a submission cites from the ledger of
    /// a repo the context declares (cite-and-cache): the context then reads
    /// whole without the repo. A repo whose ledger is not on this machine is
    /// skipped.
    fn cache_cited(
        &self,
        view: &View,
        ctx: &ContextId,
        submission: &Submission,
        now: Now,
    ) -> Result<(), Error> {
        // Only ids the store holds no kino or version for go to the repo
        // ledgers (or ones another context cached): a bookkeeping id cited
        // by mistake costs no ledger load.
        let known = view.known(ctx);
        let wanted: Vec<String> = submission
            .established
            .iter()
            .flat_map(|l| l.evidence.iter().map(|e| normalize(e)))
            .filter(|e| {
                is_kino_id(e)
                    && !known.contains(e.as_str())
                    && (!view.holds(e) || view.cited_elsewhere(e))
            })
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let mut cached = std::collections::HashSet::new();
        for repo in self.repos_in(view, ctx)? {
            let ledger = kinora_root(&repo.path);
            if !ledger.is_dir() {
                continue;
            }
            let Ok(resolver) = Resolver::load(&ledger) else {
                continue;
            };
            for want in &wanted {
                if cached.contains(want) {
                    continue;
                }
                let found = match resolver.identities().get(want.as_str()) {
                    Some(identity) => identity
                        .heads
                        .iter()
                        .max_by(|a, b| a.ts.cmp(&b.ts))
                        .cloned(),
                    None => resolver
                        .identities()
                        .values()
                        .flat_map(|i| i.events.iter())
                        .find(|e| e.hash == **want)
                        .cloned(),
                };
                let Some(event) = found else { continue };
                let Ok(hash) = event.hash.parse::<Hash>() else {
                    continue;
                };
                let Ok(bytes) = ContentStore::new(&ledger).read(&hash) else {
                    continue;
                };
                self.put(
                    &event.kind,
                    bytes,
                    meta([
                        (KIND, "cite"),
                        (CONTEXT, &ctx.0),
                        (ORIGIN, &repo.name),
                        (ORIGIN_ID, want),
                    ]),
                    None,
                    now,
                )?;
                cached.insert(want.clone());
            }
        }
        Ok(())
    }

    /// Record one loop event for `lease` under the context.
    pub fn record_trace(
        &self,
        ctx: &ContextId,
        lease: &str,
        event: &TraceEvent,
        now: Now,
    ) -> Result<String, Error> {
        self.record_trace_with(ctx, lease, event, "", now)
    }

    /// [`record_trace`], with a body below the event's line (a tool call's
    /// output); the trace kino's id.
    fn record_trace_with(
        &self,
        ctx: &ContextId,
        lease: &str,
        event: &TraceEvent,
        body: &str,
        now: Now,
    ) -> Result<String, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let seq = (view
            .of_kind_in("trace", ctx)
            .iter()
            .filter(|e| field(e, LEASE) == lease)
            .count()
            + 1)
        .to_string();
        // A job event's line is its whole record (node, job, state, argv or
        // verdict), kept as the reason and read back from it.
        let job_line = event.to_line();
        let (name, claim, submission, reason) = match event {
            TraceEvent::LeaseStart => ("lease-start", "", "", ""),
            TraceEvent::Handoff(c) => ("handoff", c.0.as_str(), "", ""),
            TraceEvent::Pull(c) => ("pull", c.0.as_str(), "", ""),
            TraceEvent::Refused(c) => ("refused", c.0.as_str(), "", ""),
            TraceEvent::Release(c) => ("release", c.0.as_str(), "", ""),
            TraceEvent::Submit { claim, submission } => {
                ("submit", claim.0.as_str(), submission.0.as_str(), "")
            }
            TraceEvent::LeaseEnd(why) => ("lease-end", "", "", why.as_str()),
            TraceEvent::Wait => ("wait", "", "", ""),
            TraceEvent::JobStart { .. }
            | TraceEvent::JobEnd { .. }
            | TraceEvent::ToolCall { .. } => (event.name(), "", "", job_line.as_str()),
        };
        let line = event.to_line();
        // The nonce keeps two equal events of one lease two kinos.
        let mut content = format!("<!-- kudo trace {lease} #{seq} {} -->\n{line}\n", nonce()?);
        if !body.is_empty() {
            content.push('\n');
            content.push_str(body);
            content.push('\n');
        }
        let born = self.put(
            "text",
            content.into_bytes(),
            meta([
                (KIND, "trace"),
                (CONTEXT, &ctx.0),
                (LEASE, lease),
                (SEQ, &seq),
                (EVENT, name),
                (CLAIM, claim),
                (SUBMISSION, submission),
                (REASON, reason),
            ]),
            None,
            now,
        )?;
        Ok(born.id)
    }

    /// Record a shell call `lease` made, as it returned: the command, its
    /// exit, and the first and last 2 KB of its output. The kino's id, which
    /// a submission of this context may cite.
    // implements: 6061a14e7f9b9eb2c7a3bbc0f5ff4f3778ceb08d71d46f8de4515f62ef3a2a0b@fdf56a326ad7b945b7ee31bb9503ee3365f629c5bf46347c3a8c970398fa65bd
    pub fn record_tool_call(
        &self,
        ctx: &ContextId,
        lease: &str,
        command: &str,
        exit: Option<i32>,
        output: &str,
        now: Now,
    ) -> Result<String, Error> {
        let command = one_line(command);
        // The line (metadata) carries at most 512 bytes of the command; the
        // body keeps it, excerpted like the output.
        let mut cut = command.len().min(512);
        while !command.is_char_boundary(cut) {
            cut -= 1;
        }
        let event = TraceEvent::ToolCall {
            command: command[..cut].to_owned(),
            exit,
        };
        let exit = exit.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
        let body = format!(
            "$ {}\n(exit {exit})\n\n{}",
            excerpt(&command, OUTPUT_KEPT),
            excerpt(output, OUTPUT_KEPT)
        );
        self.record_trace_with(ctx, lease, &event, &body, now)
    }

    /// Record that a job a worker started ended (`end`, a
    /// [`TraceEvent::JobEnd`]), with the first and last 2 KB of what it
    /// printed. The kino's id, which a submission of this context may cite.
    // implements: e23a8b06aa9331b3f1ffd8df36be1392daf44e93ca20037b50cec6c3132f53e1@d9656cc142296b3c9017b9d73ca59d326c9a29abd2945a5afd4a73eb6514f593
    pub fn record_job_end(
        &self,
        ctx: &ContextId,
        lease: &str,
        end: &TraceEvent,
        output: &str,
        now: Now,
    ) -> Result<String, Error> {
        let body = format!("output:\n\n{}", excerpt(output, OUTPUT_KEPT));
        self.record_trace_with(ctx, lease, end, &body, now)
    }

    /// A kino's text as stored (its first version), marker stripped.
    pub fn kino_text(&self, id: &str) -> Result<String, Error> {
        let view = self.view()?;
        let event = view
            .first_event(id)
            .ok_or_else(|| Error::Kinora(format!("no kino {id}")))?;
        Ok(strip_marker(&self.read(&event.version)?))
    }

    /// The shell evidence recorded by one lease, oldest first.
    pub fn tool_evidence(
        &self,
        ctx: &ContextId,
        lease: &str,
    ) -> Result<Vec<crate::ToolEvidence>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut events: Vec<&IndexedEvent> = view
            .of_kind_in("trace", ctx)
            .into_iter()
            .filter(|event| field(event, LEASE) == lease && field(event, EVENT) == "tool-call")
            .collect();
        events.sort_by_key(|event| seq_of(event));
        Ok(events
            .into_iter()
            .filter_map(|event| {
                let TraceEvent::ToolCall { command, exit } =
                    TraceEvent::from_line(field(event, REASON))?
                else {
                    return None;
                };
                Some(crate::ToolEvidence {
                    id: event.id.clone(),
                    command,
                    exit,
                })
            })
            .collect())
    }

    /// Record that `lease` runs in the pane `job` on `node`: written by the
    /// console when it starts a worker there, so the worker can be shown and
    /// taken over.
    pub fn record_pane(
        &self,
        ctx: &ContextId,
        lease: &str,
        node: &str,
        job: &str,
        now: Now,
    ) -> Result<(), Error> {
        self.record_pane_by(ctx, lease, node, job, "console", now)
    }

    /// Record a pane, naming who started it (`console` or `waker`): the
    /// waker stops only the panes it started.
    pub fn record_pane_by(
        &self,
        ctx: &ContextId,
        lease: &str,
        node: &str,
        job: &str,
        by: &str,
        now: Now,
    ) -> Result<(), Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let content = format!(
            "<!-- kudo pane {lease} {} -->\npane {lease} {node} {job}\n",
            nonce()?
        );
        self.put(
            "text",
            content.into_bytes(),
            meta([
                (KIND, "pane"),
                (CONTEXT, &ctx.0),
                (LEASE, lease),
                (NODE, node),
                (JOB, job),
                (BY, by),
            ]),
            None,
            now,
        )?;
        Ok(())
    }

    /// The panes recorded under the context.
    pub fn panes(&self, ctx: &ContextId) -> Result<Vec<PaneRecord>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut events = view.of_kind_in("pane", ctx);
        events.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        Ok(events
            .into_iter()
            .map(|e| PaneRecord {
                lease: field(e, LEASE).to_owned(),
                node: field(e, NODE).to_owned(),
                job: field(e, JOB).to_owned(),
                at: e.ts.parse::<jiff::Timestamp>().map_or(0, |t| t.as_second()),
                // Panes recorded before this field were the console's.
                by: Some(field(e, BY))
                    .filter(|b| !b.is_empty())
                    .unwrap_or("console")
                    .to_owned(),
            })
            .collect())
    }

    /// The context's trace: every lease's events, in order.
    pub fn trace(&self, ctx: &ContextId) -> Result<Vec<TraceEntry>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut events = view.of_kind_in("trace", ctx);
        events.sort_by(|a, b| {
            (a.ts.as_str(), field(a, LEASE), seq_of(a)).cmp(&(
                b.ts.as_str(),
                field(b, LEASE),
                seq_of(b),
            ))
        });
        // Leases interleave by the clock, but a lease's own events keep its
        // own order (seq): a clock that stepped back must not reorder them.
        let mut by_lease: HashMap<&str, Vec<&IndexedEvent>> = HashMap::new();
        for e in &events {
            by_lease.entry(field(e, LEASE)).or_default().push(e);
        }
        for own in by_lease.values_mut() {
            own.sort_by_key(|e| std::cmp::Reverse(seq_of(e)));
        }
        let events: Vec<&IndexedEvent> = events
            .iter()
            .filter_map(|e| by_lease.get_mut(field(e, LEASE)).and_then(Vec::pop))
            .collect();
        Ok(events
            .into_iter()
            .filter_map(|e| {
                let claim = || ClaimId(field(e, CLAIM).to_owned());
                let event = match field(e, EVENT) {
                    "lease-start" => TraceEvent::LeaseStart,
                    "wait" => TraceEvent::Wait,
                    "handoff" => TraceEvent::Handoff(claim()),
                    "pull" => TraceEvent::Pull(claim()),
                    "refused" => TraceEvent::Refused(claim()),
                    "release" => TraceEvent::Release(claim()),
                    "submit" => TraceEvent::Submit {
                        claim: claim(),
                        submission: SubmissionId(field(e, SUBMISSION).to_owned()),
                    },
                    "lease-end" => TraceEvent::LeaseEnd(field(e, REASON).to_owned()),
                    "job-start" | "job" | "tool-call" => TraceEvent::from_line(field(e, REASON))?,
                    _ => return None,
                };
                Some(TraceEntry {
                    lease: field(e, LEASE).to_owned(),
                    seq: seq_of(e),
                    at: e.ts.clone(),
                    event,
                })
            })
            .collect())
    }

    /// What produced the head version `version`; `None` for the first head.
    pub fn provenance(&self, ctx: &ContextId, version: &str) -> Result<Option<Provenance>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        // A head version names the claim that wrote it; the first head none.
        let Some(head) = view.version_of(&ctx.0, version) else {
            return Err(Error::Kinora(format!(
                "no head version {version} in {}",
                ctx.0
            )));
        };
        let claim = field(head, CLAIM);
        if claim.is_empty() {
            return Ok(None);
        }
        let claim_event = view
            .claim_birth_of(claim)
            .ok_or_else(|| Error::UnknownClaim(claim.to_owned()))?;
        let submission = view
            .of_kind_in("submission", ctx)
            .into_iter()
            .find(|e| field(e, CLAIM) == claim)
            .ok_or_else(|| {
                Error::Kinora(format!("claim {claim} wrote a head but no submission"))
            })?;
        let item = view
            .birth_of(field(claim_event, ITEM))
            .ok_or_else(|| Error::Kinora(format!("claim {claim} names a missing item")))?;
        Ok(Some(Provenance {
            submission: SubmissionId(submission.id.clone()),
            claim: ClaimId(claim.to_owned()),
            item: self.item_of(item)?,
            attempt: field(claim_event, ATTEMPT).parse().unwrap_or(1),
            lease: field(claim_event, LEASE).to_owned(),
        }))
    }

    /// The context's current head.
    pub fn head(&self, ctx: &ContextId) -> Result<Head, Error> {
        let view = self.view()?;
        let chain = view.head_chain(ctx)?;
        let last = chain
            .last()
            .ok_or_else(|| Error::UnknownContext(ctx.0.clone()))?;
        self.head_of(last)
    }

    /// The head's current versions, newest first: one, unless two submits
    /// raced and forked it.
    pub fn heads(&self, ctx: &ContextId) -> Result<Vec<Head>, Error> {
        let view = self.view()?;
        view.tips(ctx)?.iter().map(|e| self.head_of(e)).collect()
    }

    /// One version of a head, by its hash.
    pub fn head_version(&self, version: &str) -> Result<Head, Error> {
        Ok(Head {
            version: version.to_owned(),
            body: strip_marker(&self.read(version)?),
        })
    }

    /// Every version of the head, oldest first.
    pub fn head_history(&self, ctx: &ContextId) -> Result<Vec<Head>, Error> {
        let view = self.view()?;
        view.head_chain(ctx)?
            .iter()
            .map(|e| self.head_of(e))
            .collect()
    }

    /// Enqueue `ask` under the context.
    pub fn enqueue(&self, ctx: &ContextId, ask: &str, now: Now) -> Result<ItemId, Error> {
        self.enqueue_item(ctx, ask, NewItem::default(), now)
    }

    /// Enqueue `ask`, gated by dependencies and optionally a due time.
    // implements: a99975ca76ea8d354544294d35af3d49c1215a2029be4aa91f51e541fc26fdc7
    pub fn enqueue_with_dependencies(
        &self,
        ctx: &ContextId,
        ask: &str,
        due: Option<Now>,
        after: &[ItemId],
        now: Now,
    ) -> Result<ItemId, Error> {
        self.enqueue_item(
            ctx,
            ask,
            NewItem {
                due,
                after,
                ..NewItem::default()
            },
            now,
        )
    }

    /// Enqueue `ask`, ready at `due` (epoch seconds) or at once.
    // implements: 716432a845eb22babf957938aaa9a9c0f3cd3bea3ebee24c89a5147a795e7e2b@80a3c962223cc4b37ffceccfdfb83cb9d143fd3e956d4cbe19c7ec3e93774ffd
    pub fn enqueue_due(
        &self,
        ctx: &ContextId,
        ask: &str,
        due: Option<Now>,
        now: Now,
    ) -> Result<ItemId, Error> {
        self.enqueue_item(
            ctx,
            ask,
            NewItem {
                due,
                ..NewItem::default()
            },
            now,
        )
    }

    /// Enqueue a check: what to look at, its pass condition and evidence
    /// window, ready at `due` or at once.
    // implements: c11043084f97c61ff3f41e4d07fb2361aa871213021e9c15d0e4cee37c99bde1
    pub fn enqueue_check(
        &self,
        ctx: &ContextId,
        check: &crate::Check,
        due: Option<Now>,
        now: Now,
    ) -> Result<ItemId, Error> {
        if check.what.trim().is_empty() || check.pass.trim().is_empty() {
            return Err(Error::InvalidCheck(
                "a check needs what to look at and a pass condition".into(),
            ));
        }
        self.enqueue_item(
            ctx,
            &check.what,
            NewItem {
                due,
                check: Some(check),
                ..NewItem::default()
            },
            now,
        )
    }

    fn enqueue_item(
        &self,
        ctx: &ContextId,
        ask: &str,
        options: NewItem<'_>,
        now: Now,
    ) -> Result<ItemId, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        view.validate_dependencies(ctx, options.after, None)?;
        let NewItem {
            due,
            check,
            snoozed_from,
            after,
        } = options;
        let seq = (view.of_kind_in("item", ctx).len() + 1).to_string();
        // A snooze's successor names its origin in its bytes, so two machines
        // that snooze the same check write the same id.
        let content = match snoozed_from {
            Some(origin) => format!("<!-- kudo item {} snoozed {} -->\n{ask}", ctx.0, origin.0),
            None => format!("<!-- kudo item {} #{seq} -->\n{ask}", ctx.0),
        };
        let mut metadata = meta([(KIND, "item"), (CONTEXT, &ctx.0), (SEQ, &seq)]);
        if let Some(due) = due {
            metadata.insert(DUE.to_owned(), format_due(due));
        }
        if !after.is_empty() {
            metadata.insert(
                AFTER.to_owned(),
                format_styx_list(after.iter().map(|id| id.0.as_str())),
            );
        }
        if let Some(check) = check {
            metadata.insert(CHECK.to_owned(), "true".to_owned());
            metadata.insert(CHECK_PASS.to_owned(), one_line(&check.pass));
            metadata.insert(CHECK_WINDOW.to_owned(), one_line(&check.window));
        }
        if let Some(origin) = snoozed_from {
            metadata.insert(SNOOZED_FROM.to_owned(), origin.0.clone());
        }
        let born = self.put("markdown", content.into_bytes(), metadata, None, now)?;
        Ok(ItemId(born.id))
    }

    /// How many items with a due time are ready now: what the waker wakes
    /// for (an item with no due time waits for a person).
    pub fn due_ready_count(&self, ctx: &ContextId, now: Now) -> Result<usize, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view
            .ready(ctx, now)
            .iter()
            .filter(|(item, _)| due_of(item).is_some())
            .count())
    }

    /// The items not yet due, soonest first.
    pub fn not_yet_due(&self, ctx: &ContextId, now: Now) -> Result<Vec<Item>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut later: Vec<&IndexedEvent> = view
            .of_kind_in("item", ctx)
            .into_iter()
            .filter(|item| due_of(item).is_some_and(|due| due > now))
            .filter(|item| view.first_successor(item))
            .filter(|item| {
                !view
                    .claims_on(&item.id)
                    .iter()
                    .any(|(_, outcome)| *outcome == Some(SUBMITTED))
            })
            .collect();
        later.sort_by_key(|item| (due_of(item), seq_of(item)));
        later.into_iter().map(|item| self.item_of(item)).collect()
    }

    /// Declare the node this context's woken workers start on; the latest
    /// declaration wins.
    // implements: 4afb77c56fe120a92c8ecb4f01b9a8873e9a41fb8eecb450b9a60e1b1ec327c0@dec0096b20bdb8926a02934a1bc2f6b8d9e1470540eb25a32d0d75c26739b8fa
    pub fn declare_wake_node(&self, ctx: &ContextId, node: &str, now: Now) -> Result<(), Error> {
        let node = node.trim();
        if node.is_empty() || node.contains(char::is_whitespace) {
            return Err(Error::InvalidNode(node.to_owned()));
        }
        let view = self.view()?;
        view.require_context(ctx)?;
        let seq = (view.of_kind_in("wake", ctx).len() + 1).to_string();
        let content = format!("<!-- kudo wake {} {} -->\nwake {node}\n", ctx.0, nonce()?);
        self.put(
            "text",
            content.into_bytes(),
            meta([(KIND, "wake"), (CONTEXT, &ctx.0), (NODE, node), (SEQ, &seq)]),
            None,
            now,
        )?;
        Ok(())
    }

    /// Where this context's woken workers start: the declared wake node,
    /// else its first repo's node (by name), else `None` (the waker's own).
    // implements: 4afb77c56fe120a92c8ecb4f01b9a8873e9a41fb8eecb450b9a60e1b1ec327c0@dec0096b20bdb8926a02934a1bc2f6b8d9e1470540eb25a32d0d75c26739b8fa
    pub fn wake_node(&self, ctx: &ContextId) -> Result<Option<String>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let declared = view
            .of_kind_in("wake", ctx)
            .into_iter()
            .max_by_key(|e| (e.ts.clone(), seq_of(e), e.version.clone()))
            .map(|e| field(e, NODE).to_owned());
        if declared.is_some() {
            return Ok(declared);
        }
        Ok(self
            .repos_in(&view, ctx)?
            .into_iter()
            .next()
            .map(|r| r.node))
    }

    /// Whether an item is ready to pull: not submitted, and not held by a live
    /// claim.
    pub fn has_ready(&self, ctx: &ContextId, now: Now) -> Result<bool, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view.next_ready(ctx, now).is_some())
    }

    /// How many items are ready to pull.
    pub fn ready_count(&self, ctx: &ContextId, now: Now) -> Result<usize, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view.ready(ctx, now).len())
    }

    /// Items whose dependencies are not all submitted yet.
    pub fn waiting_count(&self, ctx: &ContextId, now: Now) -> Result<usize, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view
            .of_kind_in("item", ctx)
            .into_iter()
            .filter(|item| due_of(item).is_none_or(|due| due <= now))
            .filter(|item| view.first_successor(item))
            .filter(|item| !view.dependencies_met(item))
            .filter(|item| {
                !view
                    .claims_on(&item.id)
                    .iter()
                    .any(|(_, outcome)| *outcome == Some(SUBMITTED))
            })
            .count())
    }

    /// Items finished by a normal submit, excluding blocked attempts.
    pub fn submitted_count(&self, ctx: &ContextId) -> Result<usize, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        Ok(view
            .of_kind_in("item", ctx)
            .into_iter()
            .filter(|item| {
                view.claims_on(&item.id)
                    .iter()
                    .any(|(_, outcome)| *outcome == Some(SUBMITTED))
            })
            .count())
    }

    /// Claim the oldest ready item for `lease`, with a deadline `ttl` seconds
    /// from `now`. `None` when nothing is ready.
    pub fn pull(
        &self,
        ctx: &ContextId,
        lease: &str,
        now: Now,
        ttl: i64,
    ) -> Result<Option<Claim>, Error> {
        self.sync(true)?;
        let view = self.view()?;
        view.require_context(ctx)?;
        let Some((item_event, attempt)) = view.next_ready(ctx, now) else {
            return Ok(None);
        };
        let item = self.item_of(item_event)?;
        let deadline = now + ttl;

        // The content is (item, attempt) and nothing else, so an attempt can be
        // claimed once: a second writer computes the same id and finds it taken.
        let content = format!("kudo claim\nitem: {}\nattempt: {attempt}\n", item.id.0);
        if view.contains_id(Hash::of_content(content.as_bytes()).as_hex()) {
            return Ok(None);
        }
        let base: Vec<String> = view.tips(ctx)?.iter().map(|e| e.version.clone()).collect();
        let base_s = base.join(",");
        let attempt_s = attempt.to_string();
        let deadline_s = deadline.to_string();
        let born = self.put(
            "text",
            content.into_bytes(),
            meta([
                (KIND, "claim"),
                (CONTEXT, &ctx.0),
                (ITEM, &item.id.0),
                (ATTEMPT, &attempt_s),
                (LEASE, lease),
                (DEADLINE, &deadline_s),
                (BASE, &base_s),
            ]),
            None,
            now,
        )?;
        let id = ClaimId(born.id);
        if !self.confirm(&id, lease)? {
            return Ok(None); // lost a race for this attempt
        }
        Ok(Some(Claim {
            id,
            context: ctx.clone(),
            item,
            attempt,
            lease: lease.to_owned(),
            deadline,
            base,
        }))
    }

    /// Submit the work for a live claim: the head is superseded by
    /// `submission.head`, the log entry is stored, and the claim is settled.
    pub fn submit(
        &self,
        claim: &ClaimId,
        submission: &Submission,
        now: Now,
    ) -> Result<Submitted, Error> {
        self.submit_checked(None, claim, submission, now)
    }

    fn valid_transcript_spans(
        &self,
        view: &View,
        ctx: &ContextId,
        submission: &Submission,
    ) -> Result<std::collections::HashSet<String>, Error> {
        let mut valid = std::collections::HashSet::new();
        for evidence in submission
            .established
            .iter()
            .flat_map(|line| line.evidence.iter())
            .map(|e| normalize(e))
        {
            let Some((id, first, last)) = transcript_span(&evidence) else {
                continue;
            };
            let Some(event) = view.first_event(id) else {
                continue;
            };
            if field(event, KIND) != "transcript-distilled" || field(event, CONTEXT) != ctx.0 {
                continue;
            }
            let lines = self.read(&event.version)?.lines().count();
            if first > 0 && first <= last && last <= lines {
                valid.insert(evidence);
            }
        }
        Ok(valid)
    }

    // implements: 8c1fc5e54c5e48bb4086bd6b27a2d09bf41e100de7c743c6b04fd44b48af3d54
    fn submit_checked(
        &self,
        lease: Option<&str>,
        claim: &ClaimId,
        submission: &Submission,
        now: Now,
    ) -> Result<Submitted, Error> {
        self.sync(true)?;
        let view = self.view()?;
        let claim_event = view.live_claim(claim, now)?;
        held_by_lease(claim_event, claim, lease)?;
        let ctx = ContextId(field(claim_event, CONTEXT).to_owned());
        let item = field(claim_event, ITEM).to_owned();

        // A check closes with a verdict; nothing else takes one.
        // implements: c11043084f97c61ff3f41e4d07fb2361aa871213021e9c15d0e4cee37c99bde1
        let item_event = view
            .first_event(&item)
            .ok_or_else(|| Error::UnknownClaim(claim.0.clone()))?;
        let is_check = field(item_event, CHECK) == "true";
        match (&submission.check, is_check) {
            (None, true) => return Err(Error::CheckNeedsVerdict(claim.0.clone())),
            (Some(_), false) => return Err(Error::NotACheck(claim.0.clone())),
            (Some(close), true) => {
                if close.note.trim().is_empty() {
                    return Err(Error::InvalidCheck(
                        "a verdict needs a note: say what was seen".into(),
                    ));
                }
                if let crate::CheckVerdict::Snooze { until } = close.verdict
                    && until <= now
                {
                    return Err(Error::InvalidCheck(format!(
                        "a snooze looks again later: {until} is not after now ({now})"
                    )));
                }
            }
            (None, false) => {}
        }
        let snoozed = self.item_of(item_event)?;
        let blocked = !submission.blocked_on.is_empty();
        if blocked && is_check {
            return Err(Error::InvalidCheck(
                "a check closes with a verdict, not a blocked submission".into(),
            ));
        }
        view.validate_dependencies(&ctx, &submission.blocked_on, Some(&item))?;

        let tips = view.tips(&ctx)?;
        let current: Vec<String> = tips.iter().map(|e| e.version.clone()).collect();
        let head_version = if blocked {
            current
                .first()
                .cloned()
                .ok_or_else(|| Error::Kinora("a live context has no head".into()))?
        } else {
            // The new head must build on every current tip, closing any fork.
            let mut base = submission
                .base
                .clone()
                .unwrap_or_else(|| base_of(claim_event));
            base.sort();
            let mut now_sorted = current.clone();
            now_sorted.sort();
            // A claim taken before claims recorded their base has none.
            if !base.is_empty() && base != now_sorted {
                return Err(Error::HeadMoved {
                    claim: claim.0.clone(),
                    current,
                });
            }
            let unchanged = match tips.as_slice() {
                [only] if self.head_of(only)?.body == submission.head => Some(only.version.clone()),
                _ => None,
            };
            match unchanged {
                Some(version) => version,
                None => {
                    self.put(
                        "markdown",
                        head_content(&claim.0, &submission.head),
                        meta([(KIND, "head"), (CLAIM, &claim.0)]),
                        Some((ctx.0.clone(), current)),
                        now,
                    )?
                    .hash
                }
            }
        };

        self.cache_cited(&view, &ctx, submission, now)?;
        let view = self.view()?;
        let transcript_spans = self.valid_transcript_spans(&view, &ctx, submission)?;
        let checked = view.check_evidence(&ctx, submission, &transcript_spans);
        let seq = (view.of_kind_in("submission", &ctx).len() + 1).to_string();
        let mut content = format!(
            "<!-- kudo submission {} -->\n{}",
            claim.0,
            render(submission, &checked, &head_version)
        );
        let verdict = submission.check.as_ref().map(|close| match close.verdict {
            crate::CheckVerdict::Pass => "pass".to_owned(),
            crate::CheckVerdict::Fail => "fail".to_owned(),
            crate::CheckVerdict::Snooze { until } => format!("snooze until {}", ts(until)),
        });
        if let (Some(close), Some(verdict)) = (&submission.check, &verdict) {
            content.push_str(&format!(
                "\n## Check\n\nverdict: {verdict}\nnote: {}\n",
                one_line(&close.note)
            ));
        }
        if blocked {
            content.push_str(&format!(
                "\n## Blocked\n\nwaiting on: {}\n",
                submission
                    .blocked_on
                    .iter()
                    .map(|id| id.0.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let cited = format_styx_list(checked.kinos());
        let mut metadata = meta([
            (KIND, "submission"),
            (CONTEXT, &ctx.0),
            (ITEM, &item),
            (CLAIM, &claim.0),
            (SEQ, &seq),
            (HEAD, &head_version),
            (EVIDENCE, &cited),
        ]);
        if let Some(verdict) = &verdict {
            metadata.insert(VERDICT.to_owned(), verdict.clone());
        }
        if blocked {
            metadata.insert(
                BLOCKED_ON.to_owned(),
                format_styx_list(submission.blocked_on.iter().map(|id| id.0.as_str())),
            );
        }
        metadata.insert(DOWNGRADED.to_owned(), checked.downgraded.len().to_string());
        let born = self.put("markdown", content.into_bytes(), metadata, None, now)?;
        // A snooze looks again later: the same check, due then — queued
        // before the claim settles, so a failed write leaves the claim live
        // to submit again, never a closed check with nothing after it. A retry
        // finds the successor already there and queues no second one.
        let requeued = match submission.check.as_ref().map(|c| c.verdict) {
            Some(crate::CheckVerdict::Snooze { until }) => {
                let view = self.view()?;
                let existing = view
                    .of_kind_in("item", &ctx)
                    .into_iter()
                    .filter(|e| field(e, SNOOZED_FROM) == snoozed.id.0)
                    .min_by(|a, b| a.version.cmp(&b.version))
                    .map(|e| ItemId(e.id.clone()));
                match existing {
                    Some(id) => Some(id),
                    None => Some(self.enqueue_item(
                        &ctx,
                        &snoozed.ask,
                        NewItem {
                            due: Some(until),
                            check: snoozed.check.as_ref(),
                            snoozed_from: Some(&snoozed.id),
                            after: &[],
                        },
                        now,
                    )?),
                }
            }
            _ => None,
        };
        self.settle(
            &ctx,
            claim,
            &item,
            if blocked { BLOCKED } else { SUBMITTED },
            &submission.blocked_on,
            now,
        )?;
        Ok(Submitted {
            id: SubmissionId(born.id),
            downgraded: checked.downgraded,
            unresolved: checked.unresolved,
            requeued,
        })
    }

    /// Give a live claim back: its item is ready again, as the next attempt.
    pub fn release(&self, claim: &ClaimId, now: Now) -> Result<(), Error> {
        self.release_checked(None, claim, now)
    }

    fn release_checked(&self, lease: Option<&str>, claim: &ClaimId, now: Now) -> Result<(), Error> {
        self.sync(true)?;
        let view = self.view()?;
        let claim_event = view.live_claim(claim, now)?;
        held_by_lease(claim_event, claim, lease)?;
        let ctx = ContextId(field(claim_event, CONTEXT).to_owned());
        let item = field(claim_event, ITEM).to_owned();
        self.settle(&ctx, claim, &item, RELEASED, &[], now)
    }

    /// The lease a claim was taken by.
    pub fn claim_lease(&self, claim: &ClaimId) -> Result<String, Error> {
        let view = self.view()?;
        view.claim_birth_of(&claim.0)
            .map(|e| field(e, LEASE).to_owned())
            .ok_or_else(|| Error::UnknownClaim(claim.0.clone()))
    }

    /// The live claim `lease` holds under the context, if any.
    pub fn held_by(&self, ctx: &ContextId, lease: &str, now: Now) -> Result<Option<Claim>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let held = view
            .claims_in(ctx)
            .into_iter()
            .filter(|e| field(e, LEASE) == lease)
            .find(|e| view.live_claim(&ClaimId(e.id.clone()), now).is_ok());
        let Some(claim) = held else {
            return Ok(None);
        };
        let item = view
            .birth_of(field(claim, ITEM))
            .ok_or_else(|| Error::Kinora(format!("claim {} names a missing item", claim.id)))?;
        Ok(Some(Claim {
            id: ClaimId(claim.id.clone()),
            context: ctx.clone(),
            item: self.item_of(item)?,
            attempt: field(claim, ATTEMPT).parse().unwrap_or(1),
            lease: lease.to_owned(),
            deadline: deadline_of(claim),
            base: base_of(claim),
        }))
    }

    /// The dogfood measures for one context, derived from its existing records.
    // implements: 94d1e02f634b9ddb6affcbf9079e5ca6467f286ec501de792189f6bf42e40da5
    pub fn measures(&self, ctx: &ContextId) -> Result<crate::ContextMeasures, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut out = crate::ContextMeasures {
            completed: self.submitted_count(ctx)?,
            inbox_entries: view.of_kind_in("inbox", ctx).len(),
            ..Default::default()
        };
        let mut ends = BTreeMap::<String, usize>::new();
        let mut downgrades_known = true;
        for entry in self.trace(ctx)? {
            match entry.event {
                TraceEvent::LeaseStart => out.leases += 1,
                TraceEvent::Handoff(_) | TraceEvent::Pull(_) => out.claims += 1,
                TraceEvent::Submit { .. } => out.submit_attempts += 1,
                TraceEvent::Release(_) => out.releases += 1,
                TraceEvent::LeaseEnd(why) => *ends.entry(why).or_default() += 1,
                _ => {}
            }
        }
        out.blocked = out.submit_attempts.saturating_sub(out.completed);
        out.reclaims = view
            .of_kind_in("claim", ctx)
            .into_iter()
            .filter(|claim| field(claim, ATTEMPT).parse::<u32>().unwrap_or(1) > 1)
            .count();
        out.downgraded_submissions = Some(0);
        for submission in view.of_kind_in("submission", ctx) {
            let Ok(count) = field(submission, DOWNGRADED).parse::<usize>() else {
                downgrades_known = false;
                continue;
            };
            if count > 0 {
                *out.downgraded_submissions.get_or_insert(0) += 1;
            }
        }
        if !downgrades_known {
            out.downgraded_submissions = None;
        }
        out.lease_ends = ends.into_iter().collect();
        Ok(out)
    }

    /// File a completed session's raw transcript and its deterministic distillation.
    // implements: 0139122baa08b2f39720a8b6fb15e848c96ca7fb8ccdd6056ae9e2287e0397ea
    pub fn file_transcript(
        &self,
        ctx: &ContextId,
        lease: &str,
        raw: &[u8],
        distilled: &str,
        now: Now,
    ) -> Result<crate::TranscriptIds, Error> {
        self.view()?.require_context(ctx)?;
        let raw = self.put(
            "text",
            raw.to_vec(),
            meta([(KIND, "transcript-raw"), (CONTEXT, &ctx.0), (LEASE, lease)]),
            None,
            now,
        )?;
        let distilled = self.put(
            "text",
            distilled.as_bytes().to_vec(),
            meta([
                (KIND, "transcript-distilled"),
                (CONTEXT, &ctx.0),
                (LEASE, lease),
                (DERIVED_FROM, &raw.id),
            ]),
            None,
            now,
        )?;
        Ok(crate::TranscriptIds {
            raw: raw.id,
            distilled: distilled.id,
        })
    }

    /// The session's raw/distilled record pairs, oldest first.
    pub fn transcripts(
        &self,
        ctx: &ContextId,
        lease: &str,
    ) -> Result<Vec<crate::TranscriptIds>, Error> {
        let view = self.view()?;
        let mut raw: Vec<&IndexedEvent> = view
            .of_kind_in("transcript-raw", ctx)
            .into_iter()
            .filter(|event| field(event, LEASE) == lease)
            .collect();
        raw.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        raw.into_iter()
            .map(|raw| {
                let distilled = view
                    .of_kind_in("transcript-distilled", ctx)
                    .into_iter()
                    .find(|event| field(event, DERIVED_FROM) == raw.id)
                    .map(|event| event.id.clone())
                    .ok_or_else(|| {
                        Error::Kinora(format!("transcript {} has no distillation", raw.id))
                    })?;
                Ok(crate::TranscriptIds {
                    raw: raw.id.clone(),
                    distilled,
                })
            })
            .collect()
    }

    pub fn transcript(&self, id: &str) -> Result<String, Error> {
        let view = self.view()?;
        let event = view
            .first_event(id)
            .ok_or_else(|| Error::Kinora(format!("no transcript {id}")))?;
        self.read(&event.version)
    }

    /// Park one external MCP call for a single-use verdict.
    // implements: 53544d31b7dbadd28d6f2b3e9de57b79cb6cdf089069f2062418879f4d3621de@fdae3bbd25e0ab56206b07c5d58d6b105f7a32fa28ba95b81e635252c3295ef2
    pub fn request_mcp(
        &self,
        ctx: &ContextId,
        lease: &str,
        tool: &str,
        arguments: &str,
        now: Now,
    ) -> Result<crate::McpRequest, Error> {
        if tool.trim().is_empty() {
            return Err(Error::InvalidApproval("the tool name is empty".into()));
        }
        serde_json::from_str::<serde_json::Value>(arguments)
            .map_err(|e| Error::InvalidApproval(format!("arguments are not JSON: {e}")))?;
        self.view()?.require_context(ctx)?;
        let deadline = now
            .checked_add(crate::MCP_APPROVAL_TIMEOUT)
            .ok_or_else(|| Error::InvalidApproval("the deadline overflows".into()))?;
        let content = format!("<!-- kudo mcp request {} -->\n{arguments}", nonce()?);
        let born = self.put(
            "text",
            content.into_bytes(),
            meta([
                (KIND, "mcp-request"),
                (CONTEXT, &ctx.0),
                (LEASE, lease),
                (TOOL, tool),
                (DEADLINE, &deadline.to_string()),
            ]),
            None,
            now,
        )?;
        Ok(crate::McpRequest {
            id: born.id,
            context: ctx.clone(),
            lease: lease.to_owned(),
            tool: tool.to_owned(),
            arguments: arguments.to_owned(),
            deadline,
        })
    }

    /// Every unexpired, unanswered MCP request, oldest first.
    pub fn pending_mcp(&self, now: Now) -> Result<Vec<crate::McpRequest>, Error> {
        let view = self.view()?;
        let mut requests = view
            .all_mcp_requests()
            .into_iter()
            .filter(|event| deadline_of(event) > now)
            .filter(|event| view.mcp_verdict(&event.id).is_none())
            .map(|event| self.mcp_request(event))
            .collect::<Result<Vec<_>, _>>()?;
        requests.sort_by(|a, b| a.deadline.cmp(&b.deadline).then_with(|| a.id.cmp(&b.id)));
        Ok(requests)
    }

    /// The verdict on one live request; `None` while waiting or after expiry.
    pub fn mcp_verdict(
        &self,
        ctx: &ContextId,
        request: &str,
        now: Now,
    ) -> Result<Option<crate::McpVerdict>, Error> {
        let view = self.view()?;
        let event = view.mcp_request(ctx, request)?;
        if deadline_of(event) <= now {
            return Ok(None);
        }
        Ok(view.mcp_verdict(request))
    }

    /// Allow or deny one request once; late and repeated verdicts are refused.
    pub fn decide_mcp(
        &self,
        ctx: &ContextId,
        request: &str,
        verdict: crate::McpVerdict,
        now: Now,
    ) -> Result<(), Error> {
        self.sync(true)?;
        let view = self.view()?;
        let event = view.mcp_request(ctx, request)?;
        if deadline_of(event) <= now {
            return Err(Error::InvalidApproval("the request has expired".into()));
        }
        if view.mcp_verdict(request).is_some() {
            return Err(Error::InvalidApproval(
                "the request already has a verdict".into(),
            ));
        }
        let verdict = match verdict {
            crate::McpVerdict::Allow => "allow",
            crate::McpVerdict::Deny => "deny",
        };
        self.put(
            "text",
            format!("kudo mcp verdict\nrequest: {request}\nverdict: {verdict}\n").into_bytes(),
            meta([
                (KIND, "mcp-verdict"),
                (CONTEXT, &ctx.0),
                (REQUEST, request),
                (VERDICT, verdict),
            ]),
            None,
            now,
        )?;
        Ok(())
    }

    /// File a rough edge under the context: one line, an optional body, and
    /// the lease that filed it.
    pub fn file_inbox(
        &self,
        ctx: &ContextId,
        lease: &str,
        line: &str,
        body: Option<&str>,
        now: Now,
    ) -> Result<String, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let seq = (view.of_kind_in("inbox", ctx).len() + 1).to_string();
        let mut content = format!("<!-- kudo inbox {} #{seq} -->\n# {}\n", ctx.0, line.trim());
        if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
            content.push('\n');
            content.push_str(body.trim_end());
            content.push('\n');
        }
        let born = self.put(
            "markdown",
            content.into_bytes(),
            meta([
                (KIND, "inbox"),
                (CONTEXT, &ctx.0),
                (LEASE, lease),
                (SEQ, &seq),
            ]),
            None,
            now,
        )?;
        Ok(born.id)
    }

    /// The context's inbox, oldest first.
    pub fn inbox(&self, ctx: &ContextId) -> Result<Vec<InboxEntry>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut entries = view.of_kind_in("inbox", ctx);
        entries.sort_by_key(|e| seq_of(e));
        entries
            .into_iter()
            .map(|e| {
                let text = strip_marker(&self.read(&e.version)?);
                let (first, rest) = text.split_once('\n').unwrap_or((&text, ""));
                let body = rest.trim();
                Ok(InboxEntry {
                    line: first.trim_start_matches("# ").to_owned(),
                    body: (!body.is_empty()).then(|| body.to_owned()),
                    lease: field(e, LEASE).to_owned(),
                })
            })
            .collect()
    }

    /// The context's log: its submissions' entries, oldest first.
    pub fn log(&self, ctx: &ContextId) -> Result<Vec<String>, Error> {
        let view = self.view()?;
        view.require_context(ctx)?;
        let mut subs = view.of_kind_in("submission", ctx);
        subs.sort_by_key(|e| seq_of(e));
        subs.into_iter()
            .map(|e| Ok(strip_marker(&self.read(&e.version)?)))
            .collect()
    }

    /// Whether `lease` holds the claim. Two pulls racing for the same attempt
    /// both write it — the same id, two births; the birth with the smallest
    /// lease wins, and the loser must back off.
    pub(crate) fn confirm(&self, claim: &ClaimId, lease: &str) -> Result<bool, Error> {
        // The other machine's birth of this claim may have reached the
        // mirror while this one wrote its own.
        self.sync(true)?;
        let view = self.view()?;
        let holder = view.claim_birth_of(&claim.0);
        Ok(holder.is_some_and(|e| field(e, LEASE) == lease))
    }

    fn settle(
        &self,
        ctx: &ContextId,
        claim: &ClaimId,
        item: &str,
        outcome: &str,
        blocked_on: &[ItemId],
        now: Now,
    ) -> Result<(), Error> {
        let content = format!("kudo settle\nclaim: {}\noutcome: {outcome}\n", claim.0);
        let mut metadata = meta([
            (KIND, "settle"),
            (CONTEXT, &ctx.0),
            (CLAIM, &claim.0),
            (ITEM, item),
            (OUTCOME, outcome),
        ]);
        if !blocked_on.is_empty() {
            metadata.insert(
                BLOCKED_ON.to_owned(),
                format_styx_list(blocked_on.iter().map(|id| id.0.as_str())),
            );
        }
        self.put("text", content.into_bytes(), metadata, None, now)?;
        Ok(())
    }

    /// Store one kino: a birth when `version_of` is `None`, else a version of
    /// that identity with the given parents.
    fn put(
        &self,
        kind: &str,
        content: Vec<u8>,
        metadata: BTreeMap<String, String>,
        version_of: Option<(String, Vec<String>)>,
        now: Now,
    ) -> Result<Event, Error> {
        let (id, parents) = match version_of {
            Some((id, parents)) => (Some(id), parents),
            None => (None, Vec::new()),
        };
        let stored = store_kino(
            &self.kinora,
            StoreKinoParams {
                kind: kind.to_owned(),
                content,
                author: "kudo".to_owned(),
                provenance: "kudo-context".to_owned(),
                ts: ts(now),
                metadata,
                id,
                parents,
            },
        )
        .map_err(kin)?;
        self.push_now()?;
        Ok(stored.event)
    }

    fn read(&self, hash: &str) -> Result<String, Error> {
        let hash: Hash = hash.parse().map_err(kin)?;
        let bytes = ContentStore::new(&self.kinora).read(&hash).map_err(kin)?;
        String::from_utf8(bytes).map_err(kin)
    }

    fn head_of(&self, event: &IndexedEvent) -> Result<Head, Error> {
        self.head_version(&event.version)
    }

    fn mcp_request(&self, event: &IndexedEvent) -> Result<crate::McpRequest, Error> {
        Ok(crate::McpRequest {
            id: event.id.clone(),
            context: ContextId(field(event, CONTEXT).to_owned()),
            lease: field(event, LEASE).to_owned(),
            tool: field(event, TOOL).to_owned(),
            arguments: strip_marker(&self.read(&event.version)?),
            deadline: deadline_of(event),
        })
    }

    fn item_of(&self, event: &IndexedEvent) -> Result<Item, Error> {
        Ok(Item {
            id: ItemId(event.id.clone()),
            seq: seq_of(event),
            ask: strip_marker(&self.read(&event.version)?),
            due: due_of(event),
            after: split_ids(field(event, AFTER))
                .into_iter()
                .map(|id| ItemId(id.to_owned()))
                .collect(),
            check: (field(event, CHECK) == "true").then(|| crate::Check {
                what: String::new(),
                pass: field(event, CHECK_PASS).to_owned(),
                window: field(event, CHECK_WINDOW).to_owned(),
            }),
            snoozed_from: Some(field(event, SNOOZED_FROM))
                .filter(|s| !s.is_empty())
                .map(|s| ItemId(s.to_owned())),
        })
        .map(|mut item: Item| {
            if let Some(check) = &mut item.check {
                check.what = item.ask.clone();
            }
            item
        })
    }

    fn view(&self) -> Result<View, Error> {
        // Lock order: `sync()` acquires and releases `sync_state`, then we
        // compute the fingerprint OUTSIDE `self.index` and only hold the index
        // mutex to compare and swap `Arc<Index>`.
        self.sync(false)?;
        let fp = StoreFingerprint::compute(&self.kinora).map_err(kin)?;
        {
            let guard = self
                .index
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.as_ref()
                && existing.matches_fingerprint(fp)
            {
                return Ok(View {
                    index: Arc::clone(existing),
                });
            }
        }
        let loaded = Arc::new(Index::load(&self.kinora, index_options()).map_err(kin)?);
        let mut guard = self
            .index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(Arc::clone(&loaded));
        Ok(View { index: loaded })
    }
}

const KUDO_SCHEMA_NAME: &str = "kudo-schema";

/// Canonical `kudo::*` schema document persisted as a `kind = "schema"` kino
/// (RFC-0007 Phase 3).
fn kudo_schema_doc() -> SchemaDoc {
    SchemaDoc {
        namespace: "kudo".to_owned(),
        keys: BTreeMap::from([
            ("kind".into(), "string".into()),
            ("context".into(), "ref".into()),
            ("item".into(), "ref".into()),
            ("claim".into(), "ref".into()),
            ("origin_id".into(), "ref".into()),
            ("submission".into(), "ref".into()),
            ("snoozed_from".into(), "ref".into()),
            ("request".into(), "ref".into()),
            ("derived-from".into(), "ref".into()),
            ("after".into(), "list<ref>".into()),
            ("blocked_on".into(), "list<ref>".into()),
            ("evidence".into(), "list<ref>".into()),
            ("due".into(), "time".into()),
            ("attempt".into(), "int".into()),
            ("seq".into(), "int".into()),
            ("check".into(), "bool".into()),
            ("archived".into(), "bool".into()),
            ("downgraded".into(), "int".into()),
        ]),
    }
}

/// Converge the `kudo` schema kino. Known schema bytes are a no-op even when
/// they are not the current head; unseen bytes extend the newest lineage.
// implements: e570eda63d70b4ffd6345a026ed1ffa38771eed1378808a9d1bd99ae9b2c36be@e570eda63d70b4ffd6345a026ed1ffa38771eed1378808a9d1bd99ae9b2c36be
// task: 1e71785baf52b8d311d302b3239b2fa6bad73c7436e71802b5c1e7b675934b6e@3b598f8547b4c1cbd3c5895094a23612949fed5825b35b79cce72ca8a8dc8a80
fn ensure_kudo_schema(kinora: &Path) -> Result<(), Error> {
    ensure_schema_doc(kinora, kudo_schema_doc())
}

fn ensure_schema_doc(kinora: &Path, doc: SchemaDoc) -> Result<(), Error> {
    let content = doc.to_styx().map_err(kin)?.into_bytes();
    let content_hash = Hash::of_content(&content).as_hex().to_owned();
    let metadata = BTreeMap::from([("name".to_owned(), KUDO_SCHEMA_NAME.to_owned())]);
    let resolver = Resolver::load(kinora).map_err(kin)?;
    let mut selected: Option<(Event, String, Vec<Event>)> = None;

    for identity in resolver.identities().values() {
        let events: Vec<Event> = identity
            .events
            .iter()
            .filter(|event| {
                event.kind == SCHEMA_KIND
                    && event.metadata.get("name").map(String::as_str) == Some(KUDO_SCHEMA_NAME)
            })
            .cloned()
            .collect();
        let Some(latest) = events.iter().max_by(|a, b| {
            a.ts.cmp(&b.ts)
                .then_with(|| a.hash.cmp(&b.hash))
                .then_with(|| a.parents.cmp(&b.parents))
        }) else {
            continue;
        };
        let replace = selected.as_ref().is_none_or(|(current, id, _)| {
            (
                latest.ts.as_str(),
                latest.hash.as_str(),
                identity.id.as_str(),
            ) > (current.ts.as_str(), current.hash.as_str(), id.as_str())
        });
        if replace {
            selected = Some((latest.clone(), identity.id.clone(), events));
        }
    }

    let Some((latest, id, events)) = selected else {
        store_kino(
            kinora,
            StoreKinoParams {
                kind: SCHEMA_KIND.to_owned(),
                content,
                author: "kudo".to_owned(),
                provenance: "kudo-context:schema".to_owned(),
                ts: jiff::Timestamp::now().to_string(),
                metadata,
                id: None,
                parents: vec![],
            },
        )
        .map_err(kin)?;
        return Ok(());
    };
    if events.iter().any(|event| {
        event.hash == content_hash && event.kind == SCHEMA_KIND && event.metadata == metadata
    }) {
        return Ok(());
    }
    if id == content_hash {
        return Ok(());
    }

    store_kino(
        kinora,
        StoreKinoParams {
            kind: SCHEMA_KIND.to_owned(),
            content,
            author: "kudo".to_owned(),
            provenance: "kudo-context:schema".to_owned(),
            ts: jiff::Timestamp::now().to_string(),
            metadata,
            id: Some(id),
            parents: vec![latest.hash],
        },
    )
    .map_err(kin)?;
    Ok(())
}

/// Fallback programmatic key-type declarations matching `kudo_schema_doc()`.
/// Persisted schema kinos take precedence during `Index::load`; these stay as
/// a fallback for stores that have not yet written the schema kino.
fn index_options() -> IndexOptions {
    let mut opts = IndexOptions::default().with_content_refs(false);
    let doc = kudo_schema_doc();
    for (local_key, ty_str) in &doc.keys {
        if let Some(kt) = KeyType::from_type_name(ty_str) {
            opts = opts.with_key_type(doc.full_key(local_key), kt);
        }
    }
    opts
}

/// Snapshot view backed by the fingerprint-checked `kinora_index::Index`.
struct View {
    index: Arc<Index>,
}

impl View {
    fn contains_id(&self, id: &str) -> bool {
        self.index.contains_id(id)
    }

    fn holds(&self, id_or_version: &str) -> bool {
        self.index.contains_id(id_or_version) || self.index.contains_version(id_or_version)
    }

    fn first_event(&self, id: &str) -> Option<&IndexedEvent> {
        self.index
            .birth(id)
            .into_iter()
            .next()
            .or_else(|| self.index.versions(id).into_iter().next())
    }

    fn birth_of(&self, id: &str) -> Option<&IndexedEvent> {
        self.index.birth(id).into_iter().next()
    }

    fn claim_birth_of(&self, claim_id: &str) -> Option<&IndexedEvent> {
        let births = self.index.birth(claim_id);
        claim_birth(&births)
    }

    fn version_of(&self, id: &str, version: &str) -> Option<&IndexedEvent> {
        self.index.version(id, version).into_iter().next()
    }

    fn context_ids_with_prefix(&self, prefix: &str) -> Vec<String> {
        self.index
            .id_prefix(prefix)
            .into_iter()
            .filter(|id| {
                self.index
                    .birth(id)
                    .into_iter()
                    .any(|e| field(e, KIND) == "context")
            })
            .collect()
    }

    /// The birth event of each write-once kino of `kind` under `ctx`.
    fn of_kind_in(&self, kind: &str, ctx: &ContextId) -> Vec<&IndexedEvent> {
        let pred = Pred::and(vec![
            Pred::eq(KIND, kind),
            Pred::eq(CONTEXT, ctx.0.as_str()),
        ]);
        self.index
            .query(&pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| m.matched_events.first().and_then(|eh| self.index.event(eh)))
            .collect()
    }

    /// Winning claim birth of every claim under `ctx`.
    fn claims_in(&self, ctx: &ContextId) -> Vec<&IndexedEvent> {
        let pred = Pred::and(vec![
            Pred::eq(KIND, "claim"),
            Pred::eq(CONTEXT, ctx.0.as_str()),
        ]);
        self.index
            .query(&pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| self.claim_birth_of(&m.id))
            .collect()
    }

    fn all_mcp_requests(&self) -> Vec<&IndexedEvent> {
        let pred = Pred::eq(KIND, "mcp-request");
        self.index
            .query(&pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| m.matched_events.first().and_then(|eh| self.index.event(eh)))
            .collect()
    }

    /// The card (birth event) of every context.
    fn cards(&self) -> Vec<&IndexedEvent> {
        let pred = Pred::eq(KIND, "context");
        self.index
            .query(&pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| m.matched_events.first().and_then(|eh| self.index.event(eh)))
            .collect()
    }

    fn require_context(&self, ctx: &ContextId) -> Result<(), Error> {
        if self
            .index
            .birth(&ctx.0)
            .into_iter()
            .any(|card| field(card, KIND) == "context")
        {
            Ok(())
        } else {
            Err(Error::UnknownContext(ctx.0.clone()))
        }
    }

    fn is_archived_id(&self, id: &str) -> bool {
        let ctx = ContextId(id.to_owned());
        self.of_kind_in("archive", &ctx)
            .into_iter()
            .max_by(|a, b| {
                (seq_of(a), a.ts.as_str(), a.id.as_str()).cmp(&(
                    seq_of(b),
                    b.ts.as_str(),
                    b.id.as_str(),
                ))
            })
            .is_some_and(|event| field(event, ARCHIVED) == "true")
    }

    /// The head versions of a context, oldest first (the card excluded).
    fn head_chain(&self, ctx: &ContextId) -> Result<Vec<&IndexedEvent>, Error> {
        self.require_context(ctx)?;
        let events = self.index.versions(&ctx.0);
        let by_hash: HashMap<&str, &IndexedEvent> = events
            .into_iter()
            .map(|e| (e.version.as_str(), e))
            .collect();
        // On a fork, follow the newest tip; a merge's first parent is the
        // newest tip it closed.
        let mut chain = Vec::new();
        let mut cursor = self.tips(ctx)?.first().copied();
        while let Some(e) = cursor {
            if e.parents.is_empty() {
                break; // the card
            }
            chain.push(e);
            cursor = e
                .parents
                .first()
                .and_then(|p| by_hash.get(p.as_str()).copied());
        }
        chain.reverse();
        Ok(chain)
    }

    /// Every id that can back a fact under `ctx`: kinos it cached from a
    /// declared repo's ledger (by their own id and their origin's) and its
    /// earlier submissions. The queue's own records — contexts, heads, items,
    /// claims, settles, repos, inbox lines — back nothing, and nothing of
    /// another context counts.
    fn known(&self, ctx: &ContextId) -> std::collections::HashSet<&str> {
        let pred = Pred::eq(CONTEXT, ctx.0.as_str());
        let mut out = std::collections::HashSet::new();
        for m in self.index.query(&pred, PredScope::Birth) {
            let births = self.index.birth(&m.id);
            let eligible = births.iter().any(|b| {
                field(b, CONTEXT) == ctx.0
                    && (matches!(field(b, KIND), "cite" | "submission")
                        // The loop's own records of what ran.
                        // implements: 6061a14e7f9b9eb2c7a3bbc0f5ff4f3778ceb08d71d46f8de4515f62ef3a2a0b@fdf56a326ad7b945b7ee31bb9503ee3365f629c5bf46347c3a8c970398fa65bd
                        || (field(b, KIND) == "trace"
                            && matches!(field(b, EVENT), "tool-call" | "job-start" | "job")))
            });
            if !eligible {
                continue;
            }
            for e in self.index.versions(&m.id) {
                out.insert(e.id.as_str());
                out.insert(e.version.as_str());
                if field(e, KIND) == "cite" && field(e, CONTEXT) == ctx.0 {
                    out.insert(field(e, ORIGIN_ID));
                }
            }
        }
        out
    }

    /// Whether `id` is a kino some context cached from a repo ledger — the
    /// only store-held id another context may cache again for itself.
    fn cited_elsewhere(&self, id: &str) -> bool {
        if self
            .index
            .versions(id)
            .into_iter()
            .any(|e| field(e, KIND) == "cite")
        {
            return true;
        }
        self.index
            .edges_to(id, Some(EdgeSource::Metadata), Some(ORIGIN_ID))
            .into_iter()
            .any(|edge| {
                self.index
                    .versions(&edge.from_id)
                    .into_iter()
                    .any(|e| field(e, KIND) == "cite" && field(e, ORIGIN_ID) == id)
            })
    }

    /// Sort a submission's established lines by whether their evidence
    /// resolves: a kino id this store holds (or cached from a declared repo's
    /// ledger), or a URL.
    fn check_evidence(
        &self,
        ctx: &ContextId,
        submission: &Submission,
        transcript_spans: &std::collections::HashSet<String>,
    ) -> Checked {
        let known = self.known(ctx);
        let mut checked = Checked::default();
        for line in &submission.established {
            let claim = one_line(&line.claim);
            if claim.is_empty() {
                continue;
            }
            let mut evidence: Vec<String> = Vec::new();
            for e in line.evidence.iter().map(|e| normalize(e)) {
                if !e.is_empty() && !evidence.contains(&e) {
                    evidence.push(e);
                }
            }
            let (good, bad): (Vec<String>, Vec<String>) = evidence.into_iter().partition(|e| {
                is_url(e) || known.contains(e.as_str()) || transcript_spans.contains(e)
            });
            for e in bad {
                if !checked.unresolved.contains(&e) {
                    checked.unresolved.push(e);
                }
            }
            if good.is_empty() {
                checked.downgraded.push(claim);
            } else {
                checked.established.push((claim, good));
            }
        }
        checked
    }

    /// The head versions nothing supersedes, newest first: one, unless two
    /// submits raced.
    fn tips(&self, ctx: &ContextId) -> Result<Vec<&IndexedEvent>, Error> {
        self.require_context(ctx)?;
        Ok(self.tips_of(&ctx.0))
    }

    /// The versions of an identity nothing supersedes, newest first.
    fn tips_of(&self, id: &str) -> Vec<&IndexedEvent> {
        let mut tips = self.index.tips(id);
        tips.dedup_by(|a, b| a.version == b.version);
        tips
    }

    /// Claims on an item, as (claim birth event, its settle outcome if any).
    fn claims_on<'a>(&'a self, item: &str) -> Vec<(&'a IndexedEvent, Option<&'a str>)> {
        let settle_pred = Pred::and(vec![Pred::eq(KIND, "settle"), Pred::eq(ITEM, item)]);
        let settles: HashMap<&str, &str> = self
            .index
            .query(&settle_pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| m.matched_events.first().and_then(|eh| self.index.event(eh)))
            .map(|e| (field(e, CLAIM), field(e, OUTCOME)))
            .collect();
        let claim_pred = Pred::and(vec![Pred::eq(KIND, "claim"), Pred::eq(ITEM, item)]);
        self.index
            .query(&claim_pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| self.claim_birth_of(&m.id))
            .map(|e| (e, settles.get(e.id.as_str()).copied()))
            .collect()
    }

    fn mcp_request(&self, ctx: &ContextId, request: &str) -> Result<&IndexedEvent, Error> {
        let event = self
            .first_event(request)
            .ok_or_else(|| Error::InvalidApproval(format!("no request {request}")))?;
        if field(event, KIND) != "mcp-request" || field(event, CONTEXT) != ctx.0 {
            return Err(Error::InvalidApproval(format!(
                "{request} is not an MCP request in context {}",
                ctx.0
            )));
        }
        Ok(event)
    }

    fn mcp_verdict(&self, request: &str) -> Option<crate::McpVerdict> {
        let pred = Pred::and(vec![
            Pred::eq(KIND, "mcp-verdict"),
            Pred::eq(REQUEST, request),
        ]);
        let mut verdict = None;
        for m in self.index.query(&pred, PredScope::Birth) {
            let Some(event) = m.matched_events.first().and_then(|eh| self.index.event(eh)) else {
                continue;
            };
            match field(event, VERDICT) {
                "deny" => return Some(crate::McpVerdict::Deny),
                "allow" => verdict = Some(crate::McpVerdict::Allow),
                _ => {}
            }
        }
        verdict
    }

    fn validate_dependencies(
        &self,
        ctx: &ContextId,
        deps: &[ItemId],
        claimed: Option<&str>,
    ) -> Result<(), Error> {
        let mut seen = std::collections::HashSet::new();
        for dep in deps {
            if claimed == Some(dep.0.as_str()) {
                return Err(Error::InvalidDependency(
                    "an item cannot wait on itself".into(),
                ));
            }
            if !seen.insert(&dep.0) {
                return Err(Error::InvalidDependency(format!(
                    "{} is named more than once",
                    dep.0
                )));
            }
            let Some(event) = self.first_event(&dep.0) else {
                return Err(Error::InvalidDependency(format!("no item {}", dep.0)));
            };
            if field(event, KIND) != "item" || field(event, CONTEXT) != ctx.0 {
                return Err(Error::InvalidDependency(format!(
                    "{} is not an item in context {}",
                    dep.0, ctx.0
                )));
            }
        }
        Ok(())
    }

    fn waiting_on(&self, item: &IndexedEvent) -> Vec<String> {
        let mut deps: Vec<String> = split_ids(field(item, AFTER))
            .into_iter()
            .map(str::to_owned)
            .collect();
        let pred = Pred::and(vec![
            Pred::eq(KIND, "settle"),
            Pred::eq(ITEM, item.id.as_str()),
            Pred::eq(OUTCOME, BLOCKED),
        ]);
        for m in self.index.query(&pred, PredScope::Birth) {
            if let Some(event) = m.matched_events.first().and_then(|eh| self.index.event(eh)) {
                deps.extend(
                    split_ids(field(event, BLOCKED_ON))
                        .into_iter()
                        .map(str::to_owned),
                );
            }
        }
        deps
    }

    fn dependencies_met(&self, item: &IndexedEvent) -> bool {
        self.waiting_on(item).into_iter().all(|dep| {
            self.claims_on(&dep)
                .iter()
                .any(|(_, outcome)| *outcome == Some(SUBMITTED))
        })
    }

    /// The oldest ready item under `ctx` and the attempt its next claim takes.
    fn next_ready(&self, ctx: &ContextId, now: Now) -> Option<(&IndexedEvent, u32)> {
        self.ready(ctx, now).into_iter().next()
    }

    /// Every ready item under `ctx`, oldest first, with the attempt its next
    /// claim takes.
    fn ready(&self, ctx: &ContextId, now: Now) -> Vec<(&IndexedEvent, u32)> {
        let mut items: Vec<&IndexedEvent> = self
            .of_kind_in("item", ctx)
            .into_iter()
            // Not before its time (kudo::queue::due-items).
            .filter(|item| due_of(item).is_none_or(|due| due <= now))
            .filter(|item| self.dependencies_met(item))
            .filter(|item| self.first_successor(item))
            .collect();
        // What came due first goes first (it was scheduled); then items with
        // no due time, in order.
        items.sort_by_key(|e| (due_of(e).is_none(), due_of(e).unwrap_or(0), seq_of(e)));
        items
            .into_iter()
            .filter_map(|item| {
                let claims = self.claims_on(&item.id);
                let submitted = claims
                    .iter()
                    .any(|(_, outcome)| *outcome == Some(SUBMITTED));
                let held = claims
                    .iter()
                    .any(|(claim, outcome)| outcome.is_none() && deadline_of(claim) > now);
                let attempt = u32::try_from(claims.len())
                    .unwrap_or(u32::MAX)
                    .saturating_add(1);
                (!submitted && !held).then_some((item, attempt))
            })
            .collect()
    }

    /// Whether `item` is the one successor of the check it was snoozed from:
    /// two machines snoozing the same check during a partition may each
    /// queue one, and the lowest hash stands for both.
    fn first_successor(&self, item: &IndexedEvent) -> bool {
        let origin = field(item, SNOOZED_FROM);
        if origin.is_empty() {
            return true;
        }
        let pred = Pred::and(vec![Pred::eq(KIND, "item"), Pred::eq(SNOOZED_FROM, origin)]);
        self.index
            .query(&pred, PredScope::Birth)
            .into_iter()
            .filter_map(|m| m.matched_events.first().and_then(|eh| self.index.event(eh)))
            .all(|e| e.version >= item.version)
    }

    /// The claim's birth event, if it is still live at `now`.
    fn live_claim(&self, claim: &ClaimId, now: Now) -> Result<&IndexedEvent, Error> {
        let event = self
            .claim_birth_of(&claim.0)
            .ok_or_else(|| Error::UnknownClaim(claim.0.clone()))?;
        let settled = self
            .claims_on(field(event, ITEM))
            .iter()
            .any(|(c, outcome)| c.id == claim.0 && outcome.is_some());
        if settled {
            return Err(Error::ClaimSettled(claim.0.clone()));
        }
        if deadline_of(event) <= now {
            return Err(Error::ClaimExpired(claim.0.clone()));
        }
        Ok(event)
    }
}

/// A submission's established lines after the evidence check.
#[derive(Default)]
struct Checked {
    /// Lines kept as established, with the evidence that resolved.
    established: Vec<(String, Vec<String>)>,
    /// Lines moved to claimed: none of their evidence resolved.
    downgraded: Vec<String>,
    /// Evidence entries that did not resolve.
    unresolved: Vec<String>,
}

impl Checked {
    /// The kino ids cited as evidence that resolved (URLs left out).
    fn kinos(&self) -> Vec<&str> {
        let mut kinos: Vec<&str> = Vec::new();
        for e in self
            .established
            .iter()
            .flat_map(|(_, evidence)| evidence.iter().map(String::as_str))
        {
            if !is_url(e) && !kinos.contains(&e) {
                kinos.push(e);
            }
        }
        kinos
    }
}

/// A repo declaration that can stand: a plain name, a local or hub-qualified
/// node, and an absolute path.
// implements: b53b7abd832f2cd0e58e5084f5733af5d56f762c52cd6fd404913911920a6de9@c868baa4981cfe04640653e676360b77dd1a6a69c253a7b60da7a3d43b0b9605
fn validate(repo: &Repo) -> Result<(), Error> {
    if repo.name.is_empty()
        || repo
            .name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '@' | ':'))
    {
        return Err(Error::InvalidRepo(format!(
            "the name {:?} must be one word with no '@' or ':'",
            repo.name
        )));
    }
    let valid_node = !repo.node.is_empty()
        && repo.node.split("::").all(|part| {
            !part.is_empty()
                && !part
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '@' | ':'))
        });
    if !valid_node {
        return Err(Error::InvalidRepo(format!(
            "the node {:?} must be a local name or hub-qualified with '::'",
            repo.node
        )));
    }
    let Some(path) = repo.path.to_str() else {
        return Err(Error::InvalidRepo(format!(
            "the path {} is not UTF-8",
            repo.path.display()
        )));
    };
    if !repo.path.is_absolute() || path.contains('\n') {
        return Err(Error::InvalidRepo(format!(
            "the path {path:?} must be absolute"
        )));
    }
    Ok(())
}

/// Sixty-four hex digits: the shape of a kino id or version hash.
fn is_kino_id(evidence: &str) -> bool {
    evidence.len() == 64 && evidence.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An http(s) URL with a host, and no whitespace anywhere.
fn is_url(evidence: &str) -> bool {
    let rest = evidence
        .strip_prefix("https://")
        .or_else(|| evidence.strip_prefix("http://"));
    rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
        && !evidence.chars().any(char::is_whitespace)
}

/// An evidence entry as checked: trimmed, a `kino://` link reduced to its id,
/// an id lowercased.
fn transcript_span(evidence: &str) -> Option<(&str, usize, usize)> {
    let rest = evidence.strip_prefix("transcript:")?;
    let (id, range) = rest.rsplit_once(':')?;
    let (first, last) = range.split_once('-')?;
    if !is_kino_id(id) {
        return None;
    }
    Some((id, first.parse().ok()?, last.parse().ok()?))
}

fn normalize(evidence: &str) -> String {
    let e = evidence.trim();
    let e = e.strip_prefix("kino://").unwrap_or(e);
    if is_kino_id(e) {
        e.to_ascii_lowercase()
    } else {
        e.to_owned()
    }
}

/// Free text as one list item: internal line breaks collapse, so no item can
/// start a line of its own.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The worker's log as the body's lead: a line that would read as one of the
/// body's own markers (a heading, the head line) is escaped.
fn lead(log: &str) -> String {
    log.trim_end()
        .lines()
        .map(|line| {
            if line.starts_with('#') {
                format!("\\{line}")
            } else if line.starts_with("Head as left:") {
                format!(" {line}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A submission's body, in fixed sections so it reads cold.
fn render(submission: &Submission, checked: &Checked, head_version: &str) -> String {
    fn list(out: &mut String, heading: &str, lines: &[String]) {
        out.push_str(&format!("\n## {heading}\n\n"));
        if lines.is_empty() {
            out.push_str("- none\n");
        }
        for line in lines {
            out.push_str(&format!("- {line}\n"));
        }
    }
    let mut out = format!("{}\n", lead(&submission.log));
    let established: Vec<String> = checked
        .established
        .iter()
        .map(|(claim, evidence)| format!("{claim} (evidence: {})", evidence.join(", ")))
        .collect();
    list(&mut out, "Established", &established);
    let claimed: Vec<String> = checked
        .downgraded
        .iter()
        .map(|c| format!("{c} (no evidence that resolved)"))
        .chain(submission.claimed.iter().map(|c| one_line(c)))
        .filter(|c| !c.is_empty())
        .collect();
    list(&mut out, "Claimed", &claimed);
    let ruled_out: Vec<String> = submission
        .ruled_out
        .iter()
        .map(|r| format!("{} — {}", one_line(&r.candidate), one_line(&r.because)))
        .collect();
    list(&mut out, "Ruled out", &ruled_out);
    let gaps: Vec<String> = submission
        .gaps
        .iter()
        .map(|g| one_line(g))
        .filter(|g| !g.is_empty())
        .collect();
    list(&mut out, "Gaps", &gaps);
    out.push_str(&format!("\nHead as left: version {head_version}\n"));
    out
}

/// Refuse a claim the given lease does not hold — judged on the same view
/// the write is made from, after the forced pull.
fn held_by_lease(
    claim_event: &IndexedEvent,
    claim: &ClaimId,
    lease: Option<&str>,
) -> Result<(), Error> {
    match lease {
        Some(lease) if field(claim_event, LEASE) != lease => Err(Error::ClaimNotHeld {
            claim: claim.0.clone(),
            lease: lease.to_owned(),
        }),
        _ => Ok(()),
    }
}

/// The birth that holds a claim: racing pulls of one attempt each write a
/// birth with the same id, and the smallest lease wins — the same answer for
/// every reader, with no lock.
fn claim_birth<'a>(events: &[&'a IndexedEvent]) -> Option<&'a IndexedEvent> {
    events
        .iter()
        .copied()
        .filter(|e| e.parents.is_empty() && field(e, KIND) == "claim")
        .min_by(|a, b| field(a, LEASE).cmp(field(b, LEASE)))
}

fn field<'a>(event: &'a IndexedEvent, key: &str) -> &'a str {
    event
        .metadata
        .get(key)
        .map(String::as_str)
        .unwrap_or_default()
}

/// How much of a shell call's output a trace keeps: this much from each end.
const OUTPUT_KEPT: usize = 2048;

/// The first and last `keep` bytes of `text` (on character boundaries), the
/// middle cut and said so.
fn excerpt(text: &str, keep: usize) -> String {
    if text.len() <= 2 * keep {
        return text.to_owned();
    }
    let mut head = keep;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - keep;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n… ({} bytes cut) …\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

fn format_styx_list<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::from("(");
    let mut first = true;
    for item in items {
        if !first {
            out.push(' ');
        }
        first = false;
        out.push_str(item);
    }
    out.push(')');
    out
}

/// Parse a list of ids from either canonical styx list form `(a b)` or legacy CSV `a,b`.
fn split_ids(text: &str) -> Vec<&str> {
    let inner = text
        .trim()
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(text);
    inner
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Format a due time as canonical RFC 3339 UTC for `kudo::due` (`time` in
/// `kudo-schema`), falling back to raw epoch seconds only if out of range.
fn format_due(due: Now) -> String {
    jiff::Timestamp::from_second(due)
        .map(|ts| ts.to_string())
        .unwrap_or_else(|_| due.to_string())
}

/// An item's due time, if it has one. Accepts canonical RFC 3339 timestamps
/// as well as legacy Unix-epoch-second strings written before `kudo-schema`.
fn due_of(event: &IndexedEvent) -> Option<Now> {
    let raw = field(event, DUE);
    if raw.is_empty() {
        return None;
    }
    raw.parse::<jiff::Timestamp>()
        .ok()
        .map(|ts| ts.as_second())
        .or_else(|| raw.parse().ok())
}

fn seq_of(event: &IndexedEvent) -> u64 {
    field(event, SEQ).parse().unwrap_or(0)
}

/// The head versions a claim was taken from.
fn base_of(event: &IndexedEvent) -> Vec<String> {
    field(event, BASE)
        .split(',')
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

fn deadline_of(event: &IndexedEvent) -> Now {
    field(event, DEADLINE).parse().unwrap_or(0)
}

/// A head version's bytes: the body under a marker naming what wrote it, so
/// no two versions share a hash.
fn head_content(writer: &str, body: &str) -> Vec<u8> {
    format!("<!-- kudo head {writer} -->\n{body}").into_bytes()
}

/// Drop the one-line `<!-- kudo … -->` marker that makes a kino unique.
fn strip_marker(content: &str) -> String {
    match content.split_once('\n') {
        Some((first, rest)) if first.starts_with("<!-- kudo ") => rest.to_owned(),
        _ => content.to_owned(),
    }
}

/// Sixteen random bytes as hex, from the kernel.
fn nonce() -> Result<String, Error> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn meta<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn ts(now: Now) -> String {
    jiff::Timestamp::from_second(now)
        .map(|t| t.to_string())
        .unwrap_or_else(|_| now.to_string())
}

fn kin(e: impl std::fmt::Display) -> Error {
    Error::Kinora(e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    const T0: Now = 1_792_500_000;

    /// A racing pull wrote the same attempt with another lease. Exactly one of
    /// the two leases holds the claim, and it is the same one for every reader.
    #[test]
    fn of_two_racing_claims_on_one_attempt_exactly_one_holds() {
        let dir = std::env::temp_dir().join(format!("kudo-context-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("race", "h\n", T0).unwrap();
        let item = store.enqueue(&ctx, "contended", T0).unwrap();
        let claim = store.pull(&ctx, "lease-b", T0, 600).unwrap().unwrap();

        // The other writer's birth of the same claim, with a smaller lease.
        let content = format!("kudo claim\nitem: {}\nattempt: 1\n", item.0);
        let deadline = (T0 + 600).to_string();
        store
            .put(
                "text",
                content.into_bytes(),
                meta([
                    (KIND, "claim"),
                    (CONTEXT, &ctx.0),
                    (ITEM, &item.0),
                    (ATTEMPT, "1"),
                    (LEASE, "lease-a"),
                    (DEADLINE, &deadline),
                ]),
                None,
                T0,
            )
            .unwrap();

        assert!(store.confirm(&claim.id, "lease-a").unwrap());
        assert!(!store.confirm(&claim.id, "lease-b").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two submits raced past the moved-head check: the head forked. A claim
    /// taken now builds on both tips, and its submit closes the fork.
    // implements: 3a472b4021f7b7496dd37779f3d0c76cafe1c95e8e80b1b236786a81e4c7d0ab@aaddfc2e7ee067ea5780ce6ee2dfe4587bfb47b0c067b2670a31308c019a7e21
    #[test]
    fn a_forked_head_closes_on_the_next_submit() {
        let dir = std::env::temp_dir().join(format!("kudo-context-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("fork", "h0\n", T0).unwrap();
        let root = store.head(&ctx).unwrap().version;
        for (body, at) in [("left\n", T0 + 1), ("right\n", T0 + 2)] {
            store
                .put(
                    "markdown",
                    body.as_bytes().to_vec(),
                    meta([(KIND, "head")]),
                    Some((ctx.0.clone(), vec![root.clone()])),
                    at,
                )
                .unwrap();
        }
        let heads = store.heads(&ctx).unwrap();
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert_eq!(heads[0].body, "right\n", "newest first");
        assert_eq!(store.head(&ctx).unwrap().body, "right\n");

        store.enqueue(&ctx, "merge", T0 + 3).unwrap();
        let claim = store.pull(&ctx, "lease-a", T0 + 3, 600).unwrap().unwrap();
        let mut base = claim.base.clone();
        base.sort();
        let mut tips: Vec<String> = heads.iter().map(|h| h.version.clone()).collect();
        tips.sort();
        assert_eq!(base, tips);

        let merged = Submission {
            head: "left\nright\n".into(),
            log: "merged".into(),
            ..Default::default()
        };
        store.submit(&claim.id, &merged, T0 + 4).unwrap();
        let heads = store.heads(&ctx).unwrap();
        assert_eq!(heads.len(), 1, "the fork is closed: {heads:?}");
        assert_eq!(heads[0].body, "left\nright\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fork closes even when the worker keeps one tip's bytes as they are.
    #[test]
    fn a_fork_closes_on_a_submit_that_keeps_one_tip() {
        let dir =
            std::env::temp_dir().join(format!("kudo-context-fork-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("fork", "h0\n", T0).unwrap();
        let root = store.head(&ctx).unwrap().version;
        for (body, at) in [("older\n", T0 + 1), ("newer\n", T0 + 2)] {
            store
                .put(
                    "markdown",
                    body.as_bytes().to_vec(),
                    meta([(KIND, "head")]),
                    Some((ctx.0.clone(), vec![root.clone()])),
                    at,
                )
                .unwrap();
        }
        store.enqueue(&ctx, "pick one", T0 + 3).unwrap();
        let claim = store.pull(&ctx, "lease-a", T0 + 3, 600).unwrap().unwrap();
        let keep = Submission {
            head: "older\n".into(),
            log: "the older tip was right".into(),
            ..Default::default()
        };
        store.submit(&claim.id, &keep, T0 + 4).unwrap();
        let heads = store.heads(&ctx).unwrap();
        assert_eq!(heads.len(), 1, "{heads:?}");
        assert_eq!(heads[0].body, "older\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two declarations raced and forked the repos kino: both entries show,
    /// and the next declaration keeps them both.
    // implements: b53b7abd832f2cd0e58e5084f5733af5d56f762c52cd6fd404913911920a6de9@c868baa4981cfe04640653e676360b77dd1a6a69c253a7b60da7a3d43b0b9605
    #[test]
    fn a_forked_repos_declaration_loses_no_repo() {
        let dir =
            std::env::temp_dir().join(format!("kudo-context-repos-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("fork", "h\n", T0).unwrap();
        let repo = |name: &str| Repo {
            name: name.into(),
            node: "n".into(),
            path: PathBuf::from(format!("/w/{name}")),
        };
        store.declare_repo(&ctx, &repo("a"), T0).unwrap();
        // A sibling of that version, as a racing declarer would write it.
        let view = store.view().unwrap();
        let birth = format!("<!-- kudo repos {} -->\n# Repos\n", ctx.0);
        let id = Hash::of_content(birth.as_bytes()).as_hex().to_owned();
        let root = birth_hash(&view, &id);
        store
            .put(
                "markdown",
                format!(
                    "<!-- kudo repos {} x -->\n# Repos\n\n- b @ n: /w/b\n",
                    ctx.0
                )
                .into_bytes(),
                meta([(KIND, "repos"), (CONTEXT, &ctx.0)]),
                Some((id, vec![root])),
                T0 + 1,
            )
            .unwrap();
        let names = |s: &ContextStore| -> Vec<String> {
            s.repos(&ctx).unwrap().into_iter().map(|r| r.name).collect()
        };
        assert_eq!(names(&store), ["a", "b"]);
        store.declare_repo(&ctx, &repo("c"), T0 + 2).unwrap();
        assert_eq!(names(&store), ["a", "b", "c"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn birth_hash(view: &View, id: &str) -> String {
        view.birth_of(id).map(|e| e.version.clone()).unwrap()
    }

    /// Context lookup (`contexts`, `resolve_context`, `worktree_per_lease`)
    /// reads birth-event metadata (`kudo::kind = context`, `kudo::worktree =
    /// lease`) even after multiple head versions supersede the birth card.
    #[test]
    fn context_lookup_reads_birth_metadata_after_head_updates() {
        let dir =
            std::env::temp_dir().join(format!("kudo-context-birth-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store
            .create_context_with_options(
                "birth-meta",
                "h0\n",
                crate::ContextOptions { worktree: true },
                T0,
            )
            .unwrap();
        // Advance the head via submit so the tip carries `kudo::kind = head`,
        // not `kudo::kind = context` or `kudo::worktree = lease`.
        store.enqueue(&ctx, "advance", T0 + 1).unwrap();
        let claim = store.pull(&ctx, "lease-a", T0 + 1, 600).unwrap().unwrap();
        let sub = Submission {
            head: "h1\n".into(),
            log: "updated".into(),
            ..Default::default()
        };
        store.submit(&claim.id, &sub, T0 + 2).unwrap();

        assert_eq!(store.contexts().unwrap().len(), 1);
        assert_eq!(store.contexts().unwrap()[0].title, "birth-meta");
        assert_eq!(store.resolve_context(&ctx.0[..8]).unwrap(), ctx);
        assert!(store.worktree_per_lease(&ctx).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `kudo::after` writes canonical styx list `(a b)`, while `split_ids`
    /// accepts both canonical styx lists and legacy CSV `a,b`.
    #[test]
    fn list_metadata_writes_styx_and_reads_both_styx_and_legacy_csv() {
        assert_eq!(split_ids("(aaa bbb)"), vec!["aaa", "bbb"]);
        assert_eq!(split_ids("()"), Vec::<&str>::new());
        assert_eq!(split_ids("aaa,bbb"), vec!["aaa", "bbb"]);
        assert_eq!(split_ids(""), Vec::<&str>::new());

        let dir =
            std::env::temp_dir().join(format!("kudo-context-styx-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("styx-list", "h0\n", T0).unwrap();
        let a = store.enqueue(&ctx, "first", T0).unwrap();
        let b = store.enqueue(&ctx, "second", T0 + 1).unwrap();
        let c = store
            .enqueue_with_dependencies(&ctx, "third", None, &[a.clone(), b.clone()], T0 + 2)
            .unwrap();
        let view = store.view().unwrap();
        let ev = view.birth_of(&c.0).unwrap();
        assert_eq!(
            ev.metadata.get(AFTER).map(String::as_str),
            Some(format!("({} {})", a.0, b.0)).as_deref()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A claim taken before claims recorded their base is checked against
    /// nothing: its first submit is not refused for a move nobody made.
    #[test]
    fn a_claim_without_a_recorded_base_is_not_refused() {
        let dir = std::env::temp_dir().join(format!("kudo-context-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("legacy", "h\n", T0).unwrap();
        let item = store.enqueue(&ctx, "old claim", T0).unwrap();
        let content = format!("kudo claim\nitem: {}\nattempt: 1\n", item.0);
        let deadline = (T0 + 600).to_string();
        let born = store
            .put(
                "text",
                content.into_bytes(),
                meta([
                    (KIND, "claim"),
                    (CONTEXT, &ctx.0),
                    (ITEM, &item.0),
                    (ATTEMPT, "1"),
                    (LEASE, "lease-a"),
                    (DEADLINE, &deadline),
                ]),
                None,
                T0,
            )
            .unwrap();
        let sub = Submission {
            head: "h2\n".into(),
            log: "done".into(),
            ..Default::default()
        };
        store.submit(&ClaimId(born.id), &sub, T0 + 1).unwrap();
        assert_eq!(store.head(&ctx).unwrap().body, "h2\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_writes_kudo_schema_kino_and_restart_is_a_noop() {
        let dir = std::env::temp_dir().join(format!(
            "kudo-context-schema-restart-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("schema-test", "h\n", T0).unwrap();
        let item = store.enqueue(&ctx, "work item", T0 + 1).unwrap();

        let kin_root = kinora_root(&dir);
        let events_before = kinora::ledger::Ledger::new(&kin_root)
            .read_all_events()
            .unwrap()
            .len();

        // Re-opening (simulating process restart) must not write any new staged event.
        drop(store);
        let _reopened = ContextStore::open(&dir).unwrap();
        let events_after = kinora::ledger::Ledger::new(&kin_root)
            .read_all_events()
            .unwrap()
            .len();
        assert_eq!(
            events_after, events_before,
            "restart must not leak a new staged schema event"
        );

        // Plain Index::load with EMPTY IndexOptions must load kudo::* types from
        // the persisted schema kino and extract `kudo::context` metadata ref edges.
        let plain_idx = Index::load(&kin_root, IndexOptions::default()).unwrap();
        assert!(
            plain_idx.diagnostics().is_empty(),
            "unexpected diagnostics: {:?}",
            plain_idx.diagnostics()
        );
        let edges = plain_idx.edges_from(&item.0, Some(EdgeSource::Metadata), Some(CONTEXT));
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target.as_str(), ctx.0);

        // Confirm context head version metadata does not inherit birth fields
        // (`title`, `kudo::kind=context`, etc.) from `store_kino` (carry-forward is CLI-only).
        let tips = plain_idx.tips(&ctx.0);
        assert_eq!(tips.len(), 1);
        assert_eq!(tips[0].metadata.get(KIND).map(String::as_str), Some("head"));
        assert!(!tips[0].metadata.contains_key("title"));
        assert!(!tips[0].metadata.contains_key(WORKTREE));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn due_and_downgraded_metadata_match_kudo_schema_with_zero_diagnostics() {
        let dir =
            std::env::temp_dir().join(format!("kudo-context-schema-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let store = ContextStore::init(&dir).unwrap();
        let ctx = store.create_context("schema-clean", "h0\n", T0).unwrap();
        let due_at = T0 + 60;
        let item = store
            .enqueue_with_dependencies(&ctx, "scheduled work", Some(due_at), &[], T0 + 1)
            .unwrap();

        // `kudo::due` must be written as RFC 3339 and round-trip back to `due_at`.
        let view = store.view().unwrap();
        let ev = view.birth_of(&item.0).unwrap();
        let raw_due = ev.metadata.get(DUE).map(String::as_str).unwrap_or("");
        assert!(
            raw_due.parse::<jiff::Timestamp>().is_ok(),
            "expected RFC 3339 kudo::due, got {raw_due:?}"
        );
        assert_eq!(due_of(ev), Some(due_at));

        // Claim and submit the RFC-3339 due item so `kudo::downgraded` and `kudo::evidence`
        // are written too.
        let claim = store
            .pull(&ctx, "lease-clean", T0 + 60, 600)
            .unwrap()
            .expect("claimable once due");
        assert_eq!(claim.item.id, item);
        let sub = Submission {
            head: "h1\n".into(),
            log: "done".into(),
            established: vec![crate::Established {
                claim: "unbacked claim to trigger downgrade".into(),
                evidence: vec![],
            }],
            ..Default::default()
        };
        let done = store.submit(&claim.id, &sub, T0 + 61).unwrap();
        assert_eq!(done.downgraded.len(), 1);
        assert_eq!(
            store.measures(&ctx).unwrap().downgraded_submissions,
            Some(1)
        );

        // Plain Index::load using the persisted `kudo-schema` must have zero diagnostics
        // on freshly written events (context, RFC-3339 due item, claim, submission).
        let kin_root = kinora_root(&dir);
        let plain_idx = Index::load(&kin_root, IndexOptions::default()).unwrap();
        assert!(
            plain_idx.diagnostics().is_empty(),
            "unexpected diagnostics on freshly written kudo-context events: {:#?}",
            plain_idx.diagnostics()
        );

        // Legacy Unix-epoch `kudo::due` events must still be readable.
        let legacy_item = store
            .put(
                "markdown",
                format!("<!-- kudo item {} #2 -->\nlegacy due", ctx.0).into_bytes(),
                meta([
                    (KIND, "item"),
                    (CONTEXT, &ctx.0),
                    (SEQ, "2"),
                    (DUE, &(T0 + 120).to_string()),
                ]),
                None,
                T0 + 62,
            )
            .unwrap();
        let view = store.view().unwrap();
        let legacy_ev = view.birth_of(&legacy_item.id).unwrap();
        assert_eq!(due_of(legacy_ev), Some(T0 + 120));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn schema_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kudo-context-schema-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        kinora::init::init(&dir, "kudo-context-test").unwrap();
        dir
    }

    fn schema_with(key: Option<&str>) -> SchemaDoc {
        let mut doc = kudo_schema_doc();
        if let Some(key) = key {
            doc.keys.insert(key.to_owned(), "bool".to_owned());
        }
        doc
    }

    fn write_schema_version(
        root: &Path,
        doc: SchemaDoc,
        id: Option<String>,
        parents: Vec<String>,
        timestamp: &str,
    ) {
        store_kino(
            root,
            StoreKinoParams {
                kind: SCHEMA_KIND.to_owned(),
                content: doc.to_styx().unwrap().into_bytes(),
                author: "kudo".to_owned(),
                provenance: "kudo-context:schema-test".to_owned(),
                ts: timestamp.to_owned(),
                metadata: BTreeMap::from([("name".to_owned(), KUDO_SCHEMA_NAME.to_owned())]),
                id,
                parents,
            },
        )
        .unwrap();
    }

    fn schema_event_count(root: &Path) -> usize {
        kinora::ledger::Ledger::new(root)
            .read_all_events()
            .unwrap()
            .into_iter()
            .filter(|event| {
                event.kind == SCHEMA_KIND
                    && event.metadata.get("name").map(String::as_str) == Some(KUDO_SCHEMA_NAME)
            })
            .count()
    }

    #[test]
    fn schema_upgrade_downgrade_upgrade_converges_without_new_events() {
        let dir = schema_dir("roundtrip");
        let root = kinora_root(&dir);
        let base = kudo_schema_doc();
        let upgraded = schema_with(Some("cleanup"));

        ensure_schema_doc(&root, base.clone()).unwrap();
        ensure_schema_doc(&root, upgraded.clone()).unwrap();
        assert_eq!(schema_event_count(&root), 2);

        ensure_schema_doc(&root, base.clone()).unwrap();
        ensure_schema_doc(&root, upgraded).unwrap();
        assert_eq!(
            schema_event_count(&root),
            2,
            "reverting to known schema bytes must not write another version"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_convergence_handles_legacy_duplicate_and_headless_identities() {
        let dir = schema_dir("legacy-duplicates");
        let root = kinora_root(&dir);
        let mut older = kudo_schema_doc();
        older.keys.remove("downgraded");
        let base = kudo_schema_doc();
        let upgraded = schema_with(Some("cleanup"));
        let older_hash = Hash::of_content(older.clone().to_styx().unwrap().as_bytes())
            .as_hex()
            .to_owned();
        let base_hash = Hash::of_content(base.clone().to_styx().unwrap().as_bytes())
            .as_hex()
            .to_owned();
        let upgraded_hash = Hash::of_content(upgraded.clone().to_styx().unwrap().as_bytes())
            .as_hex()
            .to_owned();

        write_schema_version(&root, older, None, vec![], "2026-12-15T00:00:00Z");
        write_schema_version(
            &root,
            base.clone(),
            Some(older_hash.clone()),
            vec![older_hash.clone()],
            "2026-12-16T00:00:00Z",
        );
        write_schema_version(
            &root,
            upgraded.clone(),
            Some(older_hash.clone()),
            vec![base_hash.clone()],
            "2026-12-17T00:00:00Z",
        );
        write_schema_version(
            &root,
            base.clone(),
            Some(older_hash),
            vec![upgraded_hash.clone()],
            "2026-12-17T01:00:00Z",
        );
        write_schema_version(&root, base.clone(), None, vec![], "2026-12-17T02:00:00Z");
        write_schema_version(
            &root,
            upgraded.clone(),
            Some(base_hash.clone()),
            vec![base_hash],
            "2026-12-17T03:00:00Z",
        );
        assert_eq!(schema_event_count(&root), 6);

        ensure_schema_doc(&root, upgraded).unwrap();
        ensure_schema_doc(&root, base).unwrap();
        assert_eq!(schema_event_count(&root), 6);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
