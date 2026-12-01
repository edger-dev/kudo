//! Reading a node's effective job rules through its rules connector.
//!
//! A node offers `rules-0` returning JSON; this parses it and renders it for an
//! agent. Read-only: nothing here can widen a rule.
//!
//! implements: 379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970@379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970

use std::fmt::Write;

use hub_protocol::routing::RoutedCall;
use serde::Deserialize;

use crate::error::ShimError;
use crate::hub::HubClient;
use crate::route::Target;

/// The connector id a node conventionally offers its rules under.
pub const DEFAULT_RULES_CONNECTOR: &str = "rules-0";

/// One exact-argv rule, as the node answered.
#[derive(Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleRow {
    pub disposition: String,
    pub argv: Vec<String>,
    pub sources: Vec<String>,
}

/// The node's answer.
#[derive(Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct RulesReply {
    pub node: String,
    pub connector: String,
    pub allowed_root: String,
    #[serde(default)]
    pub approval_timeout_s: u64,
    #[serde(default)]
    pub seed_path: Option<String>,
    #[serde(default)]
    pub standing_path: String,
    #[serde(default)]
    pub rules: Vec<RuleRow>,
}

/// Ask `target`'s rules connector for its effective rules.
pub async fn list(
    hub: &HubClient,
    target: Target,
    connector: &str,
) -> Result<RulesReply, ShimError> {
    let reply = hub
        .route(
            target,
            RoutedCall {
                connector: connector.to_owned(),
                method: "rules".to_owned(),
                payload: b"{}".to_vec(),
            },
        )
        .await?;
    serde_json::from_slice(&reply.payload)
        .map_err(|e| ShimError::Hub(format!("could not decode the node's rules: {e}")))
}

/// The answer as lines a person reads.
pub fn render_rules(reply: &RulesReply) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} · {}", reply.node, reply.connector);
    let minutes = reply.approval_timeout_s.div_ceil(60);
    let _ = writeln!(
        out,
        "allowed root {} · verdict in {} min",
        reply.allowed_root, minutes
    );
    match &reply.seed_path {
        Some(path) => {
            let _ = writeln!(out, "seed {path}");
        }
        None => {
            let _ = writeln!(out, "seed (none)");
        }
    }
    let _ = writeln!(out, "standing {}", reply.standing_path);
    if reply.rules.is_empty() {
        let _ = writeln!(out, "no rules — every argv waits for a verdict");
        return out;
    }
    for rule in &reply.rules {
        let argv = serde_json::to_string(&rule.argv).unwrap_or_else(|_| "[]".to_owned());
        let sources = rule.sources.join("+");
        let _ = writeln!(out, "{:<5} {argv} ({sources})", rule.disposition);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;

    fn sample() -> RulesReply {
        RulesReply {
            node: "alpha".into(),
            connector: "rules-0".into(),
            allowed_root: "/".into(),
            approval_timeout_s: 1_800,
            seed_path: Some("/nix/store/seed.styx".into()),
            standing_path: "/var/lib/kudo-node/standing-rules.styx".into(),
            rules: vec![
                RuleRow {
                    disposition: "allow".into(),
                    argv: vec!["uptime".into()],
                    sources: vec!["seed".into()],
                },
                RuleRow {
                    disposition: "deny".into(),
                    argv: vec!["rm".into(), "-rf".into(), "/".into()],
                    sources: vec!["standing".into()],
                },
                RuleRow {
                    disposition: "allow".into(),
                    argv: vec!["echo".into(), "x".into()],
                    sources: vec!["seed".into(), "standing".into()],
                },
            ],
        }
    }

    #[test]
    fn rules_render_source_and_exact_argv() {
        let text = render_rules(&sample());
        for want in [
            "alpha",
            "rules-0",
            "allowed root /",
            "30 min",
            "seed /nix/store/seed.styx",
            "standing /var/lib/kudo-node/standing-rules.styx",
            "[\"uptime\"]",
            "(seed)",
            "[\"rm\",\"-rf\",\"/\"]",
            "(standing)",
            "[\"echo\",\"x\"]",
            "(seed+standing)",
        ] {
            assert!(text.contains(want), "{want:?} missing from {text}");
        }
    }

    #[test]
    fn an_empty_rule_set_says_so() {
        let mut reply = sample();
        reply.rules.clear();
        let text = render_rules(&reply);
        assert!(text.contains("no rules"), "{text}");
    }
}
