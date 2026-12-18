//! Which agent CLI a bare session runs under.
//!
//! implements: dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac@dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac

/// The environment variable selecting the agent harness.
pub const HARNESS_ENV: &str = "KUDO_AGENT_HARNESS";

/// What to report when nothing names the CLI.
pub const UNKNOWN: &str = "unknown";

/// The harness a session reports: `KUDO_AGENT_HARNESS` when set, else the
/// first recognized CLI above this process, else [`UNKNOWN`].
pub fn session_harness() -> String {
    let from_env = std::env::var(HARNESS_ENV).ok();
    let commands: Vec<Vec<String>> = crate::process::ancestors(3)
        .into_iter()
        .filter_map(|(pid, _)| crate::process::args(pid))
        .collect();
    resolve(from_env.as_deref(), &commands)
}

/// [`session_harness`] from the environment value and the ancestors' arguments,
/// for tests. An empty environment value counts as unset.
pub fn resolve(env: Option<&str>, commands: &[Vec<String>]) -> String {
    if let Some(name) = env.map(str::trim).filter(|name| !name.is_empty()) {
        return harness_of(name).unwrap_or(name).to_owned();
    }
    commands
        .iter()
        .find_map(|args| harness_of_args(args))
        .unwrap_or(UNKNOWN)
        .to_owned()
}

/// The harness one command name names, if any.
pub fn harness_of(command: &str) -> Option<&'static str> {
    let name = command
        .rsplit('/')
        .next()
        .unwrap_or(command)
        .to_ascii_lowercase();
    match name.as_str() {
        "claude" => Some("claude"),
        "agy" => Some("agy"),
        "kimi" | "kimi-code" => Some("kimi"),
        _ => None,
    }
}

/// The harness one process argument list names. A CLI installed under a JS
/// runtime (`node .../claude-code/cli.js`) is recognized by its script path.
pub fn harness_of_args(args: &[String]) -> Option<&'static str> {
    let first = args.first()?;
    let name = first
        .rsplit('/')
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    if matches!(name.as_str(), "node" | "bun" | "deno") {
        return args.iter().skip(1).find_map(|arg| {
            let path = arg.to_ascii_lowercase();
            if path.contains("claude") {
                Some("claude")
            } else if path.contains("kimi") {
                Some("kimi")
            } else if path.contains("agy") {
                Some("agy")
            } else {
                None
            }
        });
    }
    harness_of(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(names: &[&[&str]]) -> Vec<Vec<String>> {
        names
            .iter()
            .map(|args| args.iter().map(|arg| (*arg).to_owned()).collect())
            .collect()
    }

    #[test]
    fn the_environment_wins_and_is_normalized() {
        assert_eq!(resolve(Some("claude"), &commands(&[&["agy"]])), "claude");
        assert_eq!(resolve(Some("  "), &commands(&[&["agy"]])), "agy");
        assert_eq!(resolve(Some("kimi-code"), &commands(&[])), "kimi");
    }

    #[test]
    fn the_nearest_recognized_cli_names_the_harness() {
        assert_eq!(
            resolve(None, &commands(&[&["bash"], &["/usr/bin/claude"]])),
            "claude"
        );
        assert_eq!(resolve(None, &commands(&[&["kimi-code"]])), "kimi");
        assert_eq!(resolve(None, &commands(&[&["agy"]])), "agy");
        assert_eq!(
            resolve(None, &commands(&[&["node", "/usr/lib/claude-code/cli.js"]]),),
            "claude"
        );
        assert_eq!(resolve(None, &commands(&[&["sh"], &["node"]])), UNKNOWN);
    }
}
