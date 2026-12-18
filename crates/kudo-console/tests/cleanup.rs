//! Cleaning up console state: clearing finished node jobs and archiving
//! contexts without deleting history.

mod common;

use kudo_console::layout::THREE_PANES;
use kudo_console::model::{ArchivedContextCard, ConsoleData, ContextCard, ContextDetail};
use kudo_console::selection::Selection;

fn markup(data: ConsoleData, selection: Selection) -> String {
    let html = common::render_with(THREE_PANES, data, selection);
    common::markup(&html).to_owned()
}

fn context(id: &str) -> ContextCard {
    ContextCard {
        id: id.into(),
        title: "cleanup".into(),
        ..ContextCard::default()
    }
}

#[test]
fn the_where_pane_lists_archived_contexts_with_unarchive() {
    let id = "c".repeat(64);
    let html = markup(
        ConsoleData {
            contexts: vec![context(&id)],
            archived: vec![ArchivedContextCard {
                id: "d".repeat(64),
                title: "old work".into(),
            }],
            ..ConsoleData::default()
        },
        Selection::default(),
    );
    assert!(html.contains("archived (1)"), "{html}");
    assert!(html.contains("old work"), "{html}");
    assert!(html.contains("unarchive"), "{html}");
}

#[test]
fn archived_contexts_stay_clickable_and_do_not_look_gone_while_loading() {
    let id = "d".repeat(64);
    let mut selection = Selection::default();
    selection.select_context(id.clone());
    let html = markup(
        ConsoleData {
            archived: vec![ArchivedContextCard {
                id: id.clone(),
                title: "old work".into(),
            }],
            ..ConsoleData::default()
        },
        selection,
    );
    assert!(html.contains("data-selected=\"true\""), "{html}");
    assert!(html.contains("loading the context"), "{html}");
    assert!(!html.contains("this context is not here"), "{html}");
}

#[test]
fn a_selected_archived_context_offers_unarchive() {
    let id = "d".repeat(64);
    let mut selection = Selection::default();
    selection.select_context(id.clone());
    let html = markup(
        ConsoleData {
            archived: vec![ArchivedContextCard {
                id: id.clone(),
                title: "old work".into(),
            }],
            selected: Some(ContextDetail {
                id,
                title: "old work".into(),
                ..ContextDetail::default()
            }),
            ..ConsoleData::default()
        },
        selection,
    );
    assert!(html.contains(">unarchive</button>"), "{html}");
}

#[test]
fn a_selected_context_offers_archive() {
    let id = "c".repeat(64);
    let mut selection = Selection::default();
    selection.select_context(id.clone());
    let html = markup(
        ConsoleData {
            contexts: vec![context(&id)],
            selected: Some(ContextDetail {
                id,
                title: "cleanup".into(),
                ..ContextDetail::default()
            }),
            ..ConsoleData::default()
        },
        selection,
    );
    assert!(html.contains(">archive</button>"), "{html}");
}

#[cfg(feature = "server")]
mod server_side {
    use kudo_console::cleanup::{clear_message, clear_request};
    use moco_job::wire::WireCaller;

    #[test]
    fn clearing_finished_jobs_is_console_scoped_and_reports_its_count() {
        assert_eq!(clear_request().caller, WireCaller::Console);
        assert_eq!(clear_message("pc", 3), "cleared 3 finished job(s) on pc");
        assert_eq!(clear_message("pc", 0), "no finished jobs on pc");
    }
}
