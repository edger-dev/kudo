//! Declarative `.styx` job specification for `kudo-runner`.
//!
//! implements: 92ae7831a2121f91ba742bd21be4b4e7050440c2ec6dbbda44dcb2329dfcd129@92ae7831a2121f91ba742bd21be4b4e7050440c2ec6dbbda44dcb2329dfcd129

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use facet::Facet;

use crate::template::{self, TemplateError};

pub const DEFAULT_CONCURRENCY: usize = 1;
pub const DEFAULT_MAX_RETRIES: u32 = 1;
pub const DEFAULT_ACQUIRE_RETRIES: u32 = 1;
pub const DEFAULT_CLAIM_TTL_SECS: i64 = 1800;
pub const DEFAULT_REPLY_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;

fn default_concurrency() -> usize {
    DEFAULT_CONCURRENCY
}
fn default_max_retries() -> u32 {
    DEFAULT_MAX_RETRIES
}
fn default_acquire_retries() -> u32 {
    DEFAULT_ACQUIRE_RETRIES
}
fn default_claim_ttl_secs() -> i64 {
    DEFAULT_CLAIM_TTL_SECS
}
fn default_reply_timeout_secs() -> u64 {
    DEFAULT_REPLY_TIMEOUT_SECS
}
fn default_command_timeout_secs() -> u64 {
    DEFAULT_COMMAND_TIMEOUT_SECS
}
fn default_poll_interval_secs() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}
fn default_true() -> bool {
    true
}

/// Puppet worker configuration inside a job spec.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpec {
    pub node: String,
    pub variant: String,
    pub cwd: String,
    #[facet(default = default_true())]
    pub worktree: bool,
    pub prompt_template: String,
    #[facet(default)]
    pub retry_template: Option<String>,
}

/// Runner-enforced Gate 1 verification command.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct VerifySpec {
    pub argv: Vec<String>,
    #[facet(default)]
    pub node: Option<String>,
    #[facet(default)]
    pub cwd: Option<String>,
    #[facet(default = default_command_timeout_secs())]
    pub timeout_secs: u64,
}

/// Serialized fan-in integration command.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct IntegrateSpec {
    pub argv: Vec<String>,
    #[facet(default)]
    pub node: Option<String>,
    #[facet(default)]
    pub cwd: Option<String>,
    #[facet(default = default_command_timeout_secs())]
    pub timeout_secs: u64,
}

/// Optional command run once after >=1 items succeed and the queue drains
/// (e.g. rebuilding a static songbook or publishing artifacts).
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct PostBatchSpec {
    pub argv: Vec<String>,
    #[facet(default)]
    pub node: Option<String>,
    #[facet(default)]
    pub cwd: Option<String>,
    #[facet(default = default_command_timeout_secs())]
    pub timeout_secs: u64,
}

/// A validated declarative batch job specification.
#[derive(Facet, Debug, Clone, PartialEq, Eq)]
pub struct JobSpec {
    pub name: String,
    pub context: String,
    #[facet(default = default_concurrency())]
    pub concurrency: usize,
    #[facet(default = default_max_retries())]
    pub max_retries: u32,
    #[facet(default = default_acquire_retries())]
    pub acquire_retries: u32,
    #[facet(default = default_claim_ttl_secs())]
    pub claim_ttl_secs: i64,
    #[facet(default = default_reply_timeout_secs())]
    pub reply_timeout_secs: u64,
    #[facet(default = default_poll_interval_secs())]
    pub poll_interval_secs: u64,
    pub worker: WorkerSpec,
    #[facet(default)]
    pub verify: Option<VerifySpec>,
    #[facet(default)]
    pub integrate: Option<IntegrateSpec>,
    #[facet(default)]
    pub post_batch: Option<PostBatchSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecError {
    Io(String),
    Parse(String),
    Validation(String),
    Template(TemplateError),
}

impl fmt::Display for SpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "failed to read job spec: {msg}"),
            Self::Parse(msg) => write!(f, "failed to parse job spec: {msg}"),
            Self::Validation(msg) => write!(f, "invalid job spec: {msg}"),
            Self::Template(err) => write!(f, "invalid template in job spec: {err}"),
        }
    }
}

impl std::error::Error for SpecError {}

impl From<TemplateError> for SpecError {
    fn from(value: TemplateError) -> Self {
        Self::Template(value)
    }
}

impl JobSpec {
    /// Load and validate a `.styx` job spec from disk.
    pub fn from_file(path: &Path) -> Result<Self, SpecError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|err| SpecError::Io(format!("{}: {err}", path.display())))?;
        Self::parse(&raw)
    }

    /// Parse and validate a `.styx` job spec from text.
    pub fn parse(input: &str) -> Result<Self, SpecError> {
        let spec = facet_styx::from_str::<Self>(input)
            .map_err(|err| SpecError::Parse(err.to_string()))?;
        spec.validate()?;
        Ok(spec)
    }

    /// Validate all structural invariants and template syntax.
    pub fn validate(&self) -> Result<(), SpecError> {
        if self.name.trim().is_empty() {
            return Err(SpecError::Validation("`name` must not be empty".into()));
        }
        if self.context.trim().is_empty() {
            return Err(SpecError::Validation("`context` must not be empty".into()));
        }
        if self.concurrency == 0 {
            return Err(SpecError::Validation("`concurrency` must be >= 1".into()));
        }
        if self.claim_ttl_secs <= 0 {
            return Err(SpecError::Validation(
                "`claim_ttl_secs` must be > 0".into(),
            ));
        }
        if self.reply_timeout_secs == 0 {
            return Err(SpecError::Validation(
                "`reply_timeout_secs` must be > 0".into(),
            ));
        }
        if self.worker.node.trim().is_empty() {
            return Err(SpecError::Validation(
                "`worker.node` must not be empty".into(),
            ));
        }
        if self.worker.variant.trim().is_empty() {
            return Err(SpecError::Validation(
                "`worker.variant` must not be empty".into(),
            ));
        }
        if self.worker.cwd.trim().is_empty() {
            return Err(SpecError::Validation(
                "`worker.cwd` must not be empty".into(),
            ));
        }
        if self.worker.prompt_template.trim().is_empty() {
            return Err(SpecError::Validation(
                "`worker.prompt_template` must not be empty".into(),
            ));
        }

        // Validate template syntax across every template field.
        let _ = template::extract_keys(&self.worker.prompt_template)?;
        if let Some(retry) = &self.worker.retry_template {
            let _ = template::extract_keys(retry)?;
        }
        if let Some(verify) = &self.verify {
            if verify.argv.is_empty() {
                return Err(SpecError::Validation(
                    "`verify.argv` must not be empty".into(),
                ));
            }
            if verify.timeout_secs == 0 {
                return Err(SpecError::Validation(
                    "`verify.timeout_secs` must be > 0".into(),
                ));
            }
            for arg in &verify.argv {
                let _ = template::extract_keys(arg)?;
            }
        }
        if let Some(integrate) = &self.integrate {
            if integrate.argv.is_empty() {
                return Err(SpecError::Validation(
                    "`integrate.argv` must not be empty".into(),
                ));
            }
            if integrate.timeout_secs == 0 {
                return Err(SpecError::Validation(
                    "`integrate.timeout_secs` must be > 0".into(),
                ));
            }
            for arg in &integrate.argv {
                let _ = template::extract_keys(arg)?;
            }
        }
        if let Some(post_batch) = &self.post_batch {
            if post_batch.argv.is_empty() {
                return Err(SpecError::Validation(
                    "`post_batch.argv` must not be empty".into(),
                ));
            }
            if post_batch.timeout_secs == 0 {
                return Err(SpecError::Validation(
                    "`post_batch.timeout_secs` must be > 0".into(),
                ));
            }
        }
        Ok(())
    }

    /// Return all non-built-in `{{key}}` names required in each item's JSON payload.
    pub fn required_item_keys(&self) -> Result<BTreeSet<String>, SpecError> {
        let mut all = template::extract_keys(&self.worker.prompt_template)?;
        if let Some(retry) = &self.worker.retry_template {
            all.extend(template::extract_keys(retry)?);
        }
        if let Some(verify) = &self.verify {
            for arg in &verify.argv {
                all.extend(template::extract_keys(arg)?);
            }
        }
        if let Some(integrate) = &self.integrate {
            for arg in &integrate.argv {
                all.extend(template::extract_keys(arg)?);
            }
        }
        all.retain(|key| !template::is_builtin(key));
        Ok(all)
    }

    /// Default retry prompt template when `worker.retry_template` is omitted.
    pub fn retry_template(&self) -> &str {
        self.worker.retry_template.as_deref().unwrap_or(
            "Gate 1 verification failed on attempt {{attempt}}.\n\nVerifier output:\n{{prev_error}}\n\nFix all reported issues in your worktree and reply when ready.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
name "guitar-songbook"
context "guitar-songbook"
concurrency 3
max_retries 2

worker {
  node "edger::yolo"
  variant "claude"
  cwd "/home/yj/agents/amateurguitor/tabs-cn"
  worktree true
  prompt_template "Convert {{title}} ({{artist}}) from {{source_ref}} into {{target_path}}."
}

verify {
  argv ("tab_check" "{{target_path}}" "--strict")
  node "edger::yolo"
  timeout_secs 120
}

integrate {
  argv ("scripts/integrate-song.sh" "{{worktree}}" "{{branch}}" "{{slug}}")
  timeout_secs 300
}
"#;

    #[test]
    fn parses_valid_spec_and_extracts_required_keys() -> Result<(), SpecError> {
        let spec = JobSpec::parse(SAMPLE)?;
        assert_eq!(spec.name, "guitar-songbook");
        assert_eq!(spec.concurrency, 3);
        assert_eq!(spec.max_retries, 2);
        assert_eq!(spec.claim_ttl_secs, DEFAULT_CLAIM_TTL_SECS);
        let keys = spec.required_item_keys()?;
        let expected: BTreeSet<String> = ["artist", "slug", "source_ref", "target_path", "title"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(keys, expected);
        Ok(())
    }

    #[test]
    fn rejects_zero_concurrency() {
        let raw = r#"
name "bad"
context "ctx"
concurrency 0
worker {
  node "edger::yolo"
  variant "claude"
  cwd "/tmp"
  prompt_template "Do {{x}}"
}
"#;
        let err = JobSpec::parse(raw);
        assert!(matches!(err, Err(SpecError::Validation(_))));
    }

    #[test]
    fn rejects_empty_verify_argv() {
        let raw = r#"
name "bad"
context "ctx"
worker {
  node "edger::yolo"
  variant "claude"
  cwd "/tmp"
  prompt_template "Do {{x}}"
}
verify {
  argv ()
}
"#;
        let err = JobSpec::parse(raw);
        assert!(matches!(err, Err(SpecError::Validation(_))));
    }

    #[test]
    fn rejects_unclosed_template_placeholder() {
        let raw = r#"
name "bad"
context "ctx"
worker {
  node "edger::yolo"
  variant "claude"
  cwd "/tmp"
  prompt_template "Do {{unclosed"
}
"#;
        let err = JobSpec::parse(raw);
        assert!(matches!(err, Err(SpecError::Template(_))));
    }
}
