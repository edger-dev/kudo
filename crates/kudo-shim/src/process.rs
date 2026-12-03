//! The process tree around a shim: who launched it, and what that CLI is.
//!
//! implements: dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac@dedd57596e73b764e7c6f21376a490d4f114a5656efe938466fb6f6bb05378ac

/// A process and when it started, which together name it without pid reuse.
pub(crate) type Ancestor = (u32, String);

/// Parse `/proc/<pid>/stat` after the command name: (parent pid, start time).
pub(crate) fn stat(pid: u32) -> Option<(u32, String)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = text.get(text.rfind(')')? + 1..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Field 3 is the state, so the parent is the second number here and the
    // start time (overall field 22) is the twentieth.
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.to_string()))
}

/// This process's ancestors, nearest first, up to `depth`.
pub(crate) fn ancestors(depth: usize) -> Vec<Ancestor> {
    let mut chain = Vec::new();
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 && chain.len() < depth {
        let Some((parent, start)) = stat(pid) else {
            break;
        };
        chain.push((pid, start));
        pid = parent;
    }
    chain
}

/// A process's arguments, as `/proc/<pid>/cmdline` reports them.
pub(crate) fn args(pid: u32) -> Option<Vec<String>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = bytes
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}
