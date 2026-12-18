//! Out-of-loop puppet progress records and signal derivation.
//!
//! Shared by `kudo-shim` (writer + status line), `kudo-node` (`puppets-0`
//! read-only `progress` RPC), and future `kudo-console` views.
//!
//! implements: 129e270bb39c4f994aa18f54a34fe77a32cb311616b479a848818ec2e500f55c@3dcd3a0c2bdc99eb292af231ad1747826661f3d4d3122a61f2c0c5b0e3e55686
//! implements: f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b@f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// Current on-disk schema version for `<session token>.progress`.
pub const PROGRESS_VERSION: u32 = 1;

/// Maximum number of recent tool call samples kept in the ring buffer.
pub const PROGRESS_RING_CAP: usize = 20;

/// Maximum characters kept in `last_target`.
pub const MAX_TARGET_CHARS: usize = 60;

/// Default window of recent calls inspected for loops.
pub const DEFAULT_LOOP_WINDOW: usize = 12;

/// Default repeat count required to flag a loop.
pub const DEFAULT_LOOP_REPEATS: usize = 4;

/// Default duration (seconds) with unchanged diff while tools keep running.
pub const DEFAULT_NO_PROGRESS_SECS: u64 = 600;

/// Default duration (seconds) with no tool call while a prompt is in flight.
pub const DEFAULT_HUNG_SECS: u64 = 300;

/// Env var overriding `loop_window`.
pub const LOOP_WINDOW_ENV: &str = "KUDO_PUPPET_LOOP_WINDOW";
/// Env var overriding `loop_repeats`.
pub const LOOP_REPEATS_ENV: &str = "KUDO_PUPPET_LOOP_REPEATS";
/// Env var overriding `no_progress_secs`.
pub const NO_PROGRESS_SECS_ENV: &str = "KUDO_PUPPET_NO_PROGRESS_SECS";
/// Env var overriding `hung_secs`.
pub const HUNG_SECS_ENV: &str = "KUDO_PUPPET_HUNG_SECS";

/// One sampled tool call in the progress ring buffer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallSample {
    pub ts: u64,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_hash: Option<String>,
}

/// Stable v1 progress record written atomically to `<puppet state dir>/<session token>.progress`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProgressRecord {
    pub version: u32,
    pub session: String,
    pub seq: u64,
    pub in_flight: bool,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_hash: Option<String>,
    pub diff_changed_at: u64,
    #[serde(default)]
    pub calls: Vec<CallSample>,
}

/// Wire request for `puppets-0` `progress`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ProgressRequest {
    #[serde(default)]
    pub sessions: Vec<String>,
}

/// Wire reply for `puppets-0` `progress`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ProgressReply {
    #[serde(default)]
    pub records: BTreeMap<String, ProgressRecord>,
}

/// Derived health signal for one puppet session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressSignal {
    Idle,
    Working,
    Loop,
    NoProgress,
    Hung,
}

impl ProgressSignal {
    pub fn tag(self) -> Option<&'static str> {
        match self {
            Self::Idle => Some("idle"),
            Self::Working => None,
            Self::Loop => Some("loop?"),
            Self::NoProgress => Some("no-progress?"),
            Self::Hung => Some("hung?"),
        }
    }
}

/// Configurable thresholds for signal derivation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressThresholds {
    pub loop_window: usize,
    pub loop_repeats: usize,
    pub no_progress_secs: u64,
    pub hung_secs: u64,
}

impl Default for ProgressThresholds {
    fn default() -> Self {
        Self {
            loop_window: DEFAULT_LOOP_WINDOW,
            loop_repeats: DEFAULT_LOOP_REPEATS,
            no_progress_secs: DEFAULT_NO_PROGRESS_SECS,
            hung_secs: DEFAULT_HUNG_SECS,
        }
    }
}

impl ProgressThresholds {
    pub fn from_env() -> Self {
        Self {
            loop_window: parse_env_usize(LOOP_WINDOW_ENV, DEFAULT_LOOP_WINDOW),
            loop_repeats: parse_env_usize(LOOP_REPEATS_ENV, DEFAULT_LOOP_REPEATS),
            no_progress_secs: parse_env_u64(NO_PROGRESS_SECS_ENV, DEFAULT_NO_PROGRESS_SECS),
            hung_secs: parse_env_u64(HUNG_SECS_ENV, DEFAULT_HUNG_SECS),
        }
    }
}

fn parse_env_usize(var: &str, default: usize) -> usize {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn parse_env_u64(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// Strip any `<peer>::` prefix and map a session id to its filesystem token.
pub fn session_token(session: &str) -> String {
    let bare = session.rsplit_once("::").map_or(session, |(_, rest)| rest);
    bare.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// True if `tool_name` can mutate the working tree (so a git diff hash should be recomputed).
pub fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        // Claude Code
        "Edit"
            | "Write"
            | "MultiEdit"
            | "NotebookEdit"
            | "Bash"
            // Codex
            | "apply_patch"
            | "shell"
            | "exec_command"
            | "write_stdin"
            // Antigravity (agy)
            | "edit_file"
            | "write_file"
            | "run_command"
    )
}

/// Extract a short human-readable target (<= 60 chars) from a tool input JSON object.
pub fn extract_target(_tool_name: &str, tool_input: &Value) -> Option<String> {
    if let Some(obj) = tool_input.as_object()
        && let (Some(server), Some(tool)) = (
            obj.get("ServerName").and_then(Value::as_str),
            obj.get("ToolName").and_then(Value::as_str),
        )
        && !server.is_empty()
        && !tool.is_empty()
    {
        let combined = format!("{server}/{tool}");
        return Some(combined.chars().take(MAX_TARGET_CHARS).collect());
    }
    let raw = if let Some(obj) = tool_input.as_object() {
        [
            "file_path",
            "path",
            "Path",
            "target_file",
            "filename",
            "command",
            "CommandLine",
            "cmd",
            "ToolName",
            "Target",
            "pattern",
            "query",
            "patch",
            "input",
        ]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
    } else {
        tool_input.as_str()
    }?;

    let flattened: String = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if flattened.is_empty() {
        return None;
    }
    let truncated: String = flattened.chars().take(MAX_TARGET_CHARS).collect();
    Some(truncated)
}

/// Compute a 16-hex SHA-256 fingerprint of `tool_name` + canonical JSON `tool_input`.
pub fn fingerprint_call(tool_name: &str, tool_input: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool_name.as_bytes());
    hasher.update(b"\0");
    write_canonical_json(&mut hasher, tool_input);
    short_hex(&hasher.finalize())
}

/// Compute a 16-hex SHA-256 hash of arbitrary bytes.
pub fn short_sha256_hex(bytes: &[u8]) -> String {
    short_hex(&Sha256::digest(bytes))
}

fn short_hex(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(16);
    for &byte in digest.iter().take(8) {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn write_canonical_json(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update(b"null"),
        Value::Bool(b) => hasher.update(if *b { &b"true"[..] } else { &b"false"[..] }),
        Value::Number(n) => hasher.update(n.to_string().as_bytes()),
        Value::String(s) => {
            if let Ok(encoded) = serde_json::to_string(s) {
                hasher.update(encoded.as_bytes());
            }
        }
        Value::Array(items) => {
            hasher.update(b"[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    hasher.update(b",");
                }
                write_canonical_json(hasher, item);
            }
            hasher.update(b"]");
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            hasher.update(b"{");
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    hasher.update(b",");
                }
                if let Ok(encoded) = serde_json::to_string(k) {
                    hasher.update(encoded.as_bytes());
                }
                hasher.update(b":");
                write_canonical_json(hasher, v);
            }
            hasher.update(b"}");
        }
    }
}

/// Derive the current signal from a `ProgressRecord` at unix timestamp `now`.
pub fn derive_signal(
    record: &ProgressRecord,
    now: u64,
    thresholds: &ProgressThresholds,
) -> ProgressSignal {
    if !record.in_flight {
        return ProgressSignal::Idle;
    }

    let last_activity = record.last_tool_at.unwrap_or(record.started_at);
    if thresholds.hung_secs > 0 && now.saturating_sub(last_activity) >= thresholds.hung_secs {
        return ProgressSignal::Hung;
    }

    if is_looping(&record.calls, thresholds) {
        return ProgressSignal::Loop;
    }

    if thresholds.no_progress_secs > 0
        && record.last_tool_at.is_some()
        && now.saturating_sub(record.diff_changed_at) >= thresholds.no_progress_secs
    {
        return ProgressSignal::NoProgress;
    }

    ProgressSignal::Working
}

fn is_looping(calls: &[CallSample], thresholds: &ProgressThresholds) -> bool {
    let k = thresholds.loop_repeats;
    let m = thresholds.loop_window;
    if k < 2 || m < k || calls.len() < k {
        return false;
    }
    let window = &calls[calls.len().saturating_sub(m)..];
    let Some(last) = window.last() else {
        return false;
    };
    // Only inspect the trailing suffix with an unchanged diff_hash.
    let same_diff_start = window
        .iter()
        .rposition(|sample| sample.diff_hash != last.diff_hash)
        .map_or(0, |idx| idx + 1);
    let suffix = &window[same_diff_start..];
    if suffix.len() < k {
        return false;
    }

    // 1-step repeat: same fingerprint >= k times in the unchanged-diff window.
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for sample in suffix {
        let count = counts.entry(sample.fingerprint.as_str()).or_insert(0);
        *count += 1;
        if *count >= k {
            return true;
        }
    }

    // 2-step or 3-step consecutive cycle repeated >= k times at the tail.
    for period in [2usize, 3usize] {
        let needed = period.saturating_mul(k);
        if suffix.len() < needed {
            continue;
        }
        let tail = &suffix[suffix.len() - needed..];
        let matches_cycle = tail
            .iter()
            .enumerate()
            .all(|(idx, sample)| sample.fingerprint == tail[idx % period].fingerprint);
        if matches_cycle {
            return true;
        }
    }

    false
}

/// Format a duration in seconds compactly (`<1m`, `12m`, `1h5m`).
pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        return "<1m".to_owned();
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if rem_mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h{rem_mins}m")
    }
}

/// Format one compact status-line segment for a puppet target.
pub fn format_segment(
    label: &str,
    record: &ProgressRecord,
    now: u64,
    thresholds: &ProgressThresholds,
) -> String {
    if !record.in_flight {
        return format!("{label} #{} idle", record.seq);
    }
    let mut parts = vec![format!(
        "{label} #{} {}",
        record.seq,
        format_duration(now.saturating_sub(record.started_at))
    )];
    if let Some(last_at) = record.last_tool_at {
        parts.push(format!(
            "{} since tool",
            format_duration(now.saturating_sub(last_at))
        ));
    }
    if let Some(tag) = derive_signal(record, now, thresholds).tag() {
        parts.push(tag.to_owned());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use serde_json::json;

    use super::*;

    fn sample_record(in_flight: bool, started_at: u64) -> ProgressRecord {
        ProgressRecord {
            version: PROGRESS_VERSION,
            session: "sess-1".into(),
            seq: 4,
            in_flight,
            started_at,
            last_tool_at: None,
            last_tool: None,
            last_target: None,
            diff_hash: Some("aaaa1111bbbb2222".into()),
            diff_changed_at: started_at,
            calls: Vec::new(),
        }
    }

    fn call(ts: u64, fp: &str, diff: Option<&str>) -> CallSample {
        CallSample {
            ts,
            fingerprint: fp.to_owned(),
            diff_hash: diff.map(str::to_owned),
        }
    }

    #[test]
    fn session_token_strips_peer_prefix_and_sanitizes() {
        assert_eq!(session_token("hub::abc-123_def"), "abc-123_def");
        assert_eq!(session_token("a::b::c/d"), "c_d");
        assert_eq!(session_token("plain-id"), "plain-id");
    }

    #[test]
    fn fingerprint_is_canonical_across_key_orders() {
        let a = fingerprint_call("Bash", &json!({"command": "cargo test", "timeout": 10}));
        let b = fingerprint_call("Bash", &json!({"timeout": 10, "command": "cargo test"}));
        let c = fingerprint_call("Bash", &json!({"command": "cargo check", "timeout": 10}));
        assert_eq!(a.len(), 16);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn extract_target_picks_path_or_truncated_command() {
        assert_eq!(
            extract_target(
                "Edit",
                &json!({"file_path": "crates/kudo-node/src/puppets.rs"})
            ),
            Some("crates/kudo-node/src/puppets.rs".into())
        );
        assert_eq!(
            extract_target(
                "edit_file",
                &json!({"Path": "/home/yj/edger/kudo/Cargo.toml"})
            ),
            Some("/home/yj/edger/kudo/Cargo.toml".into())
        );
        assert_eq!(
            extract_target(
                "call_mcp_tool",
                &json!({"ServerName": "kudo", "ToolName": "session_send"})
            ),
            Some("kudo/session_send".into())
        );
        let long_cmd =
            "cargo test -p kudo-node -- --nocapture some-very-long-test-name-exceeding-sixty-chars";
        let target = extract_target("Bash", &json!({"command": long_cmd})).unwrap();
        assert!(target.chars().count() <= MAX_TARGET_CHARS);
        assert!(target.starts_with("cargo test -p kudo-node"));
        let agy_target = extract_target("run_command", &json!({"CommandLine": long_cmd})).unwrap();
        assert_eq!(agy_target, target);
    }

    #[test]
    fn mutating_tool_classification_covers_claude_and_codex() {
        for name in [
            "Edit",
            "Write",
            "MultiEdit",
            "NotebookEdit",
            "Bash",
            "apply_patch",
            "shell",
            "exec_command",
            "write_stdin",
            "edit_file",
            "write_file",
            "run_command",
        ] {
            assert!(is_mutating_tool(name), "{name} should be mutating");
        }
        for name in [
            "Read",
            "Grep",
            "Glob",
            "WebSearch",
            "mcp__kudo__job_read",
            "read_file",
            "call_mcp_tool",
        ] {
            assert!(!is_mutating_tool(name), "{name} should not be mutating");
        }
    }

    #[test]
    fn derive_signal_idle_and_working() {
        let t = ProgressThresholds::default();
        let idle = sample_record(false, 1000);
        assert_eq!(derive_signal(&idle, 5000, &t), ProgressSignal::Idle);

        let mut working = sample_record(true, 1000);
        working.last_tool_at = Some(1060);
        working.calls.push(call(1060, "fp1", Some("d1")));
        assert_eq!(derive_signal(&working, 1100, &t), ProgressSignal::Working);
    }

    #[test]
    fn derive_signal_detects_single_and_multi_step_loops_only_when_diff_unchanged() {
        let t = ProgressThresholds::default();

        // 1-step loop: same fingerprint 4 times with same diff_hash -> Loop.
        let mut r = sample_record(true, 1000);
        r.last_tool_at = Some(1040);
        r.calls = vec![
            call(1010, "fpA", Some("d1")),
            call(1020, "fpA", Some("d1")),
            call(1030, "fpA", Some("d1")),
            call(1040, "fpA", Some("d1")),
        ];
        assert_eq!(derive_signal(&r, 1050, &t), ProgressSignal::Loop);

        // Same fingerprint 4 times, but diff_hash changed -> progress, NOT a loop!
        r.calls[2].diff_hash = Some("d2".into());
        r.calls[3].diff_hash = Some("d2".into());
        assert_eq!(derive_signal(&r, 1050, &t), ProgressSignal::Working);

        // 2-step cycle repeated 4 times with same diff_hash -> Loop.
        let mut r2 = sample_record(true, 1000);
        r2.last_tool_at = Some(1080);
        r2.calls = vec![
            call(1010, "A", Some("d1")),
            call(1020, "B", Some("d1")),
            call(1030, "A", Some("d1")),
            call(1040, "B", Some("d1")),
            call(1050, "A", Some("d1")),
            call(1060, "B", Some("d1")),
            call(1070, "A", Some("d1")),
            call(1080, "B", Some("d1")),
        ];
        assert_eq!(derive_signal(&r2, 1090, &t), ProgressSignal::Loop);

        // 3-step cycle repeated 4 times with same diff_hash -> Loop.
        let mut r3 = sample_record(true, 1000);
        r3.last_tool_at = Some(1120);
        r3.calls = (0..12)
            .map(|i| {
                let fp = match i % 3 {
                    0 => "A",
                    1 => "B",
                    _ => "C",
                };
                call(1010 + i * 10, fp, Some("d1"))
            })
            .collect();
        assert_eq!(derive_signal(&r3, 1130, &t), ProgressSignal::Loop);
    }

    #[test]
    fn derive_signal_detects_no_progress_and_hung() {
        let t = ProgressThresholds::default();

        // Tools keep running (last_tool_at = 1650, now = 1660), diff_changed_at = 1000 (660s >= 600s).
        let mut np = sample_record(true, 1000);
        np.last_tool_at = Some(1650);
        np.calls = vec![call(1650, "fp-unique", Some("d1"))];
        assert_eq!(derive_signal(&np, 1660, &t), ProgressSignal::NoProgress);

        // No tool call for 300s with prompt open -> Hung.
        let mut hung = sample_record(true, 1000);
        hung.last_tool_at = Some(1100);
        assert_eq!(derive_signal(&hung, 1400, &t), ProgressSignal::Hung);

        // Never called any tool since started_at=1000, now=1300 -> Hung.
        let hung_no_tools = sample_record(true, 1000);
        assert_eq!(
            derive_signal(&hung_no_tools, 1300, &t),
            ProgressSignal::Hung
        );
    }

    #[test]
    fn format_segment_renders_compact_line() {
        let t = ProgressThresholds::default();
        let mut r = sample_record(true, 1000);
        r.seq = 4;
        r.last_tool_at = Some(1000 + 9 * 60);
        r.calls = vec![
            call(1100, "A", Some("d1")),
            call(1200, "A", Some("d1")),
            call(1300, "A", Some("d1")),
            call(1540, "A", Some("d1")),
        ];
        // now = 1000 + 12*60 = 1720 -> 12m elapsed, 3m since tool, loop?
        assert_eq!(
            format_segment("kudo", &r, 1720, &t),
            "kudo #4 12m · 3m since tool · loop?"
        );

        let idle = sample_record(false, 1000);
        assert_eq!(format_segment("kudo", &idle, 1720, &t), "kudo #4 idle");
    }
}
