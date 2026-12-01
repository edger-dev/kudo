//! A page around the shell for rendering tests: the selection and theme it
//! would hold, provided as the page provides them.

#![allow(dead_code, reason = "each test file uses part of this")]

use dioxus::prelude::*;
use kudo_console::connection::{ConnectionView, LinkState};
use kudo_console::layout::Layout;
use kudo_console::model::ConsoleData;
use kudo_console::selection::Selection;
use kudo_console::shell::Shell;
use kudo_console::theme::Theme;

#[component]
fn Page(
    layout: Layout,
    data: ConsoleData,
    selection: Selection,
    theme: Theme,
    connection: ConnectionView,
) -> Element {
    use_context_provider(|| Signal::new(selection.clone()));
    use_context_provider(|| Signal::new(theme));
    rsx! { Shell { layout: layout, data: data, connection: connection } }
}

/// The connection a page shows once a read has succeeded.
fn live() -> ConnectionView {
    ConnectionView {
        state: LinkState::Live,
        ..ConnectionView::default()
    }
}

/// The shell's HTML for `data`, with `selection` selected.
pub fn render_with(layout: Layout, data: ConsoleData, selection: Selection) -> String {
    render_themed(layout, data, selection, Theme::System)
}

pub fn render_themed(
    layout: Layout,
    data: ConsoleData,
    selection: Selection,
    theme: Theme,
) -> String {
    let mut dom = VirtualDom::new_with_props(
        Page,
        PageProps {
            layout,
            data,
            selection,
            theme,
            connection: live(),
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// The shell's HTML with an explicit connection state.
pub fn render_connected(
    layout: Layout,
    data: ConsoleData,
    selection: Selection,
    connection: ConnectionView,
) -> String {
    let mut dom = VirtualDom::new_with_props(
        Page,
        PageProps {
            layout,
            data,
            selection,
            theme: Theme::System,
            connection,
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// The panes the page shows, in order, and the one in focus on a phone.
pub fn panes(html: &str) -> Vec<&'static str> {
    let html = markup(html);
    let mut found: Vec<(usize, &'static str)> =
        ["where", "head", "trace", "jobs", "job", "terminal"]
            .into_iter()
            .filter_map(|p| html.find(&format!("data-pane=\"{p}\"")).map(|i| (i, p)))
            .collect();
    found.sort();
    found.into_iter().map(|(_, p)| p).collect()
}

/// The page after its stylesheet, whose selectors name the same attributes.
pub fn markup(html: &str) -> &str {
    html.rsplit("</style>").next().unwrap_or(html)
}

/// The pane marked as the one a phone shows.
pub fn focused(html: &str) -> Option<&'static str> {
    let html = markup(html);
    ["where", "head", "trace", "jobs", "job", "terminal"]
        .into_iter()
        .find(|p| {
            html.contains(&format!("data-pane=\"{p}\" data-focus=\"true\""))
                || html.contains(&format!("data-focus=\"true\" data-pane=\"{p}\""))
        })
}
