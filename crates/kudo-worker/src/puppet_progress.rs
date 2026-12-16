//! Out-of-loop puppet progress records and signal derivation.
//!
//! Shared by `kudo-shim` (writer + status line), `kudo-node` (`puppets-0`
//! read-only `progress` RPC), and future `kudo-console` views.
//!
//! implements: 129e270bb39c4f994aa18f54a34fe77a32cb311616b479a848818ec2e500f55c@129e270bb39c4f994aa18f54a34fe77a32cb311616b479a848818ec2e500f55c
//! implements: f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b@f76706a200a392110a71340d6abe811d172472703b8709a9d22d88ddf75e860b

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
        Self::default()
    }
}

/// Strip any `<peer>::` prefix and map a session id to its filesystem token.
pub fn session_token(_session: &str) -> String {
    String::new()
}

/// True if `tool_name` can mutate the working tree (so a git diff hash should be recomputed).
pub fn is_mutating_tool(_tool_name: &str) -> bool {
    false
}

/// Extract a short human-readable target (<= 60 chars) from a tool input JSON object.
pub fn extract_target(_tool_name: &str, _tool_input: &Value) -> Option<String> {
    None
}

/// Compute a 16-hex SHA-256 fingerprint of `tool_name` + canonical JSON `tool_input`.
pub fn fingerprint_call(_tool_name: &str, _tool_input: &Value) -> String {
    String::new()
}

/// Derive the current signal from a `ProgressRecord` at unix timestamp `now`.
pub fn derive_signal(
    _record: &ProgressRecord,
    _now: u64,
    _thresholds: &ProgressThresholds,
) -> ProgressSignal {
    ProgressSignal::Idle
}

/// Format one compact status-line segment for a puppet target.
pub fn format_segment(
    _label: &str,
    _record: &ProgressRecord,
    _now: u64,
    _thresholds: &ProgressThresholds,
) -> String {
    String::new()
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
            extract_target("Edit", &json!({"file_path": "crates/kudo-node/src/puppets.rs"})),
            Some("crates/kudo-node/src/puppets.rs".into())
        );
        let long_cmd = "cargo test -p kudo-node -- --nocapture some-very-long-test-name-exceeding-sixty-chars";
        let target = extract_target("Bash", &json!({"command": long_cmd})).unwrap();
        assert!(target.chars().count() <= MAX_TARGET_CHARS);
        assert!(target.starts_with("cargo test -p kudo-node"));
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
        ] {
            assert!(is_mutating_tool(name), "{name} should be mutating");
        }
        for name in ["Read", "Grep", "Glob", "WebSearch", "mcp__kudo__job_read"] {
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
        assert_eq!(derive_signal(&hung_no_tools, 1300, &t), ProgressSignal::Hung);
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
