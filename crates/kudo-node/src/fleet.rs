//! Embedded fleet cells (Slice 4B work in progress).

use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FleetConfig;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoFileConfig {
    pub name: String,
    pub path: String,
    pub branch: String,
    pub auto_sync: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NixFileConfig {
    pub enabled: bool,
    pub platform: Option<String>,
    pub current_system: Option<String>,
    pub system_profiles_dir: Option<String>,
    pub home_manager_profile: Option<String>,
    pub flake_repo: Option<String>,
    pub auto_update: bool,
    pub require_external_confirm: Option<bool>,
    pub rollback_timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncusFileConfig {
    pub enabled: bool,
    pub incus_bin: Option<String>,
    pub self_node_ids: std::collections::BTreeMap<String, String>,
}

#[derive(Debug)]
pub enum FleetError {
    InvalidValue { field: String, detail: String },
    InvalidEnv { var: String, detail: String },
    FileRead { path: String, detail: String },
    FileParse { path: String, detail: String },
}

impl std::fmt::Display for FleetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for FleetError {}

impl FleetConfig {
    pub fn from_env() -> Result<Option<Self>, FleetError> {
        Self::from_env_with(|k| std::env::var(k).ok())
    }
    pub fn from_env_with(_lookup: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, FleetError> {
        todo!("fleet config loading")
    }
    pub fn from_styx(_input: &str) -> Result<Self, FleetError> {
        todo!("fleet config parsing")
    }
    pub fn status_interval(&self) -> Duration {
        todo!("status interval")
    }
    pub fn repos(&self) -> &[RepoFileConfig] {
        todo!("repos")
    }
    pub fn proxy_env(&self) -> &std::collections::BTreeMap<String, String> {
        todo!("proxy env")
    }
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
repos [
  {
    name "kudo"
    path "/srv/kudo"
    branch "main"
    auto_sync true
  }
]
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
    }

    #[test]
    fn invalid_styx_is_rejected() {
        let err = FleetConfig::from_styx("repos [ { name ").unwrap_err();
        assert!(matches!(err, FleetError::FileParse { .. }));
    }

    #[test]
    fn zero_interval_in_config_is_rejected() {
        let err = FleetConfig::from_styx("status_interval_secs 0\n").unwrap_err();
        assert!(matches!(err, FleetError::InvalidValue { .. }));
    }
}

pub struct MountedFleet {
    pub publisher: moco_hub::FleetStatusPublisher,
    pub trigger_rx: moco_hub::StatusTriggerRx,
    pub interval: Duration,
}

pub fn mount_fleet(
    _cfg: &FleetConfig,
    _node_id: &str,
    _jobs: std::sync::Arc<moco_job::JobRegistry>,
    _connectors: &mut node::Connectors,
) -> Result<MountedFleet, FleetError> {
    todo!("mount fleet")
}
