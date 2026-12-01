//! The read-only rules connector: what a node actually gates on.
//!
//! The engine already exposes its seed rule-set (`NodePolicy::rules`) and the
//! standing overlay grown by "allow always" (`JobRegistry::standing`), both
//! read-only. This merges them for a caller that can reach the node but cannot
//! read its files.
//!
//! implements: 379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970@379526770f6af9e64c76932e51b9e01391534bb980d6a4955b0ce43e45dfb970

use serde::Serialize;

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

/// The merge of the seed and standing rule-sets.
fn merge(_seed: &moco_job::RuleSet, _standing: &moco_job::RuleSet) -> Vec<RuleRow> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use super::*;
    use moco_job::{RuleSet, SeedConfig};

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
}
