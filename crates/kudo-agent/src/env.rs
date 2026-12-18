//! Environment shared by a context-bound agent session, its shim, and its node.

use std::path::PathBuf;

use kudo_context::ContextId;

/// The context store's directory.
pub const STORE_ENV: &str = "KUDO_CONTEXT_STORE";
/// The context store's mirror, as a URL (`s3://bucket/prefix`, `file:///dir`).
pub const MIRROR_ENV: &str = "KUDO_CONTEXT_MIRROR";
/// The mirror S3 client's dedicated HTTP proxy, if direct access is unsuitable.
pub const MIRROR_PROXY_ENV: &str = "KINORA_MIRROR_PROXY";
/// The bound context's id.
pub const CONTEXT_ENV: &str = "KUDO_CONTEXT";
/// The agent session's id.
pub const LEASE_ENV: &str = "KUDO_LEASE";

/// Everything a context-bound agent session needs to find its context and records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSetup {
    pub store_dir: PathBuf,
    pub context: ContextId,
    pub lease: String,
}

impl SessionSetup {
    /// Read a setup through `lookup`; `None` when the session has no bound context.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        Some(Self {
            store_dir: PathBuf::from(lookup(STORE_ENV)?),
            context: ContextId(lookup(CONTEXT_ENV)?),
            lease: lookup(LEASE_ENV)?,
        })
    }

    /// Read a setup from this process's environment.
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// The session records' directory, beside the store.
    pub fn leases_dir(&self) -> PathBuf {
        self.store_dir.join("leases")
    }
}

/// The node's own name, in its environment.
pub const NODE_ID_ENV: &str = "NODE_ID";

/// This node's name, as the hub knows it: `NODE_ID`, else the machine's
/// hostname (`/etc/hostname`, then the kernel's), else `unnamed`.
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
    let named = |value: Option<String>| {
        value
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    named(var(NODE_ID_ENV))
        .or_else(|| named(read("/etc/hostname")))
        .or_else(|| named(read("/proc/sys/kernel/hostname")))
        .unwrap_or_else(|| "unnamed".to_owned())
}
