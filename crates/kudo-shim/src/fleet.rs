//! Fleet proxy helpers for `repo-0` and `nix-0` connectors.
//!
//! Pure proxy: encodes Styx wire requests via `moco_repo::wire` and
//! `moco_nix::wire`, routes them over the hub, decodes replies, and renders
//! compact human-readable summaries. No fleet state is cached here.
//!
//! implements: 697607e58bd62007b0f27e82950f08bd0ba44177fa7179ea1bd9a8293afeceb1@697607e58bd62007b0f27e82950f08bd0ba44177fa7179ea1bd9a8293afeceb1

use std::fmt::Write;

use hub_protocol::routing::RoutedCall;
use moco_nix::schema::{GenInfo, NixStatus, Platform, UpdateScope};
use moco_nix::wire::{
    ConfirmReply, ConfirmRequest, StatusReply as NixStatusReply, StatusRequest as NixStatusRequest,
    UpdateReply, UpdateRequest,
};
use moco_repo::schema::RepoStatus;
use moco_repo::wire::{
    FetchReply, FetchRequest, StatusReply as RepoStatusReply, StatusRequest as RepoStatusRequest,
    SyncReply, SyncRequest,
};

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::route::Target;

/// Conventional connector id for `moco-repo`.
pub const DEFAULT_REPO_CONNECTOR: &str = "repo-0";

/// Conventional connector id for `moco-nix`.
pub const DEFAULT_NIX_CONNECTOR: &str = "nix-0";

/// Parse a user-facing update scope string into [`UpdateScope`].
pub fn parse_update_scope(raw: &str) -> Result<UpdateScope, ShimError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "system" => Ok(UpdateScope::System),
        "home" | "home_manager" | "home-manager" | "hm" => Ok(UpdateScope::HomeManager),
        "both" => Ok(UpdateScope::Both),
        other => Err(ShimError::Hub(format!(
            "invalid scope `{other}`; expected one of: system, home, both"
        ))),
    }
}

/// Ask `target`'s repo connector for the status of all tracked repositories.
pub async fn repo_status(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<RepoStatusReply, ShimError> {
    let payload = moco_repo::wire::encode(&RepoStatusRequest {})
        .map_err(|e| ShimError::Hub(format!("could not encode repo status request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "status".to_owned(),
                payload,
            },
        )
        .await?;
    moco_repo::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode repo status reply: {e}")))
}

/// Ask `target`'s repo connector to run `git fetch` on one or all repositories.
pub async fn repo_fetch(
    hub: &HubClient,
    target: Target,
    connector: &str,
    name: Option<String>,
) -> Result<FetchReply, ShimError> {
    let payload = moco_repo::wire::encode(&FetchRequest { name })
        .map_err(|e| ShimError::Hub(format!("could not encode repo fetch request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "fetch".to_owned(),
                payload,
            },
        )
        .await?;
    moco_repo::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode repo fetch reply: {e}")))
}

/// Ask `target`'s repo connector to run a guarded fast-forward `sync`.
///
/// When `fetch_first` is `true`, runs `fetch` for `name` first so this works
/// against both current and older `moco-repo` nodes without requiring a
/// separate caller round-trip.
pub async fn repo_sync(
    hub: &HubClient,
    target: Target,
    connector: &str,
    name: String,
    target_sha: Option<String>,
    fetch_first: bool,
) -> Result<SyncReply, ShimError> {
    if fetch_first {
        let fetched = repo_fetch(hub, target.clone(), connector, Some(name.clone())).await?;
        if let Some(err) = fetched
            .repos
            .iter()
            .find(|r| r.name == name)
            .and_then(|r| r.last_error.as_deref())
            .filter(|msg| !msg.is_empty())
        {
            return Err(ShimError::Hub(format!(
                "fetch failed for `{name}` before sync: {err}"
            )));
        }
    }
    let payload = moco_repo::wire::encode(&SyncRequest { name, target_sha })
        .map_err(|e| ShimError::Hub(format!("could not encode repo sync request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "sync".to_owned(),
                payload,
            },
        )
        .await?;
    moco_repo::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode repo sync reply: {e}")))
}

/// Ask `target`'s nix connector for its current Nix generation and update state.
pub async fn nix_status(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<NixStatusReply, ShimError> {
    let payload = moco_nix::wire::encode(&NixStatusRequest {})
        .map_err(|e| ShimError::Hub(format!("could not encode nix status request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "status".to_owned(),
                payload,
            },
        )
        .await?;
    moco_nix::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode nix status reply: {e}")))
}

/// Ask `target`'s nix connector to start a guarded Nix update job.
pub async fn nix_update(
    hub: &HubClient,
    target: Target,
    connector: &str,
    req: UpdateRequest,
) -> Result<UpdateReply, ShimError> {
    let payload = moco_nix::wire::encode(&req)
        .map_err(|e| ShimError::Hub(format!("could not encode nix update request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "update".to_owned(),
                payload,
            },
        )
        .await?;
    moco_nix::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode nix update reply: {e}")))
}

/// Confirm an armed Tier 2 rollback timer on `target`'s nix connector.
pub async fn nix_confirm(
    hub: &HubClient,
    target: Target,
    connector: &str,
    token: String,
) -> Result<ConfirmReply, ShimError> {
    let payload = moco_nix::wire::encode(&ConfirmRequest { token })
        .map_err(|e| ShimError::Hub(format!("could not encode nix confirm request: {e}")))?;
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "confirm".to_owned(),
                payload,
            },
        )
        .await?;
    moco_nix::wire::decode(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode nix confirm reply: {e}")))
}

/// Render a list of [`RepoStatus`] rows concisely for an agent.
pub fn render_repos(repos: &[RepoStatus]) -> String {
    if repos.is_empty() {
        return "no tracked repositories\n".to_owned();
    }
    let mut out = String::new();
    for r in repos {
        let short_sha: String = r.head_sha.chars().take(7).collect();
        let state = if r.dirty { "dirty" } else { "clean" };
        let auto = if r.auto_sync { " auto_sync" } else { "" };
        let _ = writeln!(
            out,
            "{}  {} @ {}  ahead {} behind {}  {}{auto}  ({})",
            r.name, r.branch, short_sha, r.ahead, r.behind, state, r.path
        );
        if !r.head_subject.is_empty() {
            let _ = writeln!(out, "  {}", r.head_subject);
        }
        if let Some(err) = r.last_error.as_deref().filter(|s| !s.is_empty()) {
            let _ = writeln!(out, "  error: {err}");
        }
    }
    out
}

/// Render a [`SyncReply`] concisely.
pub fn render_sync_reply(name: &str, reply: &SyncReply) -> String {
    format!("started sync job {} for repo `{name}`\n", reply.job_id)
}

fn render_gen(label: &str, info: Option<&GenInfo>, out: &mut String) {
    match info {
        Some(g) => {
            let rev = g
                .rev
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            let _ = writeln!(out, "{label}: gen {}{rev}  {}", g.generation, g.store_path);
        }
        None => {
            let _ = writeln!(out, "{label}: (none)");
        }
    }
}

/// Render a [`NixStatus`] snapshot concisely for an agent.
pub fn render_nix_status(status: &NixStatus) -> String {
    let mut out = String::new();
    let plat = match status.platform {
        Platform::NixOS => "NixOS",
        Platform::Darwin => "Darwin",
        Platform::StandaloneHM => "StandaloneHM",
    };
    let _ = writeln!(out, "platform: {plat}  auto_update: {}", status.auto_update);
    render_gen("system", status.system.as_ref(), &mut out);
    render_gen("home_manager", status.home_manager.as_ref(), &mut out);
    if let Some(job_id) = status.active_job_id.as_deref() {
        let _ = writeln!(out, "active_job: {job_id}");
    }
    if let Some(rb) = status.pending_rollback.as_ref() {
        let _ = writeln!(
            out,
            "pending_rollback: timer={} deadline={} require_confirm={} prev={}",
            rb.timer_unit, rb.deadline_unix_secs, rb.require_external_confirm, rb.previous_system
        );
    }
    out
}

/// Render an [`UpdateReply`] concisely.
pub fn render_update_reply(reply: &UpdateReply) -> String {
    match reply.confirm_token.as_deref() {
        Some(token) => format!(
            "started nix update job {}  confirm_token: {token}\n",
            reply.job_id
        ),
        None => format!("started nix update job {}\n", reply.job_id),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;
    use moco_nix::schema::PendingRollbackInfo;

    #[test]
    fn parse_update_scope_accepts_expected_aliases() {
        assert_eq!(parse_update_scope("system").unwrap(), UpdateScope::System);
        assert_eq!(
            parse_update_scope("home").unwrap(),
            UpdateScope::HomeManager
        );
        assert_eq!(
            parse_update_scope("home-manager").unwrap(),
            UpdateScope::HomeManager
        );
        assert_eq!(parse_update_scope("both").unwrap(), UpdateScope::Both);
        assert!(parse_update_scope("invalid").is_err());
    }

    #[test]
    fn render_repos_includes_head_counts_dirtiness_and_errors() {
        let text = render_repos(&[RepoStatus {
            name: "flakes".into(),
            path: "/home/yjpark/.flakes".into(),
            branch: "main".into(),
            head_sha: "d60e1e5da092c6f961cdd7699cc1c2a16cb5b2a9".into(),
            head_subject: "Merge branch main".into(),
            head_ts: 1_798_815_468,
            dirty: false,
            ahead: 0,
            behind: 3,
            auto_sync: true,
            last_error: Some("network timeout".into()),
        }]);
        for want in [
            "flakes",
            "main @ d60e1e5",
            "ahead 0 behind 3",
            "clean auto_sync",
            "Merge branch main",
            "error: network timeout",
        ] {
            assert!(text.contains(want), "{want:?} missing from {text}");
        }
    }

    #[test]
    fn render_nix_status_includes_generations_and_pending_rollback() {
        let text = render_nix_status(&NixStatus {
            platform: Platform::NixOS,
            system: Some(GenInfo {
                generation: 75,
                label: "nixos-system-p2".into(),
                store_path: "/nix/store/abc-p2".into(),
                activated_at: Some(1_798_476_328),
                rev: Some("a349d4b".into()),
            }),
            home_manager: None,
            auto_update: false,
            active_job_id: Some("job-42".into()),
            pending_rollback: Some(PendingRollbackInfo {
                timer_unit: "moco-rollback.timer".into(),
                deadline_unix_secs: 1_800_000_000,
                require_external_confirm: true,
                previous_system: "/nix/store/old-p2".into(),
            }),
        });
        for want in [
            "platform: NixOS",
            "system: gen 75 (a349d4b)",
            "home_manager: (none)",
            "active_job: job-42",
            "pending_rollback: timer=moco-rollback.timer",
        ] {
            assert!(text.contains(want), "{want:?} missing from {text}");
        }
    }
}
