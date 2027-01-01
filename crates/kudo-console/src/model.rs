//! What crosses from the console server to the page: plain data, nothing a
//! renderer must compute.

use serde::{Deserialize, Serialize};

/// A node the hub reaches, and its links.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeView {
    pub id: String,
    pub links: Vec<String>,
}

/// A context as the *where* pane lists it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCard {
    pub id: String,
    pub title: String,
    pub ready: usize,
    pub waiting: usize,
    pub submitted: usize,
    /// Items not yet due, and when the next one is.
    pub later: usize,
    pub next_due: Option<String>,
}

/// An archived context, shown apart from the active list so it can be restored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedContextCard {
    pub id: String,
    pub title: String,
}

/// One trace event, as the trace pane shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRow {
    pub at: String,
    pub lease: String,
    pub seq: u64,
    pub line: String,
}

/// A selected context's dogfood measures.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuresView {
    pub leases: usize,
    pub claims: usize,
    pub submit_attempts: usize,
    pub completed: usize,
    pub blocked: usize,
    pub releases: usize,
    pub reclaims: usize,
    pub lease_ends: Vec<(String, usize)>,
    pub downgraded_submissions: Option<usize>,
    pub inbox_entries: usize,
}

/// One inbox / runner-failure entry on a context, with optional one-tap retry payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxRow {
    pub line: String,
    pub lease: String,
    /// Human-readable summary parsed from structured JSON `ask` payloads (e.g. `title — artist`).
    #[serde(default)]
    pub label: Option<String>,
    /// Original item payload to re-enqueue on a one-tap retry, when recoverable.
    #[serde(default)]
    pub retry_ask: Option<String>,
}

/// The selected context: its head, trace, measures, and inbox entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextDetail {
    pub id: String,
    pub title: String,
    pub head: String,
    pub forked: bool,
    pub trace: Vec<TraceRow>,
    pub measures: Option<MeasuresView>,
    #[serde(default)]
    pub inbox: Vec<InboxRow>,
}

/// A remote intake note and its provenance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeNoteView {
    pub note_id: String,
    pub kino_id: String,
    pub title: String,
    pub body: String,
    pub author: String,
    pub machine: String,
    pub session: String,
    pub created_at: String,
    pub received_at: String,
    pub unreviewed: bool,
}

/// Everything the panes draw from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleData {
    pub intake: Vec<IntakeNoteView>,
    pub nodes: Vec<NodeView>,
    pub contexts: Vec<ContextCard>,
    /// Contexts hidden from active listings, newest first.
    #[serde(default)]
    pub archived: Vec<ArchivedContextCard>,
    pub selected: Option<ContextDetail>,
    /// What went wrong reading the selection, said beside the panes.
    pub error: Option<String>,
    /// Jobs on any node waiting for the author's verdict, oldest first.
    pub approvals: Vec<ApprovalView>,
    /// External MCP calls waiting for the author's verdict.
    pub mcp_approvals: Vec<McpApprovalView>,
    /// Nodes whose queue could not be read: nothing shown there is not
    /// "nothing waiting".
    pub approvals_unknown: Vec<String>,
    /// The selected node's jobs.
    pub jobs: Option<NodeJobs>,
    /// The selected job's output, as far as the page has followed it.
    pub output: Option<JobOutput>,
}

/// A node's governed jobs, as its view lists them.
// implements: 2d5dba56c923d44ea12676229e18088a19394679ab5dfcbbb25b10b08b438655@2d5dba56c923d44ea12676229e18088a19394679ab5dfcbbb25b10b08b438655
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeJobs {
    pub node: String,
    /// Waiting first, then running, then ended; newest first within each.
    pub jobs: Vec<JobView>,
    /// Why the jobs could not be read: then the list is not "none".
    pub error: Option<String>,
    /// The node's effective job rules, when its rules connector answered.
    #[serde(default)]
    pub rules: Option<NodeRulesView>,
    /// Why the rules could not be read (for example, an older node).
    #[serde(default)]
    pub rules_error: Option<String>,
}

/// A node's effective job rules, as the node answered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRulesView {
    pub allowed_root: String,
    pub approval_timeout_s: u64,
    pub seed_path: Option<String>,
    pub standing_path: String,
    pub rules: Vec<NodeRuleView>,
}

/// One exact-argv rule in the node view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRuleView {
    pub disposition: String,
    pub argv: Vec<String>,
    pub sources: Vec<String>,
}

/// One job on a node, in words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobView {
    pub id: String,
    /// `pending`, `running`, `done:0`, `killed`…
    pub state: String,
    /// `ok`, `warn`, `bad` or `idle`, for the stylesheet.
    pub tone: String,
    /// The argv, shell-quoted.
    pub argv: String,
    pub cwd: String,
    /// The authority it ran (or was refused) under.
    pub verdict: String,
    /// `waiting 3 min`, `running 2 h`, `started 1 d ago`.
    pub phase: String,
    /// Waiting or running: it can still be killed.
    pub live: bool,
}

/// A job's output, from where the page started following it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOutput {
    pub node: String,
    pub job: String,
    pub text: String,
    /// Where the next read starts.
    pub next_offset: u64,
    /// Output lost before this, because the node keeps a bounded scrollback.
    pub skipped: u64,
    pub state: String,
    pub tone: String,
    pub live: bool,
    /// The last read failed in a way worth retrying: keep following.
    #[serde(default)]
    pub retrying: bool,
}

impl JobOutput {
    /// Whether the follow should keep asking: the job may still move, or the
    /// last read failed in a way worth retrying.
    pub fn follow(&self) -> bool {
        self.live || self.retrying
    }
}

/// A job waiting for the author's verdict.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalView {
    pub node: String,
    pub job: String,
    pub argv: Vec<String>,
    pub cwd: String,
    /// The workspace that owns it.
    pub owner: String,
    pub waited_s: u64,
    pub left_s: u64,
    /// The context whose worker asked, when one traced it.
    pub context: Option<String>,
}

/// An external MCP call waiting for one single-use verdict.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpApprovalView {
    pub request: String,
    pub context: String,
    pub lease: String,
    pub tool: String,
    pub arguments: String,
    pub waited_s: u64,
    pub left_s: u64,
}

/// An argv as one line a person reads and edits: shell-quoted, so
/// `["sh", "-c", "rm -rf x"]` never reads like `sh -c rm -rf x`.
pub fn argv_text(argv: &[String]) -> String {
    shlex::try_join(argv.iter().map(String::as_str)).unwrap_or_else(|_| format!("{argv:?}"))
}

/// An edited line back to an argv: `None` when it does not parse or is empty
/// — an edit never quietly becomes the original command.
pub fn argv_parse(line: &str) -> Option<Vec<String>> {
    shlex::split(line).filter(|argv| !argv.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_follow_continues_for_a_live_job_or_a_retryable_read() {
        assert!(!JobOutput::default().follow(), "an ended job is done");
        assert!(
            JobOutput {
                live: true,
                ..JobOutput::default()
            }
            .follow()
        );
        assert!(
            JobOutput {
                retrying: true,
                ..JobOutput::default()
            }
            .follow()
        );
    }
}
