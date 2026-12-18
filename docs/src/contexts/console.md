# The console

`crates/kudo-console` is kudo's human surface: a Dioxus fullstack app. Its server links the context engine (with this machine's mirror) and the hub client; the page calls it through server functions.

On a wide screen the panes sit side by side: *where* (contexts and nodes), then either the selected context's **head** (with a box to enqueue an ask) and **trace**, or the selected node's **jobs** and one **job**'s output. A top bar says where you are, steps back, and carries the approvals badge and theme toggle.

## Intake

The inbox lists remote intake notes with their design, author, machine, session, and receipt time. Notes remain design input for a person or task-specific puppet; the console does not launch implementation workers.

## On a phone

Below 720 px wide the console shows **one pane at a time**, the deepest thing selected: the list; a context (with *head* / *trace* / *measures* tabs); a node's jobs; or a job's output. **‹ back** in the top bar — or the phone's own back — steps out one level. The approvals badge stays in the top bar on every level.

The selection lives in the URL fragment (`#c=<context>&t=trace`, `#n=<node>&j=<job>`, `&tray=1`), so a reload or a link sent to another device lands on the same place. A link that no longer parses lands on the list. Nothing typed goes into the URL.

The theme follows the system unless you pick one: **◐** cycles system → dark → light → system, remembered in that browser only. A downward drag at the top of a pane scrolls the pane rather than reloading the page.

## Cleanup and archived contexts

**Archive** hides a context from the active list without deleting its history or queued work. Archiving and unarchiving append records to the context store. Archived contexts remain selectable for their head, trace, and measures, and offer **unarchive** when you want them back in the active list.

**Clear finished** on a node asks the node to forget terminal job records. Live jobs are preserved and never signaled. The action requires a second tap and reports how many finished records were removed.

## Live updates and reconnection

The top bar carries the page's connection state: **live**, **checking**, **reconnecting**, or **offline**, with the age of the last successful read where relevant. The state comes from completed reads, not from a request being in flight.

A page never waits forever on an update request. A long-poll that misses its deadline is abandoned and retried with jittered backoff. Sleeping the phone, backgrounding the browser, switching networks, or restoring the page abandons the stalled request and re-reads the console. While the connection is not live, the approvals badge reads **stale** and the last data remains visible.

## Jobs and approvals

Every node is governed. An ad-hoc command with no matching rule waits for the author's verdict. The console lists pending job approvals and external MCP approvals, and applies allow/deny decisions through the hub. A context-bound session's job starts and ends can also appear in that context's trace.

The context's **measures** tab derives counters from existing store records: leases, claims, submit attempts, completed and blocked items, releases, re-claims, lease ends, downgraded submissions, and inbox entries. Historical submissions without downgrade metadata show **unknown**. Bare CLI sessions and phone-only actions are marked **not recorded**.

## Running it

In the dev shell (`nix develop`), from the repository root:

```
dx serve -p kudo-console --web --fullstack
```

or run a built server directly:

```
dx build -p kudo-console --web --fullstack --release
cd target/dx/kudo-console/release/web && ./server
```

Use the release build for anything reached over a network. It reads the same environment as `kudo-shim`: `KUDO_CONTEXT_STORE` (or the default store), `KUDO_CONTEXT_MIRROR` and `AWS_*` for a mirror, and `KUDO_HUB_ADDR` for nodes and live updates. It listens on `IP`:`PORT`, **`127.0.0.1:8080` by default**.

The console has **no authentication**: anyone who can reach it can read every context and enqueue asks. It refuses cross-origin writes, but has no user login. Leave `IP` unset and use an SSH tunnel for remote access. To reach it through a hostname, list that name in `KUDO_CONSOLE_HOSTS`; other `Host` values are refused.
