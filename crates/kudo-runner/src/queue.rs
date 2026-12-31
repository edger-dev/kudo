//! Structured JSON item payloads backed by `kudo-context`.
//!
//! implements: 022c8dc5c7f127c435ba2752893fb360f8f81d2f8a0fac6e38dc63a509f0d8eb@022c8dc5c7f127c435ba2752893fb360f8f81d2f8a0fac6e38dc63a509f0d8eb

use std::collections::BTreeMap;
use std::fmt;

use kudo_context::{ContextId, ContextStore, ItemId, Now};
use serde_json::Value;

use crate::spec::{JobSpec, SpecError};

#[derive(Debug)]
pub enum QueueError {
    Spec(SpecError),
    Context(kudo_context::Error),
    Payload(String),
}

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spec(err) => write!(f, "{err}"),
            Self::Context(err) => write!(f, "context store error: {err}"),
            Self::Payload(msg) => write!(f, "invalid item payload: {msg}"),
        }
    }
}

impl std::error::Error for QueueError {}

impl From<SpecError> for QueueError {
    fn from(value: SpecError) -> Self {
        Self::Spec(value)
    }
}

impl From<kudo_context::Error> for QueueError {
    fn from(value: kudo_context::Error) -> Self {
        Self::Context(value)
    }
}

/// Convert a JSON object payload into string template variables and validate
/// that every non-built-in key required by `spec` is present.
pub fn parse_and_validate_payload(
    spec: &JobSpec,
    raw_json: &str,
) -> Result<BTreeMap<String, String>, QueueError> {
    let value: Value = serde_json::from_str(raw_json)
        .map_err(|err| QueueError::Payload(format!("not valid JSON: {err}")))?;
    let Some(obj) = value.as_object() else {
        return Err(QueueError::Payload(
            "item payload must be a JSON object".into(),
        ));
    };

    let mut vars = BTreeMap::new();
    for (k, v) in obj {
        let rendered = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        vars.insert(k.clone(), rendered);
    }

    let required = spec.required_item_keys()?;
    for key in required {
        if !vars.contains_key(&key) {
            return Err(QueueError::Payload(format!(
                "missing required field `{key}` for job spec `{}`",
                spec.name
            )));
        }
    }
    Ok(vars)
}

/// Resolve an existing context by id/prefix or exact title, or create it when
/// `create_if_missing` is true.
pub fn resolve_or_create_context(
    store: &ContextStore,
    name_or_id: &str,
    now: Now,
    create_if_missing: bool,
) -> Result<ContextId, QueueError> {
    if let Ok(id) = store.resolve_context(name_or_id) {
        return Ok(id);
    }
    for summary in store.contexts()? {
        if summary.title == name_or_id {
            return Ok(summary.id);
        }
    }
    if create_if_missing {
        let head = format!("# {name_or_id}\n\nManaged by `kudo-runner`.\n");
        Ok(store.create_context(name_or_id, &head, now)?)
    } else {
        Err(QueueError::Payload(format!(
            "context `{name_or_id}` not found"
        )))
    }
}

/// Validate a JSON item against `spec` and enqueue it in `kudo-context`.
pub fn enqueue_item(
    store: &ContextStore,
    ctx: &ContextId,
    spec: &JobSpec,
    raw_json: &str,
    after: &[ItemId],
    due: Option<Now>,
    now: Now,
) -> Result<ItemId, QueueError> {
    let _ = parse_and_validate_payload(spec, raw_json)?;
    // Canonical compact JSON string stored in `ask`.
    let parsed: Value = serde_json::from_str(raw_json)
        .map_err(|err| QueueError::Payload(format!("not valid JSON: {err}")))?;
    let compact = serde_json::to_string(&parsed)
        .map_err(|err| QueueError::Payload(format!("failed to serialize payload: {err}")))?;

    let id = if !after.is_empty() {
        store.enqueue_with_dependencies(ctx, &compact, due, after, now)?
    } else if let Some(due_at) = due {
        store.enqueue_due(ctx, &compact, Some(due_at), now)?
    } else {
        store.enqueue(ctx, &compact, now)?
    };
    Ok(id)
}

/// Snapshot of a job context's queue counts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QueueCounts {
    pub ready: usize,
    pub waiting: usize,
    pub not_yet_due: usize,
    pub submitted: usize,
}

/// Read current queue counts from `kudo-context`.
pub fn queue_counts(
    store: &ContextStore,
    ctx: &ContextId,
    now: Now,
) -> Result<QueueCounts, QueueError> {
    Ok(QueueCounts {
        ready: store.ready_count(ctx, now)?,
        waiting: store.waiting_count(ctx, now)?,
        not_yet_due: store.not_yet_due(ctx, now)?.len(),
        submitted: store.submitted_count(ctx)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> Result<JobSpec, SpecError> {
        JobSpec::parse(
            r#"
name "songs"
context "songs-ctx"
worker {
  node "edger::yolo"
  variant "claude"
  cwd "/tmp"
  prompt_template "Convert {{title}} by {{artist}}"
}
"#,
        )
    }

    #[test]
    fn validates_and_enqueues_structured_item() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = sample_spec()?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;

        let id = enqueue_item(
            &store,
            &ctx,
            &spec,
            r#"{"title":"白桦林","artist":"朴树"}"#,
            &[],
            None,
            1000,
        )?;
        assert!(!id.0.is_empty());

        let counts = queue_counts(&store, &ctx, 1000)?;
        assert_eq!(counts.ready, 1);
        assert_eq!(counts.submitted, 0);
        Ok(())
    }

    #[test]
    fn rejects_missing_required_field_at_enqueue() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = ContextStore::init(dir.path())?;
        let spec = sample_spec()?;
        let ctx = resolve_or_create_context(&store, &spec.context, 1000, true)?;

        let res = enqueue_item(&store, &ctx, &spec, r#"{"title":"白桦林"}"#, &[], None, 1000);
        assert!(matches!(res, Err(QueueError::Payload(_))));
        assert_eq!(queue_counts(&store, &ctx, 1000)?.ready, 0);
        Ok(())
    }
}
