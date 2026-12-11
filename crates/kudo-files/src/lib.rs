//! Shared file-transfer contract between the sending shim and the receiving
//! node's `files-0` connector.
//!
//! implements: a928b72d7104fd45b5a63f27febfa3b0b5b5e3630473b833bca59eecb6e9c9ef@9a91815d02964d045bf97dcd7d180cc70d23451f05289237969768a886fd7f8b
//! implements: 1f268cdc0602775b72ca557f158cd7338bf40cf78f707e946b63c1918dc13da0@55d0f1b0e74705fcd0637a2790f98e2a91dad2fb00277d500abb9ca0439ed5c2

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

pub const FILES_CONNECTOR: &str = "files-0";
pub const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;
pub const DEFAULT_POLICY_PATH: &str = "/etc/kudo/send-file.json";
pub const POLICY_PATH_ENV: &str = "KUDO_SEND_FILE_POLICY";
pub const SEND_MAX_BYTES_ENV: &str = "KUDO_SEND_FILE_MAX_BYTES";
pub const INCOMING_DIR_ENV: &str = "KUDO_FILES_INCOMING";
pub const INCOMING_MAX_BYTES_ENV: &str = "KUDO_FILES_MAX_BYTES";
pub const INCOMING_MAX_SENDER_BYTES_ENV: &str = "KUDO_FILES_MAX_SENDER_BYTES";
pub const INCOMING_MAX_SENDER_FILES_ENV: &str = "KUDO_FILES_MAX_SENDER_FILES";
pub const INCOMING_MAX_TOTAL_BYTES_ENV: &str = "KUDO_FILES_MAX_TOTAL_BYTES";

/// Bound the JSON header independently of the file payload.
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_FILE_NAME_BYTES: usize = 200;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The JSON header ahead of the raw file bytes in a `files-0` `receive` call.
#[derive(facet::Facet, Debug, Clone, PartialEq, Eq)]
pub struct FileHeader {
    pub transfer_id: String,
    pub file_name: String,
    pub size: u64,
    pub sha256: String,
    pub sender_session: String,
    pub sender_node: String,
    pub attestation: bool,
}

/// What the receiving node returns once the file is durably stored.
#[derive(facet::Facet, Debug, Clone, PartialEq, Eq)]
pub struct FileReceipt {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Why a file transfer or policy check was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    InvalidName(String),
    SizeCap { actual: u64, max: u64 },
    SizeMismatch { declared: u64, actual: u64 },
    ChecksumMismatch { declared: String, actual: String },
    MalformedFrame(String),
    PolicyDenied(String),
    UnsafePolicy(String),
    Collision(String),
    NotRegularFile(String),
    QuotaExceeded(String),
    Io(String),
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName(why) => write!(f, "invalid file name: {why}"),
            Self::SizeCap { actual, max } => {
                write!(f, "file is {actual} bytes, over the {max}-byte limit")
            }
            Self::SizeMismatch { declared, actual } => {
                write!(f, "declared size {declared} does not match {actual} bytes")
            }
            Self::ChecksumMismatch { declared, actual } => {
                write!(f, "sha256 mismatch: declared {declared}, computed {actual}")
            }
            Self::MalformedFrame(why) => write!(f, "malformed file frame: {why}"),
            Self::PolicyDenied(why) => write!(f, "policy denied: {why}"),
            Self::UnsafePolicy(why) => write!(f, "unsafe policy file: {why}"),
            Self::Collision(why) => write!(f, "destination already exists: {why}"),
            Self::NotRegularFile(why) => write!(f, "not a regular file: {why}"),
            Self::QuotaExceeded(why) => write!(f, "incoming quota exceeded: {why}"),
            Self::Io(why) => write!(f, "file i/o error: {why}"),
        }
    }
}

impl std::error::Error for FileError {}

impl From<std::io::Error> for FileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Lowercase hex sha256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Frame a header and raw bytes for the `files-0` `receive` method:
/// `u32` big-endian JSON header length, JSON header, then raw bytes.
pub fn encode_frame(header: &FileHeader, bytes: &[u8]) -> Result<Vec<u8>, FileError> {
    let encoded = facet_json::to_string(header)
        .map_err(|error| FileError::MalformedFrame(error.to_string()))?;
    if encoded.len() > MAX_HEADER_BYTES {
        return Err(FileError::MalformedFrame("header is too large".into()));
    }
    let header_len = u32::try_from(encoded.len())
        .map_err(|_| FileError::MalformedFrame("header is too large".into()))?;
    let mut framed = Vec::with_capacity(4 + encoded.len() + bytes.len());
    framed.extend_from_slice(&header_len.to_be_bytes());
    framed.extend_from_slice(encoded.as_bytes());
    framed.extend_from_slice(bytes);
    Ok(framed)
}

/// Decode a `files-0` `receive` payload, refusing anything over `max_bytes`
/// before allocating or copying.
pub fn decode_frame(payload: &[u8], max_bytes: u64) -> Result<(FileHeader, &[u8]), FileError> {
    let len_bytes: [u8; 4] = payload
        .get(..4)
        .ok_or_else(|| FileError::MalformedFrame("missing header length".into()))?
        .try_into()
        .map_err(|_| FileError::MalformedFrame("missing header length".into()))?;
    let header_len = u32::from_be_bytes(len_bytes) as usize;
    if header_len > MAX_HEADER_BYTES {
        return Err(FileError::MalformedFrame("header is too large".into()));
    }
    let header_end = 4 + header_len;
    let header_bytes = payload
        .get(4..header_end)
        .ok_or_else(|| FileError::MalformedFrame("truncated header".into()))?;
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|error| FileError::MalformedFrame(error.to_string()))?;
    let header: FileHeader = facet_json::from_str(header_text)
        .map_err(|error| FileError::MalformedFrame(error.to_string()))?;
    if header.size > max_bytes {
        return Err(FileError::SizeCap {
            actual: header.size,
            max: max_bytes,
        });
    }
    let body = &payload[header_end..];
    if body.len() as u64 != header.size {
        return Err(FileError::SizeMismatch {
            declared: header.size,
            actual: body.len() as u64,
        });
    }
    Ok((header, body))
}

/// The on-disk sender policy (`/etc/kudo/send-file.json`).
#[derive(facet::Facet, Debug, Clone, PartialEq, Eq)]
pub struct PolicyFile {
    pub allowed_roots: Vec<String>,
    pub allowed_destinations: Vec<String>,
    pub require_attestation: Option<bool>,
}

/// A validated sender policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPolicy {
    pub allowed_roots: Vec<PathBuf>,
    pub allowed_destinations: Vec<String>,
    pub require_attestation: bool,
    pub max_bytes: u64,
}

impl SendPolicy {
    pub fn from_json(text: &str) -> Result<Self, FileError> {
        let raw: PolicyFile = facet_json::from_str(text)
            .map_err(|error| FileError::PolicyDenied(format!("invalid policy JSON: {error}")))?;
        if raw.allowed_destinations.iter().any(|rule| {
            rule.trim().is_empty()
                || rule.contains(char::is_whitespace)
                || (rule.contains('*') && !rule.ends_with('*'))
                || rule.matches('*').count() > 1
        }) {
            return Err(FileError::PolicyDenied(
                "allowed_destinations rules must be non-empty names with at most one trailing `*`"
                    .into(),
            ));
        }
        let mut allowed_roots = Vec::with_capacity(raw.allowed_roots.len());
        for root in &raw.allowed_roots {
            let canonical = std::fs::canonicalize(root).map_err(|error| {
                FileError::PolicyDenied(format!("allowed root {root:?}: {error}"))
            })?;
            if !canonical.is_dir() {
                return Err(FileError::PolicyDenied(format!(
                    "allowed root {root:?} is not a directory"
                )));
            }
            validate_policy_root(&canonical)?;
            allowed_roots.push(canonical);
        }
        Ok(Self {
            allowed_roots,
            allowed_destinations: raw.allowed_destinations,
            require_attestation: raw.require_attestation.unwrap_or(true),
            max_bytes: DEFAULT_MAX_BYTES,
        })
    }

    /// Canonicalize `path`, require a regular file inside an allowed root, and
    /// enforce the byte cap.
    pub fn check_source(&self, path: &Path) -> Result<(PathBuf, u64), FileError> {
        let checked = self.open_source(path)?;
        Ok((checked.path, checked.size))
    }

    /// Open the source once and validate `fstat` on the open handle, so a
    /// path swap after validation cannot redirect the read or turn it into a
    /// blocking FIFO read.
    pub fn open_source(&self, path: &Path) -> Result<CheckedSource, FileError> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|error| FileError::NotRegularFile(format!("{}: {error}", path.display())))?;
        if !self
            .allowed_roots
            .iter()
            .any(|root| canonical.starts_with(root))
        {
            return Err(FileError::PolicyDenied(format!(
                "{} is outside the allowed source roots",
                canonical.display()
            )));
        }
        let file = std::fs::File::open(&canonical)
            .map_err(|error| FileError::NotRegularFile(format!("{}: {error}", path.display())))?;
        let metadata = file
            .metadata()
            .map_err(|error| FileError::NotRegularFile(format!("{}: {error}", path.display())))?;
        if !metadata.is_file() {
            return Err(FileError::NotRegularFile(path.display().to_string()));
        }
        if metadata.len() > self.max_bytes {
            return Err(FileError::SizeCap {
                actual: metadata.len(),
                max: self.max_bytes,
            });
        }
        Ok(CheckedSource {
            path: canonical,
            file,
            size: metadata.len(),
        })
    }

    pub fn check_destination(&self, session_id: &str, node: &str) -> Result<(), FileError> {
        let allowed = self
            .allowed_destinations
            .iter()
            .any(|rule| destination_matches(rule, session_id) || destination_matches(rule, node));
        if allowed {
            Ok(())
        } else {
            Err(FileError::PolicyDenied(format!(
                "destination session {session_id:?} on node {node:?} is not allowed"
            )))
        }
    }

    pub fn check_attestation(&self, attestation: bool) -> Result<(), FileError> {
        if self.require_attestation && !attestation {
            return Err(FileError::PolicyDenied(
                "attestation: true is required to confirm the file was reviewed".into(),
            ));
        }
        Ok(())
    }
}

fn destination_matches(rule: &str, value: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(prefix) => value.starts_with(prefix),
        None => rule == value,
    }
}

/// A source file already validated on its open handle.
#[derive(Debug)]
pub struct CheckedSource {
    pub path: PathBuf,
    pub file: std::fs::File,
    pub size: u64,
}

/// Bound policy reads so a misconfigured path cannot exhaust memory.
const MAX_POLICY_BYTES: u64 = 1024 * 1024;

/// Load and validate the sender policy file from one open handle, refusing a
/// symlink, a group/other-writable file, or one not owned by root.
pub fn load_policy_file(path: &Path) -> Result<SendPolicy, FileError> {
    let before = std::fs::symlink_metadata(path)
        .map_err(|error| FileError::UnsafePolicy(format!("{}: {error}", path.display())))?;
    if !before.file_type().is_file() {
        return Err(FileError::UnsafePolicy(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut file = std::fs::File::open(path)
        .map_err(|error| FileError::UnsafePolicy(format!("{}: {error}", path.display())))?;
    let metadata = file
        .metadata()
        .map_err(|error| FileError::UnsafePolicy(format!("{}: {error}", path.display())))?;
    check_policy_ownership(metadata.uid(), metadata.permissions().mode())?;
    if metadata.len() > MAX_POLICY_BYTES {
        return Err(FileError::UnsafePolicy("policy file is over 1 MiB".into()));
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file, &mut text)
        .map_err(|error| FileError::UnsafePolicy(format!("{}: {error}", path.display())))?;
    SendPolicy::from_json(&text)
}

/// Pure ownership/permission gate: a policy that restrains an agent session
/// must be owned by root and not writable by group or others. A root-run
/// session is already unrestricted, so the same rule applies uniformly without
/// needing an effective-uid syscall.
pub fn check_policy_ownership(file_uid: u32, mode: u32) -> Result<(), FileError> {
    if file_uid != 0 {
        return Err(FileError::UnsafePolicy(format!(
            "policy file is owned by uid {file_uid}, not root"
        )));
    }
    if mode & 0o022 != 0 {
        return Err(FileError::UnsafePolicy(
            "policy file is writable by group or others".into(),
        ));
    }
    Ok(())
}

/// Validate a destination file name: no separators, leading dots, `..`,
/// control characters, or overlong names.
pub fn sanitize_file_name(name: &str) -> Result<String, FileError> {
    if name.is_empty() {
        return Err(FileError::InvalidName("name is empty".into()));
    }
    if name.starts_with('.') {
        return Err(FileError::InvalidName(
            "leading dots and dot-directories are refused".into(),
        ));
    }
    if name.contains(['/', '\\']) {
        return Err(FileError::InvalidName("path separators are refused".into()));
    }
    if name.chars().any(char::is_control) {
        return Err(FileError::InvalidName(
            "control characters are refused".into(),
        ));
    }
    if name.len() > MAX_FILE_NAME_BYTES {
        return Err(FileError::InvalidName(format!(
            "name is {} bytes, over {MAX_FILE_NAME_BYTES}",
            name.len()
        )));
    }
    Ok(name.to_owned())
}

/// Map a sender session id to a safe single directory component.
pub fn sanitize_sender_dir(session_id: &str) -> Result<String, FileError> {
    if session_id.trim().is_empty() {
        return Err(FileError::InvalidName("sender session is empty".into()));
    }
    let mut out = String::with_capacity(session_id.len());
    for ch in session_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        return Err(FileError::InvalidName("sender session is empty".into()));
    }
    Ok(out)
}

/// The receiving node's bounded, atomic, never-overwriting incoming store.
#[derive(Debug, Clone)]
pub struct IncomingStore {
    pub root: PathBuf,
    pub max_bytes: u64,
    pub quota: Quota,
    /// Serializes quota check + publication so concurrent receives cannot
    /// overshoot the caps by racing between the usage scan and the hard link.
    write_lock: std::sync::Arc<std::sync::Mutex<()>>,
}

/// Per-sender and total bounds on the incoming root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quota {
    pub max_sender_bytes: u64,
    pub max_sender_files: usize,
    pub max_total_bytes: u64,
}

impl Default for Quota {
    fn default() -> Self {
        Self {
            max_sender_bytes: 64 * 1024 * 1024,
            max_sender_files: 256,
            max_total_bytes: 256 * 1024 * 1024,
        }
    }
}

/// Refuse `/`, bare home directories, and roots covering system or credential
/// paths. Specific subdirectories such as `/home/yj/shared` or
/// `/etc/home-manager` remain valid.
pub fn validate_policy_root(root: &Path) -> Result<(), FileError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|home| std::fs::canonicalize(home).ok());
    validate_policy_root_with_home(root, home.as_deref())
}

/// [`validate_policy_root`] with an explicit home directory for tests.
pub fn validate_policy_root_with_home(root: &Path, home: Option<&Path>) -> Result<(), FileError> {
    let components: Vec<_> = root.components().collect();
    if components.len() <= 1 {
        return Err(FileError::PolicyDenied(
            "allowed root `/` would allow every readable file".into(),
        ));
    }
    let first = components
        .get(1)
        .map(|component| component.as_os_str())
        .unwrap_or_default();
    if matches!(first.to_str(), Some("etc" | "nix")) && components.len() == 2 {
        return Err(FileError::PolicyDenied(format!(
            "allowed root {} covers a system directory",
            root.display()
        )));
    }
    let bare_home = (first == "root" && components.len() == 2)
        || (matches!(first.to_str(), Some("home" | "Users")) && components.len() <= 3);
    if bare_home {
        return Err(FileError::PolicyDenied(format!(
            "allowed root {} is a bare home directory; name a subdirectory",
            root.display()
        )));
    }
    let names: Vec<_> = components
        .iter()
        .skip(1)
        .map(|component| component.as_os_str())
        .collect();
    let sensitive = names
        .iter()
        .any(|name| *name == ".ssh" || *name == ".gnupg")
        || names
            .windows(2)
            .any(|pair| pair[0] == ".config" && pair[1] == "kudo")
        || root.file_name().is_some_and(|name| name == ".config");
    if sensitive || root.starts_with("/etc/kudo") || root.starts_with("/nix/store") {
        return Err(FileError::PolicyDenied(format!(
            "allowed root {} covers credentials or the sender policy",
            root.display()
        )));
    }
    let mut protected = vec![PathBuf::from("/etc/kudo"), PathBuf::from("/nix/store")];
    if let Some(home) = home {
        if root == home {
            return Err(FileError::PolicyDenied(format!(
                "allowed root {} covers the user's home directory",
                root.display()
            )));
        }
        protected.push(home.join(".ssh"));
        protected.push(home.join(".gnupg"));
        protected.push(home.join(".config/kudo"));
    }
    if protected
        .iter()
        .any(|path| root.starts_with(path) || path.starts_with(root))
    {
        return Err(FileError::PolicyDenied(format!(
            "allowed root {} is inside or contains a protected credential or policy path",
            root.display()
        )));
    }
    Ok(())
}

/// Remove `.tmp-*` files in `dir` older than five minutes relative to `now`.
pub fn sweep_stale_temps(dir: &Path, now: std::time::SystemTime) -> Result<(), FileError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let is_temp = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".tmp-"));
        if !is_temp {
            continue;
        }
        if !entry.file_type()?.is_file() {
            continue;
        }
        let metadata = entry.metadata()?;
        if let Ok(modified) = metadata.modified()
            && now
                .duration_since(modified)
                .is_ok_and(|age| age >= std::time::Duration::from_secs(300))
        {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(FileError::Io(error.to_string())),
            }
        }
    }
    Ok(())
}

impl IncomingStore {
    pub fn new(root: PathBuf, max_bytes: u64) -> Self {
        Self {
            root,
            max_bytes,
            quota: Quota::default(),
            write_lock: std::sync::Arc::default(),
        }
    }

    pub fn with_quota(root: PathBuf, max_bytes: u64, quota: Quota) -> Self {
        Self {
            root,
            max_bytes,
            quota,
            write_lock: std::sync::Arc::default(),
        }
    }

    pub fn receive(&self, header: &FileHeader, bytes: &[u8]) -> Result<FileReceipt, FileError> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if header.size > self.max_bytes {
            return Err(FileError::SizeCap {
                actual: header.size,
                max: self.max_bytes,
            });
        }
        if bytes.len() as u64 != header.size {
            return Err(FileError::SizeMismatch {
                declared: header.size,
                actual: bytes.len() as u64,
            });
        }
        let actual_sha = sha256_hex(bytes);
        if actual_sha != header.sha256 {
            return Err(FileError::ChecksumMismatch {
                declared: header.sha256.clone(),
                actual: actual_sha,
            });
        }
        let name = sanitize_file_name(&header.file_name)?;
        let sender = sanitize_sender_dir(&header.sender_session)?;
        std::fs::create_dir_all(&self.root)?;
        let root_meta = self.root.symlink_metadata()?;
        if !root_meta.file_type().is_dir() {
            return Err(FileError::Io(format!(
                "incoming root {} is not a real directory",
                self.root.display()
            )));
        }
        let dir = self.root.join(&sender);
        let mut dir_exists = false;
        match dir.symlink_metadata() {
            Ok(meta) => {
                if !meta.file_type().is_dir() {
                    return Err(FileError::Io(format!(
                        "sender directory {} is not a real directory (symlink refused)",
                        dir.display()
                    )));
                }
                dir_exists = true;
                sweep_stale_temps(&dir, std::time::SystemTime::now())?;
                let dest = dir.join(&name);
                if let Ok(meta) = dest.symlink_metadata() {
                    if !meta.file_type().is_file() {
                        return Err(FileError::Collision(format!(
                            "{} exists and is not a regular file",
                            dest.display()
                        )));
                    }
                    return self.existing_receipt(&dest, header, &actual_sha);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(FileError::Io(error.to_string())),
        }

        self.check_total_quota(header.size)?;
        if !dir_exists {
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(FileError::Io(error.to_string())),
            }
            let dir_meta = dir.symlink_metadata()?;
            if !dir_meta.file_type().is_dir() {
                return Err(FileError::Io(format!(
                    "sender directory {} is not a real directory (symlink refused)",
                    dir.display()
                )));
            }
        }
        let dest = dir.join(&name);
        self.check_sender_quota(&dir, header.size)?;

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let transfer_tag: String = sanitize_sender_dir(&header.transfer_id)?
            .chars()
            .take(32)
            .collect();
        let tmp = dir.join(format!(".tmp-{transfer_tag}-{}-{seq}", std::process::id()));
        let written = (|| -> Result<(), FileError> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            std::io::Write::write_all(&mut file, bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }

        let published = std::fs::hard_link(&tmp, &dest);
        let _ = std::fs::remove_file(&tmp);
        match published {
            Ok(()) => Ok(FileReceipt {
                path: dest.display().to_string(),
                size: header.size,
                sha256: actual_sha,
            }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.existing_receipt(&dest, header, &actual_sha)
            }
            Err(error) => Err(FileError::Io(error.to_string())),
        }
    }

    fn check_sender_quota(&self, sender_dir: &Path, incoming_size: u64) -> Result<(), FileError> {
        let (sender_files, sender_bytes) = directory_usage(sender_dir)?;
        if sender_files + 1 > self.quota.max_sender_files {
            return Err(FileError::QuotaExceeded(format!(
                "sender already holds {sender_files} files (limit {})",
                self.quota.max_sender_files
            )));
        }
        if sender_bytes.saturating_add(incoming_size) > self.quota.max_sender_bytes {
            return Err(FileError::QuotaExceeded(format!(
                "sender holds {sender_bytes} bytes + {incoming_size} incoming, over the {}-byte limit",
                self.quota.max_sender_bytes
            )));
        }
        Ok(())
    }

    fn check_total_quota(&self, incoming_size: u64) -> Result<(), FileError> {
        let mut total_bytes = 0_u64;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            sweep_stale_temps(&entry.path(), std::time::SystemTime::now())?;
            let (_, bytes) = directory_usage(&entry.path())?;
            total_bytes = total_bytes.saturating_add(bytes);
        }
        if total_bytes.saturating_add(incoming_size) > self.quota.max_total_bytes {
            return Err(FileError::QuotaExceeded(format!(
                "incoming root holds {total_bytes} bytes + {incoming_size} incoming, over the {}-byte limit",
                self.quota.max_total_bytes
            )));
        }
        Ok(())
    }

    fn existing_receipt(
        &self,
        dest: &Path,
        header: &FileHeader,
        actual_sha: &str,
    ) -> Result<FileReceipt, FileError> {
        if let Ok(existing) = std::fs::read(dest)
            && existing.len() as u64 == header.size
            && sha256_hex(&existing) == actual_sha
        {
            return Ok(FileReceipt {
                path: dest.display().to_string(),
                size: header.size,
                sha256: actual_sha.to_owned(),
            });
        }
        Err(FileError::Collision(format!(
            "{} already holds different content; pass a different file_name",
            dest.display()
        )))
    }
}

/// Count published regular files and their bytes, ignoring temp files and
/// symlinks.
fn directory_usage(dir: &Path) -> Result<(usize, u64), FileError> {
    let mut files = 0_usize;
    let mut bytes = 0_u64;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.file_type()?;
        if !meta.is_file()
            || entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(".tmp-"))
        {
            continue;
        }
        files += 1;
        bytes = bytes.saturating_add(entry.metadata()?.len());
    }
    Ok((files, bytes))
}
