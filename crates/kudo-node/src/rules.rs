//! The read-only rules connector: what a node actually gates on.
//!
//! The engine already exposes its seed rule-set (`NodePolicy::rules`) and the
//! standing overlay grown by "allow always" (`JobRegistry::standing`), both
//! read-only. This merges them for a caller that can reach the node but cannot
//! read its files.
//!
//! implements: 379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970@379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970

use std::collections::BTreeMap;
use std::sync::Arc;

use hub_protocol::{Connector as ConnectorDescriptor, ConnectorKind, NodeError};
use moco_job::{JobRegistry, RuleSet};
use node::connector::Connector;
use serde::Serialize;

/// The connector id a node conventionally offers its rules under.
pub const RULES_CONNECTOR: &str = "rules-0";

/// One exact-argv rule, as a caller sees it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    /// `allow` or `deny`.
    pub disposition: &'static str,
    /// The exact argv vector.
    pub argv: Vec<String>,
    /// Where it came from: `seed`, `standing`, or both.
    pub sources: Vec<&'static str>,
}

/// What the rules connector answers with.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RulesReply {
    pub node: String,
    pub connector: String,
    pub allowed_root: String,
    pub approval_timeout_s: u64,
    pub seed_path: Option<String>,
    pub standing_path: String,
    pub rules: Vec<RuleRow>,
}

#[derive(Default)]
struct Flags {
    deny: bool,
    seed: bool,
    standing: bool,
}

fn add(map: &mut BTreeMap<Vec<String>, Flags>, argv: &[String], allow: bool, seed: bool) {
    let flags = map.entry(argv.to_vec()).or_default();
    if !allow {
        flags.deny = true;
    }
    if seed {
        flags.seed = true;
    } else {
        flags.standing = true;
    }
}

/// The merge of the seed and standing rule-sets: one row per exact argv, deny
/// beating allow, with every source that carried it.
fn merge(seed: &RuleSet, standing: &RuleSet) -> Vec<RuleRow> {
    let mut map: BTreeMap<Vec<String>, Flags> = BTreeMap::new();
    for argv in seed.allow_rules() {
        add(&mut map, argv, true, true);
    }
    for argv in seed.deny_rules() {
        add(&mut map, argv, false, true);
    }
    for argv in standing.allow_rules() {
        add(&mut map, argv, true, false);
    }
    for argv in standing.deny_rules() {
        add(&mut map, argv, false, false);
    }
    map.into_iter()
        .map(|(argv, flags)| {
            let mut sources = Vec::new();
            if flags.seed {
                sources.push("seed");
            }
            if flags.standing {
                sources.push("standing");
            }
            RuleRow {
                disposition: if flags.deny { "deny" } else { "allow" },
                argv,
                sources,
            }
        })
        .collect()
}

/// The read-only rules capability a node offers.
pub struct RulesConnector {
    id: String,
    registry: Arc<JobRegistry>,
    node: String,
    seed_path: Option<String>,
}

impl RulesConnector {
    /// Offer `registry`'s effective rules under `id`, naming `node` and the
    /// committed seed's path when one is known.
    pub fn new(
        id: impl Into<String>,
        registry: Arc<JobRegistry>,
        node: impl Into<String>,
        seed_path: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            registry,
            node: node.into(),
            seed_path,
        }
    }

    /// The engine's current answer, read-only.
    pub fn reply(&self) -> RulesReply {
        let policy = self.registry.policy();
        let seed = policy.map(|p| p.rules().clone()).unwrap_or_default();
        let standing = self.registry.standing();
        let rules = merge(&seed, &standing);
        let allowed_root = policy
            .map(|p| p.allowed_root().display().to_string())
            .unwrap_or_else(|| "/".to_owned());
        let approval_timeout_s = policy.map(|p| p.approval_timeout().as_secs()).unwrap_or(0);
        let standing_path = self
            .registry
            .dir()
            .join(moco_job::standing::STANDING_FILE)
            .display()
            .to_string();
        RulesReply {
            node: self.node.clone(),
            connector: self.id.clone(),
            allowed_root,
            approval_timeout_s,
            seed_path: self.seed_path.clone(),
            standing_path,
            rules,
        }
    }
}

impl Connector for RulesConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: self.id.clone(),
            kind: ConnectorKind::Other("job-rules".to_owned()),
        }
    }

    fn call(&self, method: &str, _payload: &[u8]) -> Result<Vec<u8>, NodeError> {
        match method {
            "rules" | "list" => serde_json::to_vec(&self.reply())
                .map_err(|e| NodeError::Rejected(format!("cannot encode the rules reply: {e}"))),
            other => Err(NodeError::Rejected(format!(
                "unknown rules method {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;
    use moco_job::{NodePolicy, RuleSet, SeedConfig};
    use std::sync::Arc;

    fn rules(allow: &[&[&str]], deny: &[&[&str]]) -> RuleSet {
        let rows = |lists: &[&[&str]]| -> Vec<Vec<String>> {
            lists
                .iter()
                .map(|argv| argv.iter().map(|s| (*s).to_owned()).collect())
                .collect()
        };
        RuleSet::from_seed(SeedConfig {
            allow: rows(allow),
            deny: rows(deny),
        })
    }

    #[test]
    fn seed_rules_carry_their_source() {
        let seed = rules(&[&["uptime"], &["df", "-h"]], &[&["shutdown"]]);
        assert_eq!(
            merge(&seed, &RuleSet::default()),
            vec![
                RuleRow {
                    disposition: "allow",
                    argv: vec!["df".into(), "-h".into()],
                    sources: vec!["seed"],
                },
                RuleRow {
                    disposition: "deny",
                    argv: vec!["shutdown".into()],
                    sources: vec!["seed"],
                },
                RuleRow {
                    disposition: "allow",
                    argv: vec!["uptime".into()],
                    sources: vec!["seed"],
                },
            ]
        );
    }

    #[test]
    fn standing_rules_carry_their_source() {
        let standing = rules(&[&["echo", "standing"]], &[]);
        assert_eq!(
            merge(&RuleSet::default(), &standing),
            vec![RuleRow {
                disposition: "allow",
                argv: vec!["echo".into(), "standing".into()],
                sources: vec!["standing"],
            }]
        );
    }

    #[test]
    fn the_same_argv_appears_once_with_both_sources() {
        let seed = rules(&[&["uptime"]], &[]);
        let standing = rules(&[&["uptime"]], &[]);
        assert_eq!(
            merge(&seed, &standing),
            vec![RuleRow {
                disposition: "allow",
                argv: vec!["uptime".into()],
                sources: vec!["seed", "standing"],
            }]
        );
    }

    #[test]
    fn deny_beats_allow_across_sources() {
        let seed = rules(&[&["uptime"]], &[]);
        let standing = rules(&[], &[&["uptime"]]);
        assert_eq!(
            merge(&seed, &standing),
            vec![RuleRow {
                disposition: "deny",
                argv: vec!["uptime".into()],
                sources: vec!["seed", "standing"],
            }]
        );
    }

    #[test]
    fn a_missing_overlay_is_no_standing_rules() {
        let seed = rules(&[&["uptime"]], &[]);
        assert_eq!(
            merge(&seed, &RuleSet::default()),
            vec![RuleRow {
                disposition: "allow",
                argv: vec!["uptime".into()],
                sources: vec!["seed"],
            }]
        );
    }

    #[test]
    fn rules_are_sorted_by_argv() {
        let seed = rules(&[&["z"], &["a"]], &[]);
        let rows = merge(&seed, &RuleSet::default());
        let argvs: Vec<&str> = rows.iter().map(|r| r.argv[0].as_str()).collect();
        assert_eq!(argvs, ["a", "z"]);
    }

    #[test]
    fn the_reply_names_the_policy_and_paths() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(rules(&[&["uptime"]], &[]), "/srv")).unwrap(),
        );
        let connector = RulesConnector::new("rules-0", registry, "alpha", None);
        let reply = connector.reply();
        assert_eq!(reply.node, "alpha");
        assert_eq!(reply.connector, "rules-0");
        assert_eq!(reply.allowed_root, "/srv");
        assert_eq!(reply.approval_timeout_s, 300);
        assert!(
            reply.standing_path.ends_with("standing-rules.styx"),
            "{}",
            reply.standing_path
        );
        assert_eq!(
            reply.rules,
            vec![RuleRow {
                disposition: "allow",
                argv: vec!["uptime".into()],
                sources: vec!["seed"],
            }]
        );
    }

    #[test]
    fn call_serves_rules_and_refuses_unknown_methods() {
        let registry = Arc::new(
            JobRegistry::with_policy(NodePolicy::new(rules(&[&["uptime"]], &[]), "/")).unwrap(),
        );
        let connector = RulesConnector::new("rules-0", registry, "alpha", None);
        let bytes = connector.call("rules", b"{}").unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["node"], "alpha");
        assert_eq!(reply["rules"][0]["argv"][0], "uptime");
        assert!(connector.call("bogus", b"{}").is_err());
    }
}
