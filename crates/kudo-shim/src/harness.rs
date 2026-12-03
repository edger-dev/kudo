//! Which agent CLI a bare session runs under.
//!
//! implements: dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac@dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac

use kudo_worker::harness::HARNESS_ENV;

/// What to report when nothing names the CLI.
pub const UNKNOWN: &str = "unknown";

/// The harness a session reports: `KUDO_AGENT_HARNESS` when set, else the
/// first recognized CLI above this process, else [`UNKNOWN`].
pub fn session_harness() -> String {
    let from_env = std::env::var(HARNESS_ENV).ok();
    let commands: Vec<String> = crate::process::ancestors(3)
        .into_iter()
        .filter_map(|(pid, _)| crate::process::command(pid))
        .collect();
    resolve(from_env.as_deref(), &commands)
}

/// [`session_harness`] from the environment value and the ancestors' commands,
/// for tests. An empty environment value counts as unset.
pub fn resolve(env: Option<&str>, commands: &[String]) -> String {
    if let Some(name) = env.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    commands
        .iter()
        .find_map(|command| harness_of(command))
        .unwrap_or(UNKNOWN)
        .to_owned()
}

/// The harness one command line names, if any.
pub fn harness_of(command: &str) -> Option<&'static str> {
    let name = command.rsplit('/').next().unwrap_or(command);
    match name {
        "claude" => Some("claude"),
        "agy" => Some("agy"),
        "kimi" | "kimi-code" => Some("kimi"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_environment_wins() {
        assert_eq!(resolve(Some("claude"), &commands(&["agy"])), "claude");
        assert_eq!(resolve(Some("  "), &commands(&["agy"])), "agy");
    }

    #[test]
    fn the_nearest_recognized_cli_names_the_harness() {
        assert_eq!(
            resolve(None, &commands(&["bash", "/usr/bin/claude"])),
            "claude"
        );
        assert_eq!(resolve(None, &commands(&["kimi-code"])), "kimi");
        assert_eq!(resolve(None, &commands(&["agy"])), "agy");
        assert_eq!(resolve(None, &commands(&["sh", "node"])), UNKNOWN);
    }
}
