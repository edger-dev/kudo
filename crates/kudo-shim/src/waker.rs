//! The waker: once a minute, a context with an item that came due and no
//! worker running gets one, on its wake node, through the same launch policy
//! the console uses (`panes::start`). Ordinary ready work wakes only on a
//! declared wake node; without one it still waits for a person.
//!
//! implements: 43643bef4da543e855bafcb2308401df3c7b2f1c5a4ef03ac69c06b7a4bd2d2a@292a36627ead700c2c865ea07d8e71122d432cf76ff0b284338034105afe6cfc

use std::sync::Arc;
use std::time::Duration;

use kudo_context::{ContextId, ContextStore, Error, Now, TraceEvent};

use crate::HubClient;

/// How long a pane the console (or the waker) started counts as a worker on
/// its way, before its CLI traces anything (it may sit at a startup prompt).
pub const PANE_GRACE: i64 = 15 * 60;
/// How often the waker looks.
pub const EVERY: Duration = Duration::from_secs(60);

/// The first wait before a context is woken again, and the longest.
pub const BACKOFF_FIRST: i64 = 15 * 60;
pub const BACKOFF_MAX: i64 = 4 * 3600;

/// How soon each context may be woken again. A woken worker that does not
/// answer its due item (stuck, ended, at a prompt) must not cost a session a
/// minute: each wake doubles the wait, up to [`BACKOFF_MAX`], until nothing
/// is due there.
#[derive(Debug, Default)]
pub struct Backoff {
    next: std::collections::HashMap<ContextId, (Now, i64)>,
    /// Finished panes already stopped (or found gone), and when: looked at
    /// once, forgotten after a day.
    stopped: std::collections::HashMap<String, Now>,
}

impl Backoff {
    /// Whether `ctx` may be woken at `now`.
    pub fn may_wake(&self, ctx: &ContextId, now: Now) -> bool {
        self.next.get(ctx).is_none_or(|(at, _)| now >= *at)
    }

    /// `ctx` was woken (or a wake was tried) at `now`.
    pub fn woke(&mut self, ctx: &ContextId, now: Now) {
        let wait = self
            .next
            .get(ctx)
            .map_or(BACKOFF_FIRST, |(_, wait)| (wait * 2).min(BACKOFF_MAX));
        self.next.insert(ctx.clone(), (now + wait, wait));
    }

    /// Nothing is due under `ctx` any more: the next wake starts afresh.
    pub fn settled(&mut self, ctx: &ContextId) {
        self.next.remove(ctx);
    }
}

/// The panes under `ctx` past [`PANE_GRACE`] whose lease traced no work:
/// nothing at all, or only its own start. A worker that reached SessionStart
/// and then hung before its first Stop looks exactly like that, and without
/// this it would outlive every replacement. Stopped before another starts.
// implements: 1d0de44d3f8952166f373935b85e004d0ae197046536f0fc91f900a2bed06d3b@040f8fb202544671cf0b13271d4da5197f90e3b2deb54fc2f9b3bab3036c1610
pub fn stale_panes(
    store: &ContextStore,
    ctx: &ContextId,
    now: Now,
) -> Result<Vec<kudo_context::PaneRecord>, Error> {
    let events = store.trace(ctx)?;
    let worked: std::collections::HashSet<&str> = events
        .iter()
        .filter(|e| !matches!(e.event, TraceEvent::LeaseStart))
        .map(|e| e.lease.as_str())
        .collect();
    Ok(store
        .panes(ctx)?
        .into_iter()
        .filter(|p| now - p.at > PANE_GRACE && !worked.contains(p.lease.as_str()))
        .collect())
}

/// A worker to start: for which context, on which node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake {
    pub context: ContextId,
    pub node: String,
}

/// The contexts to wake now: an item with a due time is ready, and no worker
/// runs — no lease traced, not ended, and heard from within `quiet_after`;
/// no pane started within [`PANE_GRACE`]. Each wakes on its wake node, else
/// on `own_node`.
pub fn due_contexts(
    store: &ContextStore,
    now: Now,
    own_node: &str,
    quiet_after: i64,
) -> Result<Vec<Wake>, Error> {
    due_contexts_with(store, now, own_node, quiet_after, &[])
}

/// [`due_contexts`], knowing which panes' jobs are already gone (killed by
/// hand): those no longer count as a worker on its way.
// implements: 43643bef4da543e855bafcb2308401df3c7b2f1c5a4ef03ac69c06b7a4bd2d2a
pub fn due_contexts_with(
    store: &ContextStore,
    now: Now,
    own_node: &str,
    quiet_after: i64,
    gone: &[String],
) -> Result<Vec<Wake>, Error> {
    let mut wakes = Vec::new();
    for card in store.contexts()? {
        let ctx = card.id;
        let wake_node = store.wake_node(&ctx)?;
        let ready = store.due_ready_count(&ctx, now)? > 0
            || (wake_node.is_some() && store.ready_count(&ctx, now)? > 0);
        if !ready || runs_a_worker(store, &ctx, now, quiet_after, gone)? {
            continue;
        }
        let node = wake_node.unwrap_or_else(|| own_node.to_owned());
        wakes.push(Wake { context: ctx, node });
    }
    Ok(wakes)
}

/// Whether a worker runs under `ctx`: a live lease, or a pane just started.
fn runs_a_worker(
    store: &ContextStore,
    ctx: &ContextId,
    now: Now,
    quiet_after: i64,
    gone: &[String],
) -> Result<bool, Error> {
    // Each lease's last word, and whether it ended.
    let mut leases: Vec<(String, i64, bool)> = Vec::new();
    for entry in store.trace(ctx)? {
        let at = entry
            .at
            .parse::<jiff::Timestamp>()
            .map(|t| t.as_second())
            .unwrap_or(0);
        let ended = matches!(entry.event, TraceEvent::LeaseEnd(_));
        match leases
            .iter_mut()
            .find(|(lease, _, _)| *lease == entry.lease)
        {
            Some(slot) => {
                slot.1 = slot.1.max(at);
                slot.2 |= ended;
            }
            None => leases.push((entry.lease, at, ended)),
        }
    }
    if leases
        .iter()
        .any(|(_, last, ended)| !ended && now - last <= quiet_after)
    {
        return Ok(true);
    }
    Ok(store.panes(ctx)?.iter().any(|pane| {
        now - pane.at <= PANE_GRACE
            && !gone.contains(&pane.job)
            && !leases.iter().any(|(l, _, _)| *l == pane.lease)
    }))
}

/// Look once: start a worker for each context [`due_contexts`] names; what
/// happened, a line each.
pub async fn wake_once(
    hub: &HubClient,
    store: Arc<ContextStore>,
    now: Now,
    own_node: &str,
    quiet_after: i64,
    backoff: &mut Backoff,
) -> Vec<String> {
    let mut said = Vec::new();
    // What the store says about panes: the waker's finished ones, and the
    // recent ones still counting as a worker on its way.
    let panes = {
        let store = store.clone();
        tokio::task::spawn_blocking(move || -> Result<_, Error> {
            let mut finished = Vec::new();
            let mut recent = Vec::new();
            for card in store.contexts()? {
                // A day back is enough: older panes were looked at, or are
                // long gone.
                finished.extend(
                    finished_panes_ended(&store, &card.id)?
                        .into_iter()
                        .filter(|(_, ended)| now - ended <= 86_400)
                        .map(|(pane, _)| pane),
                );
                recent.extend(
                    store
                        .panes(&card.id)?
                        .into_iter()
                        .filter(|p| now - p.at <= PANE_GRACE),
                );
            }
            Ok((finished, recent))
        })
        .await
    };
    let (finished, recent) = match panes {
        Ok(Ok(panes)) => panes,
        Ok(Err(e)) => return vec![format!("could not read the store: {e}")],
        Err(e) => return vec![format!("could not read the store: {e}")],
    };
    // A finished worker's pane is stopped once; one already gone is let be;
    // one whose node cannot say is looked at again next time.
    backoff.stopped.retain(|_, at| now - *at <= 86_400);
    for pane in finished {
        if backoff.stopped.contains_key(&pane.job) {
            continue;
        }
        match job_state(hub, &pane).await {
            Some(true) => {
                stop(hub, &pane).await;
                said.push(format!(
                    "stopped pane {} on {} (its lease ended)",
                    pane.job, pane.node
                ));
                backoff.stopped.insert(pane.job, now);
            }
            Some(false) => {
                backoff.stopped.insert(pane.job, now);
            }
            None => {}
        }
    }
    // A recent pane whose job is gone (killed by hand) holds nothing back; one
    // whose node cannot say still does.
    let mut gone = Vec::new();
    for pane in recent {
        if job_state(hub, &pane).await == Some(false) {
            gone.push(pane.job);
        }
    }
    let due = {
        let (store, own) = (store.clone(), own_node.to_owned());
        tokio::task::spawn_blocking(move || {
            due_contexts_with(&store, now, &own, quiet_after, &gone)
        })
        .await
    };
    let wakes = match due {
        Ok(Ok(wakes)) => wakes,
        Ok(Err(e)) => return vec![format!("could not read the store: {e}")],
        Err(e) => return vec![format!("could not read the store: {e}")],
    };
    // Contexts with nothing due any more start afresh next time.
    let waking: Vec<ContextId> = wakes.iter().map(|w| w.context.clone()).collect();
    backoff.next.retain(|ctx, _| waking.contains(ctx));
    for wake in wakes {
        if !backoff.may_wake(&wake.context, now) {
            continue;
        }
        backoff.woke(&wake.context, now);
        // A pane that traced only its start is stuck before its first Stop:
        // stop it first, so panes do not pile up on the node.
        let stale = {
            let (store, ctx) = (store.clone(), wake.context.clone());
            tokio::task::spawn_blocking(move || stale_panes(&store, &ctx, now))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
        };
        // Start only once every stale pane is settled, so a stop that cannot
        // be confirmed never lets two workers run the same context.
        let mut cleared = true;
        for pane in stale {
            if backoff.stopped.contains_key(&pane.job) {
                continue;
            }
            let settled = match job_state(hub, &pane).await {
                Some(false) => {
                    said.push(format!(
                        "pane {} on {} was already gone",
                        pane.job, pane.node
                    ));
                    true
                }
                Some(true) | None => {
                    match crate::jobs::kill(
                        hub,
                        crate::route::Target::node(pane.node.clone()),
                        crate::jobs::DEFAULT_JOB_CONNECTOR,
                        moco_job::wire::KillRequest {
                            id: pane.job.clone(),
                            caller: moco_job::wire::WireCaller::Console,
                        },
                    )
                    .await
                    {
                        Ok(_) => {
                            said.push(format!(
                                "stopped pane {} on {} (stalled before its first turn)",
                                pane.job, pane.node
                            ));
                            true
                        }
                        Err(e) => {
                            said.push(format!(
                                "could not stop pane {} on {} ({e}); not starting another",
                                pane.job, pane.node
                            ));
                            false
                        }
                    }
                }
            };
            if settled {
                backoff.stopped.insert(pane.job, now);
            } else {
                cleared = false;
            }
        }
        if !cleared {
            continue;
        }
        let line = match crate::panes::start_by(
            hub,
            store.clone(),
            &wake.context.0,
            &wake.node,
            now,
            "waker",
        )
        .await
        {
            Ok(pane) => format!(
                "woke a worker for {} on {} (job {}, lease {})",
                wake.context.0, wake.node, pane.job, pane.lease
            ),
            Err(e) => format!("could not wake {} on {}: {e}", wake.context.0, wake.node),
        };
        said.push(line);
    }
    said
}

/// The panes the waker started whose lease has ended: stopped, so a finished
/// worker's agent session and its MCP servers do not outlive the work. A pane
/// a person started is never among them.
// implements: 43643bef4da543e855bafcb2308401df3c7b2f1c5a4ef03ac69c06b7a4bd2d2a
pub fn finished_panes(
    store: &ContextStore,
    ctx: &ContextId,
) -> Result<Vec<kudo_context::PaneRecord>, Error> {
    Ok(finished_panes_ended(store, ctx)?
        .into_iter()
        .map(|(pane, _)| pane)
        .collect())
}

/// [`finished_panes`], each with when its lease ended. A lease a person took
/// over has ended too, but its pane is theirs now: never among these.
fn finished_panes_ended(
    store: &ContextStore,
    ctx: &ContextId,
) -> Result<Vec<(kudo_context::PaneRecord, Now)>, Error> {
    let mut ended: Vec<(String, Now)> = Vec::new();
    let mut taken: Vec<String> = Vec::new();
    for e in store.trace(ctx)? {
        if let TraceEvent::LeaseEnd(why) = &e.event {
            if why == "takeover" {
                taken.push(e.lease.clone());
            }
            let at = e.at.parse::<jiff::Timestamp>().map_or(0, |t| t.as_second());
            ended.push((e.lease, at));
        }
    }
    Ok(store
        .panes(ctx)?
        .into_iter()
        .filter(|p| p.by == "waker" && !taken.contains(&p.lease))
        .filter_map(|p| {
            let at = ended.iter().find(|(l, _)| *l == p.lease)?.1;
            Some((p, at))
        })
        .collect())
}

/// The node woken workers default to: the waker's own when it may start
/// there, else the first node it may start on.
pub fn default_node(own: &str, allowed: &[String]) -> String {
    if allowed.iter().any(|n| n == own) {
        return own.to_owned();
    }
    allowed.first().cloned().unwrap_or_else(|| own.to_owned())
}

/// Whether a pane's job still runs on its node: `Some(false)` when it ended
/// or the node no longer knows it, `None` when the node could not be asked.
async fn job_state(hub: &HubClient, pane: &kudo_context::PaneRecord) -> Option<bool> {
    let reply = crate::jobs::tail(
        hub,
        crate::route::Target::node(pane.node.clone()),
        crate::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::TailRequest {
            id: pane.job.clone(),
            offset: u64::MAX,
        },
    )
    .await;
    match reply {
        Ok(t) => Some(!t.status.is_terminal()),
        // The node answered and refused: it does not know this job.
        Err(crate::ShimError::Route {
            side: crate::route::RouteFailure::Node,
            ..
        }) => Some(false),
        Err(_) => None,
    }
}

/// Stop a pane's job, as the console.
async fn stop(hub: &HubClient, pane: &kudo_context::PaneRecord) {
    let _ = crate::jobs::kill(
        hub,
        crate::route::Target::node(pane.node.clone()),
        crate::jobs::DEFAULT_JOB_CONNECTOR,
        moco_job::wire::KillRequest {
            id: pane.job.clone(),
            caller: moco_job::wire::WireCaller::Console,
        },
    )
    .await;
}
