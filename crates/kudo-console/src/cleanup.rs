//! Cleanup decisions for the console's finished node jobs.

/// A console-scoped request to forget a node's terminal jobs. Moco's clear
/// verb removes only terminal entries and never signals a live job.
// implements: b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02@b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02
pub fn clear_request() -> moco_job::wire::ClearRequest {
    moco_job::wire::ClearRequest {
        caller: moco_job::wire::WireCaller::Console,
    }
}

/// What clearing a node's finished jobs led to.
// implements: b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02@b4838abb92efdb79d662adacd417a651f19f0c0322e767683653d8584aee4e02
pub fn clear_message(node: &str, removed: u64) -> String {
    if removed == 0 {
        format!("no finished jobs on {node}")
    } else {
        format!("cleared {removed} finished job(s) on {node}")
    }
}
