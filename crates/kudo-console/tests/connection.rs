//! The top bar's connection state: live, checking, reconnecting, offline, and
//! a stale approvals zero.
//!
//! implements: 5392d00d71b2d61f1888b14860ea16287e700851eb0f22a57e8cbf6b163b1d1c@5392d00d71b2d61f1888b14860ea16287e700851eb0f22a57e8cbf6b163b1d1c

mod common;

use std::time::Duration;

use kudo_console::connection::{ConnectionView, LinkState};
use kudo_console::layout::THREE_PANES;
use kudo_console::model::{ApprovalView, ConsoleData};
use kudo_console::selection::Selection;

fn view(state: LinkState, age_s: u64) -> ConnectionView {
    ConnectionView {
        state,
        age: Duration::from_secs(age_s),
        attempts: 1,
    }
}

#[test]
fn the_top_bar_names_the_connection_state() {
    for (state, age_s, text) in [
        (LinkState::Live, 0, "live"),
        (LinkState::Checking, 12, "checking"),
        (LinkState::Reconnecting, 12, "reconnecting 12s"),
        (LinkState::Offline, 180, "offline 3m"),
    ] {
        let html = common::render_connected(
            THREE_PANES,
            ConsoleData::default(),
            Selection::default(),
            view(state, age_s),
        );
        let html = common::markup(&html);
        assert!(html.contains(text), "{text:?} missing from {html}");
        assert!(
            html.contains(&format!("data-conn=\"{}\"", state.attr())),
            "{} missing from {html}",
            state.attr()
        );
    }
}

#[test]
fn a_stale_view_never_shows_a_trustworthy_zero() {
    let html = common::render_connected(
        THREE_PANES,
        ConsoleData::default(),
        Selection::default(),
        view(LinkState::Reconnecting, 12),
    );
    let html = common::markup(&html);
    assert!(html.contains("approvals · stale"), "{html}");
    assert!(html.contains("data-badge=\"stale\""), "{html}");
}

#[test]
fn a_live_view_shows_none() {
    let html = common::render_connected(
        THREE_PANES,
        ConsoleData::default(),
        Selection::default(),
        view(LinkState::Live, 0),
    );
    let html = common::markup(&html);
    assert!(html.contains("approvals · none"), "{html}");
    assert!(html.contains("data-badge=\"none\""), "{html}");
}

fn waiting() -> ApprovalView {
    ApprovalView {
        node: "pc".into(),
        job: "j-1".into(),
        argv: vec!["df".into(), "-h".into()],
        cwd: "/tmp".into(),
        owner: "/tmp".into(),
        waited_s: 10,
        left_s: 1_700,
        context: None,
    }
}

#[test]
fn a_stale_count_is_still_marked() {
    let html = common::render_connected(
        THREE_PANES,
        ConsoleData {
            approvals: vec![waiting()],
            ..ConsoleData::default()
        },
        Selection::default(),
        view(LinkState::Reconnecting, 12),
    );
    let html = common::markup(&html);
    assert!(html.contains("1 approval"), "{html}");
    assert!(html.contains("data-badge=\"waiting\""), "{html}");
    assert!(html.contains("data-stale=\"true\""), "{html}");
}
