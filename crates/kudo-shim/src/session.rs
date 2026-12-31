//! The shim's acknowledged local session mailbox.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use hub_protocol::{HubError, SessionInfo, SessionMessage, SessionService};
use kudo_agent::{SessionMailbox, SessionSetup};

#[derive(Default)]
struct Memory {
    pending: Vec<SessionMessage>,
    seen: HashMap<String, u64>,
}

#[derive(Clone)]
enum Storage {
    Memory(Arc<Mutex<Memory>>),
    Files(SessionMailbox),
}

/// The directory that holds every session's mailbox for this shim: the store's
/// leases directory for a context-bound session, else the per-user session state.
pub fn mailbox_parent(setup: Option<&SessionSetup>) -> std::path::PathBuf {
    match setup {
        Some(setup) => setup.leases_dir(),
        None => std::env::var(kudo_agent::env::STORE_ENV)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::var("XDG_STATE_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|_| {
                        std::env::var("HOME")
                            .map(std::path::PathBuf::from)
                            .unwrap_or_else(|_| std::env::temp_dir())
                            .join(".local/state")
                    })
                    .join("kudo/sessions")
            })
            .join("leases"),
    }
}

/// The receiving end of `SessionService` for one shim.
#[derive(Clone)]
pub struct SessionInbox {
    storage: Storage,
    info: Option<SessionInfo>,
}

impl Default for SessionInbox {
    fn default() -> Self {
        Self {
            storage: Storage::Memory(Arc::default()),
            info: None,
        }
    }
}

impl SessionInbox {
    pub fn new(info: &SessionInfo) -> Self {
        Self {
            info: Some(info.clone()),
            ..Self::default()
        }
    }

    pub fn shared(setup: Option<&SessionSetup>, info: &SessionInfo) -> Self {
        Self::shared_at(mailbox_parent(setup), info)
    }

    pub fn shared_at(parent: std::path::PathBuf, info: &SessionInfo) -> Self {
        Self {
            storage: Storage::Files(SessionMailbox::new(&parent, &info.id)),
            info: Some(info.clone()),
        }
    }

    pub fn take(&self) -> Result<Vec<SessionMessage>, String> {
        match &self.storage {
            Storage::Memory(messages) => Ok(std::mem::take(
                &mut messages
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pending,
            )),
            Storage::Files(mailbox) => mailbox.take().map_err(|error| error.to_string()),
        }
    }

    /// Claim only matching mail, leaving its neighbors in place.
    pub fn take_where(
        &self,
        limit: usize,
        predicate: impl Fn(&SessionMessage) -> bool,
    ) -> Result<Vec<SessionMessage>, String> {
        match &self.storage {
            Storage::Memory(messages) => {
                let mut messages = messages
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Ok(messages
                    .pending
                    .extract_if(.., |message| predicate(message))
                    .take(limit)
                    .collect())
            }
            Storage::Files(mailbox) => mailbox
                .take_where(limit, predicate)
                .map_err(|error| error.to_string()),
        }
    }
}

// implements: 223cbac51b156623cf7320eb634f7ff85ada8df1a4a19872d025903e7a1b74dc@813b113a63960d80de27595b2a25ae190ad9b06b460512b92cb916b3c4fa1888
impl SessionService for SessionInbox {
    async fn ping(&self) -> Result<SessionInfo, HubError> {
        self.info
            .clone()
            .ok_or_else(|| HubError::Rejected("session identity unavailable".into()))
    }

    async fn deliver(&self, message: SessionMessage) -> Result<(), HubError> {
        match &self.storage {
            Storage::Memory(messages) => {
                let text = facet_json::to_string(&message)
                    .map_err(|error| HubError::Rejected(error.to_string()))?;
                let mut hasher = DefaultHasher::new();
                text.hash(&mut hasher);
                let fingerprint = hasher.finish();
                let mut messages = messages
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match messages.seen.get(&message.id) {
                    Some(existing) if *existing == fingerprint => return Ok(()),
                    Some(_) => {
                        return Err(HubError::Rejected(format!(
                            "message id {:?} already has different content",
                            message.id
                        )));
                    }
                    None => {
                        messages.seen.insert(message.id.clone(), fingerprint);
                        messages.pending.push(message);
                    }
                }
            }
            Storage::Files(mailbox) => mailbox
                .deliver(&message)
                .map_err(|error| HubError::Rejected(error.to_string()))?,
        }
        Ok(())
    }
}
