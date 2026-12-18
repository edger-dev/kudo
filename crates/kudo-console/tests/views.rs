//! What the console shows, read from the store: context counts and the
//! selected context's head and trace.
//!
//! implements: d7562b1ac2f15d346f0a98561dc3da3351fabcd807f4ce4bbcd614f2f2a73c1f@9ac5369cd207a2da44b4ac1698c0b6725ef7ab4d94798e3411253a0c60d32c29

#![cfg(feature = "server")]
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use kudo_console::views;
use kudo_context::{ContextStore, Submission, TraceEvent};

const T0: i64 = 1_792_500_000;

fn store(name: &str) -> ContextStore {
    let dir = std::env::temp_dir().join(format!("kudo-console-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    ContextStore::init(&dir).unwrap()
}

#[test]
fn a_card_shows_queue_counts() {
    let store = store("cards");
    let ctx = store.create_context("carded", "# carded\n", T0).unwrap();
    store.enqueue(&ctx, "one", T0).unwrap();

    let cards = views::contexts(&store, T0 + 3).unwrap();
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!(card.title, "carded");
    assert_eq!(card.ready, 1);
    assert_eq!(card.submitted, 0);
}

// implements: 8c1fc5e54c5e48bb4086bd6b27a2d09bf41e100de7c743c6b04fd44b48af3d54
#[test]
fn a_blocked_attempt_is_waiting_not_submitted() {
    let store = store("blocked");
    let ctx = store.create_context("blocked", "# b\n", T0).unwrap();
    store.enqueue(&ctx, "dependent", T0).unwrap();
    let blocker = store.enqueue(&ctx, "blocker", T0).unwrap();
    let claim = store.pull(&ctx, "lease", T0, 600).unwrap().unwrap();
    store
        .submit(
            &claim.id,
            &Submission {
                head: "not landed\n".into(),
                log: "waiting".into(),
                blocked_on: vec![blocker],
                ..Default::default()
            },
            T0 + 1,
        )
        .unwrap();

    let card = &views::contexts(&store, T0 + 2).unwrap()[0];
    assert_eq!(card.ready, 1, "only the blocker is ready");
    assert_eq!(card.waiting, 1);
    assert_eq!(card.submitted, 0);
}

#[test]
fn the_detail_is_the_head_and_the_trace_newest_first() {
    let store = store("detail");
    let ctx = store
        .create_context("detailed", "# detailed\nstate: new\n", T0)
        .unwrap();
    store
        .record_trace(&ctx, "l", &TraceEvent::LeaseStart, T0)
        .unwrap();
    store
        .record_trace(&ctx, "l", &TraceEvent::LeaseEnd("budget".into()), T0 + 5)
        .unwrap();
    let detail = views::detail(&store, &ctx.0).unwrap();
    assert_eq!(detail.title, "detailed");
    assert!(detail.head.contains("state: new"));
    assert!(!detail.forked);
    let lines: Vec<&str> = detail.trace.iter().map(|row| row.line.as_str()).collect();
    assert_eq!(lines, ["lease-end budget", "lease-start"]);
}

#[test]
fn a_selection_that_does_not_resolve_still_lists_the_contexts() {
    let store = store("badsel");
    store.create_context("still here", "# s\n", T0).unwrap();
    let data = views::console(&store, Some("ffffffffffff".into()), T0);
    assert_eq!(data.contexts.len(), 1, "{data:?}");
    assert!(data.selected.is_none());
    assert!(
        data.error
            .as_deref()
            .is_some_and(|error| error.contains("ffffffffffff")),
        "{data:?}"
    );
}

/// A card counts the items not yet due and names the next one's time.
// implements: 716432a845eb22babf957938aaa9a9c0f3cd3bea3ebee24c89a5147a795e7e2b
#[test]
fn a_card_counts_what_is_not_yet_due() {
    let store = store("not-yet-due");
    let ctx = store.create_context("lab", "# lab\n", T0).unwrap();
    store
        .enqueue_due(&ctx, "later", Some(T0 + 3600), T0)
        .unwrap();
    store
        .enqueue_due(&ctx, "sooner", Some(T0 + 600), T0)
        .unwrap();
    let card = views::contexts(&store, T0).unwrap().remove(0);
    assert_eq!(card.ready, 0);
    assert_eq!(card.later, 2);
    assert_eq!(card.next_due.as_deref(), Some("2026-10-20T12:50:00Z"));
}

#[test]
fn an_archived_context_leaves_the_active_list_but_stays_readable() {
    let store = store("archived");
    let ctx = store
        .create_context("archived detail", "# archived detail\n", T0)
        .unwrap();
    store.archive_context(&ctx, T0 + 1).unwrap();

    assert!(views::contexts(&store, T0 + 2).unwrap().is_empty());
    let data = views::console(&store, Some(ctx.0.clone()), T0 + 2);
    assert!(data.contexts.is_empty());
    assert_eq!(data.archived.len(), 1);
    assert_eq!(data.archived[0].id, ctx.0);
    let selected = data
        .selected
        .expect("the selected archived context still reads");
    assert_eq!(selected.title, "archived detail");
    assert_eq!(selected.id, ctx.0);
}
