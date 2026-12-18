//! A second tap before what cannot be taken back with a tap: a standing
//! verdict (it writes a rule), a kill and clearing finished jobs.
//!
//! implements: 3cebbf2e8034b89c65bb3dda9ae2be880cf6c5ba2cd928b559e7fb6dd03579f5@3cebbf2e8034b89c65bb3dda9ae2be880cf6c5ba2cd928b559e7fb6dd03579f5

/// How long an armed button waits for its second tap.
pub const CONFIRM_MS: u32 = 10_000;

/// What the second tap of `verdict` would do, for a job running `argv` on
/// `node`; `None` for a verdict that acts on the first tap.
pub fn second_tap(verdict: &str, argv: &str, node: &str) -> Option<String> {
    let word = match verdict {
        "allow-always" => "always allow",
        "deny-always" => "always deny",
        _ => return None,
    };
    Some(format!(
        "tap the same button again to {word} exactly `{argv}` on {node} only (writes a rule)"
    ))
}

/// What a verdict's button explains on hover.
pub fn verdict_hint(verdict: &str, argv: &str, node: &str) -> String {
    second_tap(verdict, argv, node)
        .map(|t| t.replacen("tap the same button again to ", "", 1))
        .unwrap_or_else(|| "this job only; no rule is written".to_owned())
}

/// What the second tap of a kill would do.
pub fn kill_text(job: &str, node: &str) -> String {
    format!("tap kill again to kill job {job} on {node}")
}

/// What the second tap of clear finished would do.
// implements: b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02@b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02
pub fn clear_finished_text(node: &str) -> String {
    format!(
        "tap clear finished again to forget every finished job on {node} (output and history go; running jobs stay)"
    )
}
