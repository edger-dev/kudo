//! Context-bound MCP tools as plain functions over the context store.
//!
//! implements: 6ef3ee5372f765ed412ba7157e49b7b2c2dc758814cbbd51ee0beeaa000ebcb6@6ef3ee5372f765ed412ba7157e49b7b2c2dc758814cbbd51ee0beeaa000ebcb6

use kudo_agent::SessionSetup;
use kudo_context::{ContextStore, Head, Now, TraceEvent};

fn open(setup: &SessionSetup) -> Result<ContextStore, String> {
    crate::cli::open_store(
        &setup.store_dir,
        crate::cli::mirror_from_env().as_deref(),
        false,
    )
}

fn render_heads(heads: &[Head]) -> String {
    match heads {
        [one] => format!(
            "The context's head (version {}):\n\n{}\n",
            one.version,
            one.body.trim_end()
        ),
        many => {
            let mut out = format!("The context has {} head versions.\n", many.len());
            for head in many {
                out.push_str(&format!(
                    "\n--- version {}\n{}\n",
                    head.version,
                    head.body.trim_end()
                ));
            }
            out
        }
    }
}

/// The bound context's head.
pub fn context_read(setup: &SessionSetup) -> Result<String, String> {
    let heads = open(setup)?
        .heads(&setup.context)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "Context {}. {}",
        setup.context.0,
        render_heads(&heads)
    ))
}

/// The shell evidence this session has recorded, with the ids to cite.
pub fn evidence(setup: &SessionSetup) -> Result<String, String> {
    let records = open(setup)?
        .tool_evidence(&setup.context, &setup.lease)
        .map_err(|error| error.to_string())?;
    if records.is_empty() {
        return Ok("No shell evidence recorded for this session yet.".to_owned());
    }
    let mut out = "Shell evidence for this session; cite these kino ids as evidence:".to_owned();
    for record in records {
        let exit = record
            .exit
            .map_or_else(|| "unknown".to_owned(), |code| code.to_string());
        out.push_str(&format!(
            "\n- kino://{} — {} (exit {exit})",
            record.id, record.command
        ));
    }
    Ok(out)
}

/// File a rough edge in the context's inbox: one line, optionally a body.
pub fn inbox(
    setup: &SessionSetup,
    line: &str,
    body: Option<&str>,
    now: Now,
) -> Result<String, String> {
    let id = open(setup)?
        .file_inbox(&setup.context, &setup.lease, line, body, now)
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "filed {id} in the inbox of context {}",
        setup.context.0
    ))
}

/// Trace a job this session started: where, its id there, whether it waits
/// for the author's verdict, and what it asked to run.
// implements: kudo:e23a8b06aa9331b3f1ffd8df36be1392daf44e93ca20037b50cec6c3132f53e1@d9656cc142296b3c9017b9d73ca59d326c9a29abd2945a5afd4a73eb6514f593
pub fn trace_job_start(
    setup: &SessionSetup,
    node: &str,
    job: &str,
    waiting: bool,
    argv: &[String],
    now: Now,
) -> Result<String, String> {
    let store = open(setup)?;
    let event = TraceEvent::JobStart {
        node: node.to_owned(),
        job: job.to_owned(),
        waiting,
        argv: argv.join(" "),
    };
    let id = store
        .record_trace(&setup.context, &setup.lease, &event, now)
        .map_err(|error| error.to_string())?;
    publish(setup, &event);
    Ok(id)
}

fn publish(setup: &SessionSetup, event: &TraceEvent) {
    if let Some(observe) = crate::events::observer_from_env() {
        observe(&setup.context, &setup.lease, event);
    }
}

/// Whether this session started `job` and has not traced its end.
pub fn awaits_end(setup: &SessionSetup, job: &str) -> Result<bool, String> {
    let store = open(setup)?;
    let mut started = false;
    for trace in store
        .trace(&setup.context)
        .map_err(|error| error.to_string())?
    {
        if trace.lease != setup.lease {
            continue;
        }
        match trace.event {
            TraceEvent::JobStart { job: j, .. } if j == job => started = true,
            TraceEvent::JobEnd { job: j, .. } if j == job => return Ok(false),
            _ => {}
        }
    }
    Ok(started)
}

/// A job's output as a record keeps it: text without control bytes other
/// than newlines and tabs, with a first line for dropped output when needed.
pub fn output_text(bytes: &[u8], skipped: u64) -> String {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    if skipped > 0 {
        format!("[{skipped} earlier bytes were dropped by the node]\n{text}")
    } else {
        text
    }
}

/// Trace the end of a job this session started, once, with what it printed.
// implements: kudo:e23a8b06aa9331b3f1ffd8df36be1392daf44e93ca20037b50cec6c3132f53e1@d9656cc142296b3c9017b9d73ca59d326c9a29abd2945a5afd4a73eb6514f593
pub fn trace_job_end(
    setup: &SessionSetup,
    node: &str,
    job: &str,
    status: &str,
    verdict: &str,
    output: &str,
    now: Now,
) -> Result<Option<String>, String> {
    if !awaits_end(setup, job)? {
        return Ok(None);
    }
    let store = open(setup)?;
    let event = TraceEvent::JobEnd {
        node: node.to_owned(),
        job: job.to_owned(),
        status: status.to_owned(),
        verdict: verdict.to_owned(),
    };
    let id = store
        .record_job_end(&setup.context, &setup.lease, &event, output, now)
        .map_err(|error| error.to_string())?;
    publish(setup, &event);
    Ok(Some(id))
}
