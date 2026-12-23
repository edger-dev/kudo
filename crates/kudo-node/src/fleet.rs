//! The embedded fleet: `moco-hub` and the RFC-0008 fleet cells on `kudo-node`.
//!
//! `kudo-node` already owns one `Arc<JobRegistry>` (`jobs-0`) under its one
//! `node_id`. On a dev/agent host, running `moco-node` alongside it would mean
//! a second daemon, a second node identity, and a second job registry. This
//! module mounts `repo-0` (`RepoConnector`), `nix-0` (`NixConnector`), and
//! optionally `incus-0` (`IncusConnector`) onto the *same* registry and
//! registers them with a `FleetStatusPublisher`, so fleet mutations (`sync`,
//! `update`, `snapshot`, `restore`) are ordinary `jobs-0` jobs with full audit
//! and live tailing.
//!
//! Retention is opt-in: `KUDO_FLEET_CONFIG` points at a Styx file (the
//! `moco-node` file shape: `repos`, `nix`, `incus`, `status_interval_secs`,
//! `proxy_env`), and `KUDO_FLEET_ENABLED=1` auto-detects Nix profile generations
//! with no repos and no incus. With neither set, [`FleetConfig::from_env`]
//! returns `Ok(None)` and `kudo-node` behaves exactly as before.
//!
//! implements: kudo-node-embeds-fleet-cells
//! task: hub-fleet-slice-4-kudo

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use facet::Facet;
use moco_hub::{
    FleetStatusPublisher, IncusConnector, NixConnector, RepoConnector, SharedConnector,
    StatusTriggerRx, status_trigger_channel,
};
use moco_incus::{IncusConfig, IncusEngine};
use moco_job::JobRegistry;
use moco_nix::{NixConfig, NixEngine, Platform};
use moco_repo::{RepoConfig, RepoEngine};
use node::Connectors;
use node::connector::Connector;

/// The env var naming a Styx fleet config file (the `moco-node` file shape).
pub const FLEET_CONFIG_ENV: &str = "KUDO_FLEET_CONFIG";
/// Set to `1` to auto-detect Nix profile generations with no repos and no incus.
pub const FLEET_ENABLED_ENV: &str = "KUDO_FLEET_ENABLED";
/// Optional override of the retained status publish interval, in seconds.
pub const FLEET_STATUS_INTERVAL_ENV: &str = "KUDO_FLEET_STATUS_INTERVAL_SECS";

/// Default interval between periodic retained status snapshots.
pub const DEFAULT_STATUS_INTERVAL_SECS: u64 = 60;

/// Connector ids the embedded fleet cells are mounted under.
pub const REPO_CONNECTOR: &str = "repo-0";
pub const NIX_CONNECTOR: &str = "nix-0";
pub const INCUS_CONNECTOR: &str = "incus-0";

/// Fleet cell names in the `fleet.<node>.<cell>` status topic.
const REPO_CELL: &str = "repo";
const NIX_CELL: &str = "nix";
const INCUS_CELL: &str = "incus";

/// One repository entry in a fleet Styx config file.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct RepoFileConfig {
    pub name: String,
    pub path: String,
    #[facet(default = default_branch())]
    pub branch: String,
    #[facet(default)]
    pub auto_sync: bool,
}

fn default_branch() -> String {
    "main".to_string()
}

/// Optional `nix` section in a fleet Styx config file.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct NixFileConfig {
    #[facet(default = true)]
    pub enabled: bool,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub platform: Option<String>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub current_system: Option<String>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub system_profiles_dir: Option<String>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub home_manager_profile: Option<String>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub flake_repo: Option<String>,
    #[facet(default)]
    pub auto_update: bool,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub require_external_confirm: Option<bool>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub rollback_timeout_secs: Option<u64>,
}

/// Optional `incus` section in a fleet Styx config file.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct IncusFileConfig {
    #[facet(default = true)]
    pub enabled: bool,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub incus_bin: Option<String>,
    #[facet(default)]
    pub self_node_ids: BTreeMap<String, String>,
}

/// Root Styx config file schema (`KUDO_FLEET_CONFIG`).
#[derive(Facet, Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetFileConfig {
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub status_interval_secs: Option<u64>,
    #[facet(default)]
    pub proxy_env: BTreeMap<String, String>,
    #[facet(default)]
    pub repos: Vec<RepoFileConfig>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub nix: Option<NixFileConfig>,
    #[facet(default, skip_serializing_if = Option::is_none)]
    pub incus: Option<IncusFileConfig>,
}

/// Resolved fleet configuration for one `kudo-node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetConfig {
    pub status_interval: Duration,
    pub proxy_env: BTreeMap<String, String>,
    pub repos: Vec<RepoConfig>,
    pub nix: Option<NixConfig>,
    pub incus: Option<IncusConfig>,
}

/// Why the fleet configuration could not be loaded.
#[derive(Debug)]
pub enum FleetError {
    FileRead {
        path: String,
        source: std::io::Error,
    },
    FileParse {
        path: String,
        detail: String,
    },
    InvalidEnv {
        var: String,
        detail: String,
    },
    InvalidValue {
        field: String,
        detail: String,
    },
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FleetError::FileRead { path, source } => {
                write!(f, "failed to read fleet config file {path}: {source}")
            }
            FleetError::FileParse { path, detail } => {
                write!(f, "failed to parse Styx fleet config file {path}: {detail}")
            }
            FleetError::InvalidEnv { var, detail } => {
                write!(f, "invalid environment variable {var}: {detail}")
            }
            FleetError::InvalidValue { field, detail } => {
                write!(f, "invalid fleet configuration field `{field}`: {detail}")
            }
        }
    }
}

impl std::error::Error for FleetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FleetError::FileRead { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl FleetConfig {
    /// Load the fleet configuration from `KUDO_FLEET_CONFIG` /
    /// `KUDO_FLEET_ENABLED` / `KUDO_FLEET_STATUS_INTERVAL_SECS`.
    ///
    /// Returns `Ok(None)` when neither enabling variable is set (or `ENABLED` is
    /// not `1`), which keeps `kudo-node`'s pre-Slice-4B behaviour.
    pub fn from_env() -> Result<Option<Self>, FleetError> {
        Self::from_env_with(|k| std::env::var(k).ok())
    }

    /// As [`Self::from_env`], with an injectable environment lookup.
    pub fn from_env_with(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, FleetError> {
        let nonempty = |key: &str| lookup(key).filter(|v| !v.trim().is_empty());

        if let Some(path) = nonempty(FLEET_CONFIG_ENV) {
            let raw = std::fs::read_to_string(&path).map_err(|source| FleetError::FileRead {
                path: path.clone(),
                source,
            })?;
            let file = facet_styx::from_str::<FleetFileConfig>(&raw).map_err(|err| {
                FleetError::FileParse {
                    path,
                    detail: err.to_string(),
                }
            })?;
            let interval_secs = match nonempty(FLEET_STATUS_INTERVAL_ENV) {
                Some(raw) => parse_interval_env(&raw)?,
                None => resolve_interval(file.status_interval_secs)?,
            };
            return Ok(Some(resolve(
                file,
                Duration::from_secs(interval_secs),
                true,
            )?));
        }

        if nonempty(FLEET_ENABLED_ENV).as_deref() == Some("1") {
            let interval_secs = match nonempty(FLEET_STATUS_INTERVAL_ENV) {
                Some(raw) => parse_interval_env(&raw)?,
                None => DEFAULT_STATUS_INTERVAL_SECS,
            };
            // Auto-detect: Nix profile generations only, no repos, no incus.
            let file = FleetFileConfig {
                status_interval_secs: None,
                proxy_env: BTreeMap::new(),
                repos: Vec::new(),
                nix: None,
                incus: None,
            };
            return Ok(Some(resolve(
                file,
                Duration::from_secs(interval_secs),
                false,
            )?));
        }

        Ok(None)
    }

    /// Parse a fleet config directly from Styx text (the file shape), with the
    /// default interval unless `status_interval_secs` is present.
    pub fn from_styx(input: &str) -> Result<Self, FleetError> {
        let file = facet_styx::from_str::<FleetFileConfig>(input).map_err(|err| {
            FleetError::FileParse {
                path: "<inline>".to_string(),
                detail: err.to_string(),
            }
        })?;
        let secs = resolve_interval(file.status_interval_secs)?;
        resolve(file, Duration::from_secs(secs), true)
    }

    /// Interval between periodic retained status snapshots.
    pub fn status_interval(&self) -> Duration {
        self.status_interval
    }

    /// Configured git repositories.
    pub fn repos(&self) -> &[RepoConfig] {
        &self.repos
    }

    /// Proxy environment forwarded to git commands and sync jobs.
    pub fn proxy_env(&self) -> &BTreeMap<String, String> {
        &self.proxy_env
    }
}

fn parse_interval_env(raw: &str) -> Result<u64, FleetError> {
    let secs = raw.parse::<u64>().map_err(|err| FleetError::InvalidEnv {
        var: FLEET_STATUS_INTERVAL_ENV.to_string(),
        detail: format!("expected positive integer seconds, got `{raw}`: {err}"),
    })?;
    if secs == 0 {
        return Err(FleetError::InvalidEnv {
            var: FLEET_STATUS_INTERVAL_ENV.to_string(),
            detail: "must be >= 1 second".to_string(),
        });
    }
    Ok(secs)
}

fn resolve_interval(configured: Option<u64>) -> Result<u64, FleetError> {
    match configured {
        Some(0) => Err(FleetError::InvalidValue {
            field: "status_interval_secs".to_string(),
            detail: "must be >= 1 second".to_string(),
        }),
        Some(secs) => Ok(secs),
        None => Ok(DEFAULT_STATUS_INTERVAL_SECS),
    }
}

/// Resolve a parsed file into a [`FleetConfig`]. When `auto_detect_nix` is
/// false (the `KUDO_FLEET_ENABLED=1` path) a missing `nix` section still
/// auto-detects, but `incus` is never mounted.
fn resolve(
    file: FleetFileConfig,
    status_interval: Duration,
    allow_incus: bool,
) -> Result<FleetConfig, FleetError> {
    let proxy_env = file.proxy_env;

    let repos = file
        .repos
        .into_iter()
        .map(|r| RepoConfig {
            name: r.name,
            path: r.path,
            branch: r.branch,
            auto_sync: r.auto_sync,
        })
        .collect();

    let nix = match file.nix {
        None => {
            let mut resolved = NixConfig::detect();
            resolved.proxy_env = proxy_env.clone();
            Some(resolved)
        }
        Some(n) if !n.enabled => None,
        Some(n) => {
            let mut resolved = NixConfig::detect();
            if let Some(ref plat) = n.platform {
                resolved.platform = parse_platform(plat)?;
            }
            if let Some(cs) = n.current_system {
                resolved.current_system = Some(PathBuf::from(cs));
            }
            if let Some(spd) = n.system_profiles_dir {
                resolved.system_profiles_dir = Some(PathBuf::from(spd));
            }
            if let Some(hm) = n.home_manager_profile {
                resolved.home_manager_profile = Some(PathBuf::from(hm));
            }
            if let Some(flake) = n.flake_repo {
                resolved.flake_repo = Some(PathBuf::from(flake));
            }
            resolved.auto_update = n.auto_update;
            if let Some(require_external_confirm) = n.require_external_confirm {
                resolved.require_external_confirm = require_external_confirm;
            }
            if let Some(secs) = n.rollback_timeout_secs {
                if secs == 0 {
                    return Err(FleetError::InvalidValue {
                        field: "nix.rollback_timeout_secs".to_string(),
                        detail: "must be >= 1 second".to_string(),
                    });
                }
                resolved.default_rollback_timeout_secs = Some(secs);
            }
            resolved.proxy_env = proxy_env.clone();
            Some(resolved)
        }
    };

    let incus = match file.incus {
        Some(i) if i.enabled && allow_incus => Some(IncusConfig {
            self_node_ids: i.self_node_ids,
            incus_bin: i.incus_bin.map(PathBuf::from),
            proxy_env: proxy_env.clone(),
            ..Default::default()
        }),
        _ => None,
    };

    Ok(FleetConfig {
        status_interval,
        proxy_env,
        repos,
        nix,
        incus,
    })
}

fn parse_platform(raw: &str) -> Result<Platform, FleetError> {
    match raw.to_ascii_lowercase().as_str() {
        "nixos" => Ok(Platform::NixOS),
        "darwin" => Ok(Platform::Darwin),
        "standalone_hm" | "standalone-hm" | "standalonehm" => Ok(Platform::StandaloneHM),
        other => Err(FleetError::InvalidValue {
            field: "nix.platform".to_string(),
            detail: format!(
                "unsupported platform `{other}` (expected `nixos`, `darwin`, or `standalone_hm`)"
            ),
        }),
    }
}

/// The mounted fleet: shared connectors for `Connectors`, plus the retained
/// status publisher and its trigger receiver for [`moco_hub::run_connected_session`].
pub struct MountedFleet {
    /// Publishes `fleet.<node_id>.<cell>` retained snapshots.
    pub publisher: FleetStatusPublisher,
    /// Receives on-demand republish triggers (after fetch/sync/update).
    pub trigger_rx: StatusTriggerRx,
    /// Interval between periodic retained snapshots.
    pub interval: Duration,
}

/// Mount the configured fleet cells onto `connectors` and register each with a
/// [`FleetStatusPublisher`], all sharing `jobs` — `kudo-node`'s existing
/// `Arc<JobRegistry>` (`jobs-0`), so fleet mutations run on the same governed
/// substrate and audit log as every other job.
pub fn mount_fleet(
    cfg: &FleetConfig,
    node_id: &str,
    jobs: Arc<JobRegistry>,
    connectors: &mut Connectors,
) -> Result<MountedFleet, FleetError> {
    let (trigger, trigger_rx) = status_trigger_channel();
    let mut publisher = FleetStatusPublisher::new(node_id.to_string());

    if !cfg.repos.is_empty() {
        let repo_engine = RepoEngine::new(cfg.repos.clone())
            .with_proxy_env(cfg.proxy_env.clone())
            .with_jobs(Arc::clone(&jobs));
        let repo: Arc<dyn Connector> = Arc::new(
            RepoConnector::new(REPO_CONNECTOR, Arc::new(repo_engine))
                .with_status_trigger(trigger.clone()),
        );
        connectors.register(Box::new(SharedConnector(Arc::clone(&repo))));
        publisher.register(REPO_CELL, repo);
    }

    if let Some(nix_cfg) = &cfg.nix {
        let nix_engine = NixEngine::new(nix_cfg.clone()).with_jobs(Arc::clone(&jobs));
        let nix: Arc<dyn Connector> = Arc::new(
            NixConnector::new(NIX_CONNECTOR, Arc::new(nix_engine))
                .with_status_trigger(trigger.clone()),
        );
        connectors.register(Box::new(SharedConnector(Arc::clone(&nix))));
        publisher.register(NIX_CELL, nix);
    }

    if let Some(incus_cfg) = &cfg.incus {
        let incus_engine = IncusEngine::new(incus_cfg.clone()).with_jobs(Arc::clone(&jobs));
        let incus: Arc<dyn Connector> = Arc::new(
            IncusConnector::new(INCUS_CONNECTOR, Arc::new(incus_engine))
                .with_status_trigger(trigger),
        );
        connectors.register(Box::new(SharedConnector(Arc::clone(&incus))));
        publisher.register(INCUS_CELL, incus);
    }

    Ok(MountedFleet {
        publisher,
        trigger_rx,
        interval: cfg.status_interval,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_when_neither_env_var_is_set() {
        let cfg = FleetConfig::from_env_with(|_| None).unwrap();
        assert!(cfg.is_none());
    }

    #[test]
    fn enabled_flag_auto_detects_nix_only() {
        let cfg = FleetConfig::from_env_with(|k| match k {
            "KUDO_FLEET_ENABLED" => Some("1".to_string()),
            _ => None,
        })
        .unwrap()
        .expect("fleet enabled");
        assert!(cfg.repos().is_empty());
        assert_eq!(cfg.status_interval(), Duration::from_secs(60));
    }

    #[test]
    fn enabled_flag_honors_interval_override() {
        let cfg = FleetConfig::from_env_with(|k| match k {
            "KUDO_FLEET_ENABLED" => Some("1".to_string()),
            "KUDO_FLEET_STATUS_INTERVAL_SECS" => Some("15".to_string()),
            _ => None,
        })
        .unwrap()
        .expect("fleet enabled");
        assert_eq!(cfg.status_interval(), Duration::from_secs(15));
    }

    #[test]
    fn invalid_interval_is_rejected() {
        let err = FleetConfig::from_env_with(|k| match k {
            "KUDO_FLEET_ENABLED" => Some("1".to_string()),
            "KUDO_FLEET_STATUS_INTERVAL_SECS" => Some("0".to_string()),
            _ => None,
        })
        .unwrap_err();
        assert!(matches!(err, FleetError::InvalidEnv { .. }));
    }

    #[test]
    fn parses_styx_config_with_repos_nix_incus_and_proxy() {
        let styx = r#"
repos (
  { name "kudo", path "/srv/kudo", branch "main", auto_sync true }
)
nix {
  enabled true
  platform "nixos"
  auto_update true
  require_external_confirm true
  rollback_timeout_secs 300
}
incus {
  enabled true
  incus_bin "/usr/bin/incus"
  self_node_ids {
    yolo "node-yolo"
  }
}
status_interval_secs 45
proxy_env {
  HTTPS_PROXY "http://proxy:3128"
}
"#;
        let cfg = FleetConfig::from_styx(styx).unwrap();
        assert_eq!(cfg.repos().len(), 1);
        assert_eq!(cfg.repos()[0].name, "kudo");
        assert_eq!(cfg.repos()[0].branch, "main");
        assert!(cfg.repos()[0].auto_sync);
        assert_eq!(cfg.status_interval(), Duration::from_secs(45));
        assert_eq!(
            cfg.proxy_env().get("HTTPS_PROXY").map(String::as_str),
            Some("http://proxy:3128")
        );
        let nix = cfg.nix.as_ref().expect("nix section");
        assert_eq!(nix.platform, Platform::NixOS);
        assert_eq!(nix.default_rollback_timeout_secs, Some(300));
        assert!(nix.require_external_confirm);
        let incus = cfg.incus.as_ref().expect("incus section");
        assert_eq!(
            incus.self_node_ids.get("yolo").map(String::as_str),
            Some("node-yolo")
        );
    }

    #[test]
    fn enabled_flag_mounts_nix_only_without_repo_or_incus() {
        let cfg = FleetConfig::from_env_with(|k| match k {
            "KUDO_FLEET_ENABLED" => Some("1".to_string()),
            _ => None,
        })
        .unwrap()
        .expect("fleet enabled");
        let jobs = std::sync::Arc::new(moco_job::JobRegistry::ungoverned().unwrap());
        let mut connectors = node::Connectors::new();
        let mounted = mount_fleet(&cfg, "alpha", jobs, &mut connectors).unwrap();
        let ids: Vec<String> = connectors.descriptors().into_iter().map(|d| d.id).collect();
        assert_eq!(ids, vec!["nix-0".to_string()]);
        assert_eq!(mounted.publisher.cell_names(), vec!["nix"]);
    }

    #[test]
    fn mount_fleet_mounts_configured_repo_nix_and_incus() {
        let cfg = FleetConfig::from_styx(
            r#"
repos ( { name "fleet-repo", path "/srv/fleet-repo", branch "main" } )
nix { enabled true }
incus { enabled true }
"#,
        )
        .unwrap();
        let jobs = std::sync::Arc::new(moco_job::JobRegistry::ungoverned().unwrap());
        let mut connectors = node::Connectors::new();
        let mounted = mount_fleet(&cfg, "alpha", jobs, &mut connectors).unwrap();
        let ids: Vec<String> = connectors.descriptors().into_iter().map(|d| d.id).collect();
        assert_eq!(
            ids,
            vec![
                "incus-0".to_string(),
                "nix-0".to_string(),
                "repo-0".to_string()
            ]
        );
        assert_eq!(mounted.publisher.cell_names(), vec!["repo", "nix", "incus"]);
    }

    #[test]
    fn invalid_styx_is_rejected() {
        let err = FleetConfig::from_styx("repos ( { name ").unwrap_err();
        assert!(matches!(err, FleetError::FileParse { .. }));
    }

    #[test]
    fn zero_interval_in_config_is_rejected() {
        let err = FleetConfig::from_styx("status_interval_secs 0\n").unwrap_err();
        assert!(matches!(err, FleetError::InvalidValue { .. }));
    }
}
