//! Talking to a node's choice-recipes connector (`puppets-0`).

use std::collections::BTreeMap;

use hub_protocol::routing::RoutedCall;
use serde::{Deserialize, Serialize};

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::route::{RouteFailure, Target};

/// The connector id a node conventionally offers choice recipes under.
pub const DEFAULT_PUPPETS_CONNECTOR: &str = "puppets-0";

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRecipeSummary {
    pub name: String,
    pub about: String,
    pub human_view: String,
    pub variants: BTreeMap<String, Vec<String>>,
    pub cwds: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct ChoiceRecipesReply {
    pub recipes: Vec<ChoiceRecipeSummary>,
}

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

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct StartChoiceReply {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct KeptWorktree {
    pub job_id: String,
    pub source_cwd: String,
    pub worktree_path: String,
    pub branch: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct OrphanWorktree {
    pub path: String,
    pub branch: Option<String>,
    pub dirty: bool,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct GcEntry {
    pub job_id: String,
    pub controller_file: String,
    pub controller: Option<String>,
    pub spawned_at: u64,
    pub missing_since: Option<u64>,
    #[serde(default)]
    pub pooled: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct OrphansReply {
    pub root: Option<String>,
    pub orphans: Vec<OrphanWorktree>,
    pub kept: Vec<KeptWorktree>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gc: Vec<GcEntry>,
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

/// List a node's choice recipes (`puppets.styx`). Returns empty on older nodes
/// that do not offer the `puppets-0` connector.
pub async fn list_best_effort(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<ChoiceRecipesReply, ShimError> {
    match route(hub, target, connector, "list", b"{}".to_vec()).await {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| ShimError::Hub(format!("could not decode choice recipes reply: {e}"))),
        Err(ShimError::Route {
            side: RouteFailure::Node,
            detail,
            ..
        }) if detail == "UnknownConnector" => Ok(ChoiceRecipesReply::default()),
        Err(e) => Err(e),
    }
}

/// Start one choice recipe on the node (gated through the node's exact-argv rules).
pub async fn start(
    hub: &HubClient,
    target: Target,
    connector: &str,
    request: &StartChoiceRequest,
) -> Result<StartChoiceReply, ShimError> {
    let payload = serde_json::to_vec(request)
        .map_err(|e| ShimError::Hub(format!("could not encode choice start request: {e}")))?;
    let bytes = route(hub, target, connector, "start", payload).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ShimError::Hub(format!("could not decode choice start reply: {e}")))
}

/// Fetch the structured readiness record for one spawned job.
pub async fn ready(
    hub: &HubClient,
    target: Target,
    connector: &str,
    job_id: String,
) -> Result<kudo_agent::puppet_ready::ReadyReply, ShimError> {
    let request = kudo_agent::puppet_ready::ReadyRequest { job_id };
    let payload = serde_json::to_vec(&request).map_err(|e| ShimError::Hub(e.to_string()))?;
    let bytes = route(hub, target, connector, "ready", payload).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ShimError::Hub(format!("could not decode ready reply: {e}")))
}

/// Report orphan worktrees under `KUDO_NODE_WORKTREE_ROOT` (read-only).
pub async fn orphans(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<OrphansReply, ShimError> {
    let bytes = route(hub, target, connector, "orphans", b"{}".to_vec()).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ShimError::Hub(format!("could not decode orphans reply: {e}")))
}

/// Fetch read-only per-session `.progress` records from a node's `puppets-0` connector.
// implements: f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b@f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b
pub async fn progress(
    hub: &HubClient,
    target: Target,
    connector: &str,
    sessions: Vec<String>,
) -> Result<kudo_agent::puppet_progress::ProgressReply, ShimError> {
    let payload = serde_json::to_vec(&kudo_agent::puppet_progress::ProgressRequest { sessions })
        .map_err(|e| ShimError::Hub(format!("could not encode progress request: {e}")))?;
    let bytes = route(hub, target, connector, "progress", payload).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ShimError::Hub(format!("could not decode progress reply: {e}")))
}

/// Render choice recipes for `recipes` output.
pub fn render_choice_recipes(reply: &ChoiceRecipesReply) -> String {
    reply
        .recipes
        .iter()
        .map(|r| {
            let about = if r.about.is_empty() {
                String::new()
            } else {
                format!(" — {}", r.about)
            };
            let mut lines = vec![format!(
                "{}{about}  (choice recipe, {})",
                r.name, r.human_view
            )];
            let variants: Vec<String> = r
                .variants
                .iter()
                .map(|(k, argv)| format!("{k} = {}", argv.join(" ")))
                .collect();
            lines.push(format!("  variants: {}", variants.join(" | ")));
            lines.push(format!("  cwds: {}", r.cwds.join(", ")));
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render plain node recipes together with choice recipes; a broken
/// `puppets.styx` appends a warning line instead of hiding plain recipes.
pub fn render_combined_recipes(
    plain: &moco_job::wire::RecipesReply,
    choices: Result<&ChoiceRecipesReply, &ShimError>,
) -> String {
    match choices {
        Ok(choices_reply) => {
            if plain.recipes.is_empty() && choices_reply.recipes.is_empty() {
                return crate::jobs::render_recipes(plain);
            }
            let mut parts = Vec::new();
            if !plain.recipes.is_empty() {
                parts.push(crate::jobs::render_recipes(plain));
            }
            if !choices_reply.recipes.is_empty() {
                parts.push(render_choice_recipes(choices_reply));
            }
            parts.join("\n\n")
        }
        Err(error) => {
            let base = crate::jobs::render_recipes(plain);
            format!("{base}\n\nchoice recipes unavailable: {error}")
        }
    }
}

/// Start a `node_recipe`: takes the choice path only when `variant` or `cwd` is
/// supplied (zero extra round-trips for plain recipes). If a plain recipe start
/// fails and the name is a declared choice recipe, returns an error listing the
/// required `variant` and `cwd` choices.
#[allow(clippy::too_many_arguments)]
pub async fn start_node_recipe(
    hub: &HubClient,
    target: Target,
    job_connector: &str,
    puppets_connector: &str,
    name: String,
    variant: Option<String>,
    cwd: Option<String>,
    worktree: bool,
    caller: moco_job::wire::WireCaller,
    caller_cwd: String,
) -> Result<crate::jobs::Started, ShimError> {
    if variant.is_some() || cwd.is_some() || worktree {
        let reply = start(
            hub,
            target.clone(),
            puppets_connector,
            &StartChoiceRequest {
                name,
                variant,
                cwd,
                caller_cwd,
                worktree,
                pooled: false,
            },
        )
        .await?;
        let mut started = crate::jobs::probe_started(hub, target, job_connector, reply.id).await?;
        started.worktree = reply.worktree;
        started.branch = reply.branch;
        return Ok(started);
    }

    match crate::jobs::start_named_gated(
        hub,
        target.clone(),
        job_connector,
        moco_job::wire::StartNamedRequest {
            node_recipe: true,
            name: name.clone(),
            caller,
        },
    )
    .await
    {
        Ok(started) => Ok(started),
        Err(orig) => {
            if let Ok(choices) = list_best_effort(hub, target, puppets_connector).await
                && let Some(recipe) = choices.recipes.iter().find(|r| r.name == name)
            {
                let variants: Vec<&str> = recipe.variants.keys().map(String::as_str).collect();
                return Err(ShimError::Hub(format!(
                    "recipe '{name}' is a choice recipe and requires `variant` and `cwd`; \
                     allowed variants: {}; allowed cwds: {}",
                    variants.join(", "),
                    recipe.cwds.join(", ")
                )));
            }
            Err(orig)
        }
    }
}
