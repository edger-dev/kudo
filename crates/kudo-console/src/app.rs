//! The page: fetches through the server functions, holds the selection (and
//! keeps it in the URL), the theme (and keeps it in this browser), and hands
//! the shell the layout value and the data.
//!
//! implements: c528784984b47760ebd631769b982975d30c7c10de5c2d98733b7a85571b1410@c528784984b47760ebd631769b982975d30c7c10de5c2d98733b7a85571b1410
//! implements: 2dd989d6ce0f4135c0d8d3ab6e99e065ed03fe3dbf1827d5621d289458cd4351@2dd989d6ce0f4135c0d8d3ab6e99e065ed03fe3dbf1827d5621d289458cd4351
//! implements: 1915546ff9a9c5d37b444c880e04ceb50ef92a8d5e6b018a086a871c79560c6e@3562cfa8de559d6d7780429d903d52034be66082504d3e7e68120ff09bd272c9

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;

#[cfg(target_arch = "wasm32")]
use std::time::Duration;

#[cfg(target_arch = "wasm32")]
use futures_util::StreamExt;
#[cfg(target_arch = "wasm32")]
use futures_util::future::{Either, select};

#[cfg(target_arch = "wasm32")]
use crate::connection::Connection;
use crate::connection::{ConnectionView, LinkState, Wake};
use crate::history::{History, Write};
use crate::layout::{Layout, THREE_PANES};
use crate::model::{ConsoleData, JobOutput};
use crate::selection::{Notice, Outcome, Selection};
use crate::shell::Shell;
use crate::theme::Theme;

/// The arrangement this console shows: change this value, not the components.
pub const LAYOUT: Layout = THREE_PANES;

/// The most of a job's output the page keeps.
#[cfg_attr(
    not(target_arch = "wasm32"),
    allow(dead_code, reason = "the follow is the page's")
)]
const OUTPUT_KEPT: usize = 64 * 1024;

/// Wait a while (the page only; at once elsewhere).
pub(crate) async fn pause(millis: u32) {
    #[cfg(target_arch = "wasm32")]
    gloo_timers::future::TimeoutFuture::new(millis).await;
    #[cfg(not(target_arch = "wasm32"))]
    let _ = millis;
}

/// The longest a page waits for a read before it treats the request as dead.
#[cfg(target_arch = "wasm32")]
const READ_MS: u32 = 15_000;

/// The longest a resumed page waits for its cheap version probe.
#[cfg(target_arch = "wasm32")]
const PROBE_MS: u32 = 10_000;

/// The long-poll's client-side deadline, in milliseconds.
#[cfg(target_arch = "wasm32")]
fn deadline_ms() -> u32 {
    u32::try_from(crate::connection::DEADLINE.as_millis()).unwrap_or(15_000)
}

/// The wall clock: sleep and resume move it; timers may not.
#[cfg(target_arch = "wasm32")]
fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

/// How long to wait before the next retry, jittered.
#[cfg(target_arch = "wasm32")]
fn retry_wait(connection: &Connection) -> Duration {
    connection.jittered_backoff(now_ms() as u32)
}

/// What a bounded read says when the page gives up on it.
#[cfg(target_arch = "wasm32")]
const NO_ANSWER: &str = "the console server did not answer";

/// Whether `error` is the page's own timeout, rather than a hard failure.
#[cfg(target_arch = "wasm32")]
fn no_answer(error: &ServerFnError) -> bool {
    error.to_string().contains(NO_ANSWER)
}

/// `future`, but a page never waits forever: a read past `READ_MS` is an
/// error. On the server there is no page and no timeout.
async fn bounded<T>(
    future: impl std::future::Future<Output = Result<T, ServerFnError>>,
) -> Result<T, ServerFnError> {
    #[cfg(target_arch = "wasm32")]
    {
        let call = Box::pin(future);
        let timeout = Box::pin(gloo_timers::future::TimeoutFuture::new(READ_MS));
        match select(call, timeout).await {
            Either::Left((result, _)) => result,
            Either::Right(((), _)) => Err(ServerFnError::new(NO_ANSWER)),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        future.await
    }
}

/// What one long-poll beat ended as.
#[cfg(target_arch = "wasm32")]
enum Beat {
    Version(Result<u64, ServerFnError>),
    Timeout,
    Wake(Wake),
    Lost,
}

/// Wait for the version to move, the deadline, or a wake.
#[cfg(target_arch = "wasm32")]
async fn beat(
    seen: u64,
    wake: Option<&mut futures_channel::mpsc::UnboundedReceiver<Wake>>,
) -> Beat {
    let poll = Box::pin(crate::api::wait_version(seen));
    match wake {
        Some(wake) => {
            let timeout = Box::pin(gloo_timers::future::TimeoutFuture::new(deadline_ms()));
            let next = Box::pin(wake.next());
            let either = Box::pin(select(timeout, next));
            match select(poll, either).await {
                Either::Left((result, _)) => Beat::Version(result),
                Either::Right((Either::Left(((), _)), _)) => Beat::Timeout,
                Either::Right((Either::Right((Some(wake), _)), _)) => Beat::Wake(wake),
                Either::Right((Either::Right((None, _)), _)) => Beat::Lost,
            }
        }
        None => {
            let timeout = Box::pin(gloo_timers::future::TimeoutFuture::new(deadline_ms()));
            match select(poll, timeout).await {
                Either::Left((result, _)) => Beat::Version(result),
                Either::Right(((), _)) => Beat::Timeout,
            }
        }
    }
}

/// What a probe ended as.
#[cfg(target_arch = "wasm32")]
enum Probed {
    Version(Option<u64>),
    Woke(Wake),
    Lost,
}

/// The cheap version probe a resumed page makes before it reads the store.
/// It steps once a second so the indicator's age stays current, and a wake can
/// end it at once.
#[cfg(target_arch = "wasm32")]
async fn probe(
    mut wake: Option<&mut futures_channel::mpsc::UnboundedReceiver<Wake>>,
    connection: &Connection,
    mut view: Signal<ConnectionView>,
) -> Probed {
    let mut call = Box::pin(crate::api::console_version());
    let deadline = now_ms().saturating_add(u64::from(PROBE_MS));
    loop {
        let now = now_ms();
        view.set(connection.view(now));
        if now >= deadline {
            return Probed::Version(None);
        }
        let step = (deadline - now).min(1_000);
        let timer = Box::pin(gloo_timers::future::TimeoutFuture::new(
            u32::try_from(step).unwrap_or(u32::MAX),
        ));
        if let Some(rx) = wake.as_mut() {
            let next = Box::pin(rx.next());
            let either = Box::pin(select(timer, next));
            match select(&mut call, either).await {
                Either::Left((result, _)) => return Probed::Version(result.ok()),
                Either::Right((Either::Left(((), _)), _)) => {}
                Either::Right((Either::Right((Some(wake), _)), _)) => return Probed::Woke(wake),
                Either::Right((Either::Right((None, _)), _)) => return Probed::Lost,
            }
        } else {
            match select(&mut call, timer).await {
                Either::Left((result, _)) => return Probed::Version(result.ok()),
                Either::Right(((), _)) => {}
            }
        }
    }
}

/// What a backoff ended as.
#[cfg(target_arch = "wasm32")]
enum Rest {
    Elapsed,
    Woke(Wake),
    Lost,
}

/// Sleep in one-second steps (so the indicator's age stays current), ending
/// early on a wake.
#[cfg(target_arch = "wasm32")]
async fn rest(
    wait: Duration,
    mut wake: Option<&mut futures_channel::mpsc::UnboundedReceiver<Wake>>,
    connection: &Connection,
    mut view: Signal<ConnectionView>,
) -> Rest {
    let deadline = now_ms().saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
    loop {
        let now = now_ms();
        view.set(connection.view(now));
        if now >= deadline {
            return Rest::Elapsed;
        }
        let step = (deadline - now).min(1_000);
        let timer = Box::pin(gloo_timers::future::TimeoutFuture::new(
            u32::try_from(step).unwrap_or(u32::MAX),
        ));
        if let Some(rx) = wake.as_mut() {
            let next = Box::pin(rx.next());
            match select(timer, next).await {
                Either::Left(((), _)) => {}
                Either::Right((Some(wake), _)) => return Rest::Woke(wake),
                Either::Right((None, _)) => return Rest::Lost,
            }
        } else {
            timer.await;
        }
    }
}

/// Turn the browser's visibility and network events into wakes.
#[cfg(target_arch = "wasm32")]
async fn listen(wake_tx: &mut futures_channel::mpsc::UnboundedSender<Wake>) {
    let mut events = document::eval(
        r#"
        const send = (reason) => { try { dioxus.send(reason); } catch (e) {} };
        document.addEventListener("visibilitychange", () => { if (!document.hidden) send("visible"); });
        window.addEventListener("focus", () => send("focus"));
        window.addEventListener("pageshow", () => send("pageshow"));
        window.addEventListener("online", () => send("online"));
        window.addEventListener("offline", () => send("offline"));
        await new Promise(() => {});
        "#,
    );
    while let Ok(reason) = events.recv::<String>().await {
        let wake = match reason.as_str() {
            "offline" => Wake::Offline,
            "online" => Wake::Online,
            "focus" => Wake::Focus,
            "pageshow" => Wake::PageShow,
            _ => Wake::Visible,
        };
        let _ = wake_tx.unbounded_send(wake);
    }
}

/// Apply a wake to the policy and the top bar.
#[cfg(target_arch = "wasm32")]
fn handle_wake(
    wake: Wake,
    connection: &mut Connection,
    mut view: Signal<ConnectionView>,
    now: u64,
    mut tick: Signal<u64>,
) {
    match wake {
        Wake::Offline => connection.went_offline(),
        Wake::Online | Wake::Visible | Wake::Focus | Wake::PageShow => {
            if connection.is_offline() {
                connection.came_online(now);
            } else {
                let _ = connection.woke(now);
            }
            // A resume re-reads the console at once, rather than waiting for
            // the probe or the next beat: an approval may have arrived while
            // the page was away.
            tick += 1;
        }
    }
    view.set(connection.view(now));
}

/// The page's one live loop: probe, long-poll, resync, and back off, with the
/// deadline and the wake channel able to end any wait.
#[cfg(target_arch = "wasm32")]
async fn pulse(
    wake_rx: Rc<RefCell<Option<futures_channel::mpsc::UnboundedReceiver<Wake>>>>,
    mut connection: Signal<ConnectionView>,
    mut tick: Signal<u64>,
) {
    let Some(mut wake_rx) = wake_rx.borrow_mut().take() else {
        return;
    };
    let mut conn = Connection::new(now_ms());
    let mut seen = 0u64;
    let mut probe_now = false;
    let mut wake_open = true;
    connection.set(conn.view(now_ms()));
    loop {
        if conn.is_offline() {
            match rest(
                Duration::from_secs(30),
                if wake_open { Some(&mut wake_rx) } else { None },
                &conn,
                connection,
            )
            .await
            {
                Rest::Woke(wake) => {
                    handle_wake(wake, &mut conn, connection, now_ms(), tick);
                    probe_now = true;
                }
                Rest::Lost => wake_open = false,
                Rest::Elapsed => {
                    // A missed `online` event must not park the page: probe
                    // once a while, and recover if the server answers.
                    conn.begin(now_ms());
                    if let Probed::Version(Some(version)) = probe(None, &conn, connection).await {
                        conn.came_online(now_ms());
                        let _ = conn.succeeded(now_ms());
                        seen = version;
                        connection.set(conn.view(now_ms()));
                        tick += 1;
                        probe_now = false;
                    }
                }
            }
            continue;
        }
        if probe_now {
            conn.begin(now_ms());
            match probe(
                if wake_open { Some(&mut wake_rx) } else { None },
                &conn,
                connection,
            )
            .await
            {
                Probed::Version(Some(version)) => {
                    let _ = conn.succeeded(now_ms());
                    seen = version;
                    connection.set(conn.view(now_ms()));
                    tick += 1;
                }
                Probed::Version(None) => {
                    let _ = conn.failed(now_ms());
                    let wait = retry_wait(&conn);
                    match rest(
                        wait,
                        if wake_open { Some(&mut wake_rx) } else { None },
                        &conn,
                        connection,
                    )
                    .await
                    {
                        Rest::Woke(wake) => {
                            handle_wake(wake, &mut conn, connection, now_ms(), tick)
                        }
                        Rest::Lost => wake_open = false,
                        Rest::Elapsed => {}
                    }
                    probe_now = true;
                    continue;
                }
                Probed::Woke(wake) => {
                    handle_wake(wake, &mut conn, connection, now_ms(), tick);
                    probe_now = true;
                    continue;
                }
                Probed::Lost => {
                    wake_open = false;
                    let _ = conn.failed(now_ms());
                    let wait = retry_wait(&conn);
                    let _ = rest(wait, None, &conn, connection).await;
                    probe_now = true;
                    continue;
                }
            }
        }
        conn.begin(now_ms());
        let next = if wake_open {
            beat(seen, Some(&mut wake_rx)).await
        } else {
            beat(seen, None).await
        };
        match next {
            Beat::Version(Ok(version)) => {
                let _ = conn.succeeded(now_ms());
                seen = version;
                connection.set(conn.view(now_ms()));
                tick += 1;
                probe_now = false;
            }
            Beat::Version(Err(_)) => {
                let _ = conn.failed(now_ms());
                let wait = retry_wait(&conn);
                match rest(
                    wait,
                    if wake_open { Some(&mut wake_rx) } else { None },
                    &conn,
                    connection,
                )
                .await
                {
                    Rest::Woke(wake) => handle_wake(wake, &mut conn, connection, now_ms(), tick),
                    Rest::Lost => wake_open = false,
                    Rest::Elapsed => {}
                }
                probe_now = true;
            }
            Beat::Timeout => {
                let now = now_ms();
                if !conn.timed_out(now) {
                    let _ = conn.failed(now);
                }
                let wait = retry_wait(&conn);
                match rest(
                    wait,
                    if wake_open { Some(&mut wake_rx) } else { None },
                    &conn,
                    connection,
                )
                .await
                {
                    Rest::Woke(wake) => handle_wake(wake, &mut conn, connection, now_ms(), tick),
                    Rest::Lost => wake_open = false,
                    Rest::Elapsed => {}
                }
                probe_now = true;
            }
            Beat::Wake(wake) => {
                handle_wake(wake, &mut conn, connection, now_ms(), tick);
                probe_now = true;
            }
            Beat::Lost => {
                wake_open = false;
                let _ = conn.failed(now_ms());
                let wait = retry_wait(&conn);
                let _ = rest(wait, None, &conn, connection).await;
                probe_now = true;
            }
        }
    }
}

/// Step back through the browser's history, when the entry behind is the
/// level being stepped out to; whether it did.
pub(crate) fn history_back() -> bool {
    let (Some(history), Some(selection)) = (
        try_consume_context::<Signal<History>>(),
        try_consume_context::<Signal<Selection>>(),
    ) else {
        return false;
    };
    browser_back(history, selection)
}

fn browser_back(history: Signal<History>, selection: Signal<Selection>) -> bool {
    if !history.peek().back_is_browser_back(&selection.peek()) {
        return false;
    }
    document::eval("history.back();");
    true
}

/// `text` with at most its last `OUTPUT_KEPT` bytes, cut at a character.
#[cfg_attr(
    not(target_arch = "wasm32"),
    allow(dead_code, reason = "the follow is the page's")
)]
fn keep_tail(text: &mut String) {
    if text.len() <= OUTPUT_KEPT {
        return;
    }
    let mut cut = text.len() - OUTPUT_KEPT;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
}

fn last_success<T>(last: Option<T>, current: Option<Result<T, ServerFnError>>) -> Option<T> {
    match current {
        Some(Ok(value)) => Some(value),
        Some(Err(_)) | None => last,
    }
}

#[component]
pub fn App() -> Element {
    let mut selection = use_context_provider(|| Signal::new(Selection::default()));
    use_context_provider(|| Signal::new(Notice::default()));
    use_context_provider(|| Signal::new(Outcome::default()));
    let theme = use_context_provider(|| Signal::new(Theme::default()));
    let mut history = use_context_provider(|| Signal::new(History::default()));

    // The URL: read on load and on the browser's back and forward; written as
    // the selection changes — deeper pushes an entry, anything else rewrites
    // the current one. Each entry carries its index, so the page knows where
    // in its entries the browser is (the page only).
    use_future(move || async move {
        if cfg!(not(target_arch = "wasm32")) {
            return;
        }
        let mut follow = document::eval(
            r#"
            const here = () => [location.hash, history.state && Number.isInteger(history.state.kudo) ? history.state.kudo : null];
            dioxus.send(here());
            window.addEventListener("popstate", () => dioxus.send(here()));
            await new Promise(() => {});
            "#,
        );
        while let Ok((hash, index)) = follow.recv::<(String, Option<usize>)>().await {
            let next = Selection::from_fragment(&hash);
            if history.write().arrived(index, next.clone()) {
                document::eval("history.replaceState({kudo: 0}, '');");
            }
            if *selection.peek() != next {
                selection.set(next);
            }
        }
    });
    use_effect(move || {
        let now = selection.read().clone();
        let Some(write) = history.write().record(&now) else {
            return;
        };
        let fragment = now.fragment();
        // An empty fragment still has to clear the old one from the address.
        let url = if fragment.is_empty() {
            "location.pathname + location.search".to_owned()
        } else {
            format!("{fragment:?}")
        };
        let (call, index) = match write {
            Write::Push(i) => ("pushState", i),
            Write::Replace(i) => ("replaceState", i),
        };
        document::eval(&format!("history.{call}({{kudo: {index}}}, '', {url});"));
    });
    // Esc closes the tray wherever focus is (the page only).
    use_future(move || async move {
        if cfg!(not(target_arch = "wasm32")) {
            return;
        }
        let mut keys = document::eval(
            r#"
            document.addEventListener("keydown", (e) => { if (e.key === "Escape") dioxus.send(true); });
            await new Promise(() => {});
            "#,
        );
        while keys.recv::<bool>().await.is_ok() {
            if selection.peek().tray && !browser_back(history, selection) {
                selection.write().back();
            }
        }
    });

    // The theme: read from this browser once, kept there as it changes. A
    // refused or missing storage is the system's theme.
    let mut theme_read = use_signal(|| false);
    use_future(move || async move {
        if cfg!(not(target_arch = "wasm32")) {
            return;
        }
        let stored = document::eval(
            r#"try { return localStorage.getItem("kudo-theme") || ""; } catch (e) { return ""; }"#,
        )
        .join::<String>()
        .await
        .unwrap_or_default();
        let mut theme = theme;
        theme.set(Theme::from_stored(&stored));
        theme_read.set(true);
    });
    use_effect(move || {
        let now = theme();
        if !*theme_read.peek() {
            return;
        }
        document::eval(&format!(
            r#"try {{ localStorage.setItem("kudo-theme", "{}"); }} catch (e) {{}}"#,
            now.stored()
        ));
    });

    // The taken-over pane's screen, polled on its own beat: a cheap call, not
    // a re-read of the whole console.
    #[cfg_attr(
        not(target_arch = "wasm32"),
        allow(unused_mut, reason = "the poll is the page's")
    )]
    let mut screen_tick = use_signal(|| 0u64);
    // Bumped on every long-poll answer: something moved, or a while passed.
    let tick = use_signal(|| 0u64);
    // The live connection: what counts as alive, when to retry, and what the
    // top bar says. One channel carries the browser's wakes into the pulse.
    let connection = use_signal(ConnectionView::default);
    let (wake_tx, wake_rx) = use_hook(|| {
        let (tx, rx) = futures_channel::mpsc::unbounded::<Wake>();
        (tx, Rc::new(RefCell::new(Some(rx))))
    });
    use_future(move || {
        let mut wake_tx = wake_tx.clone();
        async move {
            #[cfg(target_arch = "wasm32")]
            listen(&mut wake_tx).await;
            #[cfg(not(target_arch = "wasm32"))]
            let _ = &mut wake_tx;
        }
    });
    use_future(move || {
        let wake_rx = wake_rx.clone();
        async move {
            #[cfg(target_arch = "wasm32")]
            pulse(wake_rx, connection, tick).await;
            #[cfg(not(target_arch = "wasm32"))]
            let _ = (wake_rx, connection, tick);
        }
    });
    // A pane being taken over, and a node's jobs, have no events: re-read
    // every second (the screen) or three (the jobs) while shown (in the page
    // only).
    #[cfg_attr(
        not(target_arch = "wasm32"),
        allow(unused_mut, reason = "the poll is the page's")
    )]
    let mut jobs_tick = use_signal(|| 0u64);
    use_future(move || async move {
        #[cfg(target_arch = "wasm32")]
        for beat in 0u64.. {
            pause(1000).await;
            if selection.peek().pane.is_some() {
                screen_tick += 1;
            }
            if beat % 3 == 0 && selection.peek().node.is_some() {
                jobs_tick += 1;
            }
        }
    });
    // The selected job's output, followed: each read starts where the last
    // ended, until the job has ended (in the page only).
    #[cfg_attr(
        not(target_arch = "wasm32"),
        allow(unused_mut, reason = "the follow is the page's")
    )]
    let mut output = use_signal(|| None::<JobOutput>);
    use_future(move || async move {
        #[cfg(target_arch = "wasm32")]
        loop {
            let (node, job) = {
                let s = selection.peek();
                (s.node.clone(), s.job.clone())
            };
            let (Some(node), Some(job)) = (node, job) else {
                if output.peek().is_some() {
                    output.set(None);
                }
                pause(500).await;
                continue;
            };
            let held = output
                .peek()
                .clone()
                .filter(|o| o.node == node && o.job == job);
            if held.as_ref().is_some_and(|o| !o.follow()) {
                pause(1000).await;
                continue;
            }
            let from = held.as_ref().map_or(0, |o| o.next_offset);
            let read = bounded(crate::api::job_output(node.clone(), job.clone(), from)).await;
            // A job that cannot be read at all (gone, a stale link) says so,
            // rather than "reading" forever; a live one that fails a read
            // keeps what it had and tries again. A page timeout is retryable:
            // the node may simply have been slow.
            if let (Err(e), None) = (&read, &held) {
                output.set(Some(JobOutput {
                    node,
                    job,
                    state: format!("could not be read: {e}"),
                    tone: "bad".to_owned(),
                    retrying: no_answer(e),
                    ..JobOutput::default()
                }));
                pause(1000).await;
                continue;
            }
            if let Ok(next) = read {
                let merged = match held {
                    Some(mut o) => {
                        if next.skipped > 0 {
                            o.text.push_str(&format!(
                                "\n[… {} bytes the node dropped …]\n",
                                next.skipped
                            ));
                        }
                        o.text.push_str(&next.text);
                        keep_tail(&mut o.text);
                        o.next_offset = next.next_offset;
                        o.skipped += next.skipped;
                        o.state = next.state;
                        o.tone = next.tone;
                        o.live = next.live;
                        o.retrying = false;
                        o
                    }
                    None => {
                        let mut o = next;
                        o.retrying = false;
                        keep_tail(&mut o.text);
                        o
                    }
                };
                // The selection may have moved while the read was out.
                let s = selection.peek();
                if s.node.as_deref() == Some(merged.node.as_str())
                    && s.job.as_deref() == Some(merged.job.as_str())
                {
                    drop(s);
                    output.set(Some(merged));
                }
            }
            pause(1000).await;
        }
    });

    let data = use_resource(move || {
        let _ = tick();
        let selected = selection.read().context.clone();
        async move { bounded(crate::api::console_data(selected)).await }
    });
    let terminal = use_resource(move || {
        let _ = screen_tick();
        let pane = selection.read().pane.clone();
        async move {
            match pane {
                Some(pane) => bounded(crate::api::pane_screen(pane)).await.ok(),
                None => None,
            }
        }
    });
    let jobs = use_resource(move || {
        let _ = jobs_tick();
        let _ = tick();
        let node = selection.read().node.clone();
        async move {
            match node {
                Some(node) => bounded(crate::api::node_jobs(node)).await.ok(),
                None => None,
            }
        }
    });
    let mut settled = use_signal(|| None::<ConsoleData>);
    use_effect(move || {
        let next = last_success(settled(), data.read().as_ref().cloned());
        if settled() != next {
            settled.set(next);
        }
    });
    let refresh_error = data
        .read()
        .as_ref()
        .and_then(|result| result.as_ref().err().map(|error| error.to_string()));
    let mut shown = connection();
    if refresh_error.is_some() {
        // The console's own read failed or timed out: the view is stale even
        // if the long-poll still answers.
        shown.state = LinkState::Reconnecting;
    }
    match settled() {
        Some(mut d) => {
            d.error = refresh_error.or(d.error);
            d.terminal = terminal.read().clone().flatten();
            d.jobs = jobs.read().clone().flatten();
            d.output = output.read().clone();
            rsx! { Shell { layout: LAYOUT, data: d, connection: shown } }
        }
        None => match &*data.read() {
            Some(Err(e)) => rsx! { p { "{e}" } },
            _ => rsx! { p { "loading" } },
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_refresh_keeps_the_last_successful_data() {
        assert_eq!(super::last_success(Some(42), None), Some(42));
    }
}
