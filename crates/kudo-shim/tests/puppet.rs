//! Puppet mode v1: the state store, the waiter, and the CLI around them.
//!
//! implements: 062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008@062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use hub_protocol::{SessionInfo, SessionMessage};
use kudo_worker::SessionMailbox;

fn store() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kudo-puppet-{}",
        kudo_worker::new_lease_id().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The mailbox parent for an ordinary session: `$KUDO_CONTEXT_STORE/leases`.
fn parent(store: &Path) -> PathBuf {
    store.join("leases")
}

fn shim(store: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(args)
        .env("KUDO_CONTEXT_STORE", store)
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap()
}

fn message(id: &str, from: &str, body: &str) -> SessionMessage {
    SessionMessage {
        id: id.into(),
        from: SessionInfo {
            id: from.into(),
            node: "test".into(),
            harness: "test".into(),
            workspace: "/work".into(),
            context: None,
        },
        body: body.into(),
    }
}

/// Enable a role for `session` and return its stdout.
fn enable(store: &Path, session: &str, role: &str, code: Option<&str>) -> String {
    let mut args = vec!["puppet", "enable", "--session", session, "--role", role];
    if let Some(code) = code {
        args.extend(["--code", code]);
    }
    let out = shim(store, &args);
    assert!(
        out.status.success(),
        "enable failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Wait for `child` up to `limit`, returning its status and stderr.
fn finish(mut child: std::process::Child, limit: Duration) -> (ExitStatus, String) {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                pipe.read_to_string(&mut stderr).unwrap();
            }
            return (status, stderr);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("waiter did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Enable/status/state/disable round-trip the role, code, controller and seq.
#[test]
fn puppet_state_round_trips() {
    let store = store();
    let shown = enable(&store, "s1", "target", Some("123456"));
    assert!(shown.contains("id=s1"), "{shown}");
    assert!(shown.contains("code=123456"), "{shown}");

    let status = shim(&store, &["puppet", "status", "--session", "s1"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(status.status.success());
    assert!(text.contains("role=target"), "{text}");
    assert!(text.contains("code=123456"), "{text}");
    assert!(text.contains("seq=0"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.starts_with("nonce=") && line.len() > "nonce=".len()),
        "a pairing nonce is minted: {text}"
    );

    let updated = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "s1",
            "--controller",
            "c1",
            "--target",
            "t1",
            "--seq",
            "2",
        ],
    );
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let status = shim(&store, &["puppet", "status", "--session", "s1"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("controller=c1"), "{text}");
    assert!(text.contains("target=t1"), "{text}");
    assert!(text.contains("seq=2"), "{text}");

    let off = shim(&store, &["puppet", "disable", "--session", "s1"]);
    assert!(off.status.success());
    let status = shim(&store, &["puppet", "status", "--session", "s1"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("puppet off")
    );
}

/// Without puppet state the waiter is inert: it exits 0 at once and prints
/// nothing.
#[test]
fn wait_message_is_inert_without_state() {
    let store = store();
    let started = Instant::now();
    let out = shim(
        &store,
        &["wait-message", "--session", "s1", "--window", "30"],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "was not inert");
}

/// A waiter with state wakes on mail: exit 2, the rendered message on stderr.
#[test]
fn wait_message_wakes_with_mail() {
    let store = store();
    enable(&store, "s1", "target", Some("123456"));
    let child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["wait-message", "--session", "s1", "--window", "30"])
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Let the waiter record its generation before the mail lands.
    std::thread::sleep(Duration::from_millis(300));
    SessionMailbox::new(&parent(&store), "s1")
        .deliver(&message("m1", "c1", "PUPPET 123456 #1: say hi"))
        .unwrap();
    let (status, stderr) = finish(child, Duration::from_secs(10));
    assert_eq!(status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("PUPPET 123456 #1: say hi"), "{stderr}");
    assert!(stderr.contains("c1"), "{stderr}");
}

/// A second waiter retires the first: the first exits 0 without taking mail.
#[tokio::test]
async fn a_superseded_waiter_steps_aside() {
    let store = store();
    enable(&store, "s1", "drive", None);
    let mail = parent(&store);
    let waiter = tokio::spawn(async move {
        kudo_shim::puppet::wait(&mail, "s1", Some(Duration::from_secs(10))).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // A newer waiter's token replaces this one's.
    let generation = parent(&store).join("puppet/s1.gen");
    std::fs::write(&generation, "newer").unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(outcome, kudo_shim::puppet::Wait::Superseded),
        "{outcome:?}"
    );
}

/// Resolution is `--session`, then the env, then the by-CLI mapping — and the
/// mapping carries the store its shim actually uses.
#[test]
fn session_resolution_order() {
    use kudo_shim::puppet::{remember_session_at, resolve_with_parent_at};

    let store = store();
    let parent = parent(&store);
    let cli = store.join("cli");
    let env = |value: &'static str| {
        move |key: &str| (key == kudo_shim::SESSION_ID_ENV).then(|| value.to_owned())
    };
    let resolve = |arg: Option<&str>, env: &dyn Fn(&str) -> Option<String>| {
        resolve_with_parent_at(&cli, arg, env, &parent)
    };

    assert_eq!(
        resolve(Some("arg"), &env("env")),
        Some(("arg".into(), parent.clone()))
    );
    assert_eq!(
        resolve(None, &env("env")),
        Some(("env".into(), parent.clone()))
    );

    remember_session_at(&cli, &parent, "by-cli");
    assert_eq!(
        resolve(None, &|_| None),
        Some(("by-cli".into(), parent.clone()))
    );
}

/// Mail a superseded waiter took can be put back, not swallowed.
#[test]
fn taken_mail_can_be_put_back() {
    let store = store();
    let parent = parent(&store);
    let mailbox = SessionMailbox::new(&parent, "s1");
    mailbox
        .deliver(&message("m1", "c1", "PUPPET 123456 #1: hi"))
        .unwrap();
    let taken = mailbox.take().unwrap();
    assert_eq!(taken.len(), 1);
    mailbox.put_back(&taken).unwrap();
    let again = SessionMailbox::new(&parent, "s1").take().unwrap();
    assert_eq!(again.len(), 1, "put_back must make it pending again");
    assert_eq!(again[0].body, taken[0].body);
}

/// State values are one line each: a controller id cannot inject a new code.
#[test]
fn state_values_cannot_add_lines() {
    let store = store();
    enable(&store, "s1", "target", Some("123456"));
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "s1",
            "--controller",
            "evil\ncode=222222",
        ],
    );
    assert!(out.status.success());
    let status = shim(&store, &["puppet", "status", "--session", "s1"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("code=123456"), "{text}");
    assert!(
        text.lines().all(|line| line != "code=222222"),
        "no injected code line: {text}"
    );
}

/// A state file with no role is not puppet mode.
#[test]
fn a_corrupt_state_file_is_off() {
    let store = store();
    let state = parent(&store).join("puppet/s1.state");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, "").unwrap();
    let status = shim(&store, &["puppet", "status", "--session", "s1"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("puppet off")
    );
}

/// Invalid arguments fail; they never turn into a wake or a silent no-op.
#[test]
fn invalid_arguments_are_errors() {
    let store = store();
    let out = shim(
        &store,
        &["wait-message", "--session", "s1", "--window", "abc"],
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");

    enable(&store, "s1", "target", Some("123456"));
    let out = shim(
        &store,
        &["puppet", "state", "--session", "s1", "--seq", "abc"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

/// One prompt per wake: a second pending message stays for the next stop.
#[tokio::test]
async fn one_prompt_per_wake_leaves_the_rest() {
    let store = store();
    enable(&store, "s1", "target", Some("123456"));
    let mail = parent(&store);
    let mailbox = SessionMailbox::new(&mail, "s1");
    mailbox.deliver(&message("m1", "c1", "first")).unwrap();
    mailbox.deliver(&message("m2", "c1", "second")).unwrap();
    let outcome = kudo_shim::puppet::wait(&mail, "s1", Some(Duration::from_secs(2)))
        .await
        .unwrap();
    let kudo_shim::puppet::Wait::Woke(woken) = outcome else {
        panic!("expected a wake, got {outcome:?}");
    };
    assert_eq!(woken.len(), 1);
    let rest = SessionMailbox::new(&mail, "s1").take().unwrap();
    assert_eq!(rest.len(), 1, "the other prompt must stay pending");
    assert_ne!(rest[0].body, woken[0].body);
}

/// The wake hook is merged without losing anything, is idempotent, follows a
/// changed session, and can be removed.
#[test]
fn puppet_hook_merges_idempotently_and_removes() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(
        &settings,
        r#"{"permissions":{"allow":["Bash(ls:*)"]},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"other-hook"}]}]}}"#,
    )
    .unwrap();
    let path = settings.to_str().unwrap();

    let out = shim(
        &store,
        &["puppet", "hook", "--settings", path, "--session", "s1"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(text.contains("other-hook"), "{text}");
    assert!(text.contains("Bash(ls:*)"), "{text}");
    assert_eq!(text.matches("kudo-shim wait-message").count(), 1, "{text}");
    assert!(
        text.contains("kudo-shim wait-message --session s1"),
        "{text}"
    );
    assert!(text.contains("\"asyncRewake\": true"), "{text}");
    assert!(text.contains("\"timeout\": 86400"), "{text}");

    // Running again is a no-op; a changed session updates the one hook.
    let again = shim(
        &store,
        &["puppet", "hook", "--settings", path, "--session", "s1"],
    );
    assert!(again.status.success());
    let moved = shim(
        &store,
        &["puppet", "hook", "--settings", path, "--session", "s2"],
    );
    assert!(moved.status.success());
    let text = std::fs::read_to_string(&settings).unwrap();
    assert_eq!(text.matches("kudo-shim wait-message").count(), 1, "{text}");
    assert!(text.contains("--session s2"), "{text}");
    assert!(!text.contains("--session s1"), "{text}");
    assert!(text.contains("other-hook"), "{text}");

    let off = shim(&store, &["puppet", "hook", "--settings", path, "--remove"]);
    assert!(off.status.success());
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(!text.contains("kudo-shim wait-message"), "{text}");
    assert!(text.contains("other-hook"), "{text}");
    assert!(text.contains("Bash(ls:*)"), "{text}");
}

/// Invalid JSON is refused, and the file is left exactly as it was.
#[test]
fn puppet_hook_refuses_invalid_json() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(&settings, "{ not json").unwrap();
    let out = shim(
        &store,
        &["puppet", "hook", "--settings", settings.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{ not json");
}

/// A missing settings file is created, nested directory and all.
#[test]
fn puppet_hook_creates_a_missing_file() {
    let store = store();
    let settings = store.join("nested/settings.local.json");
    let out = shim(
        &store,
        &[
            "puppet",
            "hook",
            "--settings",
            settings.to_str().unwrap(),
            "--session",
            "s1",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(
        text.contains("kudo-shim wait-message --session s1"),
        "{text}"
    );
}

/// A session id that could change the hook's shell command is refused, not
/// quoted.
#[test]
fn puppet_hook_refuses_an_unsafe_session() {
    let store = store();
    let settings = store.join("settings.local.json");
    for bad in ["x; touch /tmp/pwn", "$(id)", "a b", "a\nb"] {
        let out = shim(
            &store,
            &[
                "puppet",
                "hook",
                "--settings",
                settings.to_str().unwrap(),
                "--session",
                bad,
            ],
        );
        assert_eq!(out.status.code(), Some(2), "{bad:?}: {out:?}");
        assert!(!settings.exists(), "{bad:?} wrote a settings file");
    }
}

/// Without an explicit session the hook is bare, so each Stop resolves its own
/// session (and the store from the mapping) instead of pinning one.
#[test]
fn puppet_hook_defaults_to_a_bare_command() {
    let store = store();
    let settings = store.join("settings.local.json");
    let out = shim(
        &store,
        &["puppet", "hook", "--settings", settings.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(
        text.contains("\"command\": \"kudo-shim wait-message\""),
        "{text}"
    );
    assert!(!text.contains("--session"), "{text}");
}

/// A user hook that only mentions the waiter is a different hook: it is kept,
/// and `--remove` does not take it.
#[test]
fn puppet_hook_leaves_lookalikes_alone() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(
        &settings,
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo kudo-shim wait-message"}]}]}}"#,
    )
    .unwrap();
    let path = settings.to_str().unwrap();

    let out = shim(&store, &["puppet", "hook", "--settings", path]);
    assert!(out.status.success());
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(text.contains("echo kudo-shim wait-message"), "{text}");
    assert!(
        text.contains("\"command\": \"kudo-shim wait-message\""),
        "the real hook was added: {text}"
    );

    let off = shim(&store, &["puppet", "hook", "--settings", path, "--remove"]);
    assert!(off.status.success());
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(text.contains("echo kudo-shim wait-message"), "{text}");
    assert!(
        !text.contains("\"command\": \"kudo-shim wait-message\""),
        "the real hook is gone: {text}"
    );
}

/// Valid JSON that is not an object is refused, not replaced.
#[test]
fn puppet_hook_refuses_a_non_object_root() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(&settings, "[]").unwrap();
    let out = shim(
        &store,
        &["puppet", "hook", "--settings", settings.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), "[]");
}

/// A touched (empty) settings file is empty settings, not invalid JSON.
#[test]
fn puppet_hook_treats_an_empty_file_as_empty_settings() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(&settings, "").unwrap();
    let out = shim(
        &store,
        &["puppet", "hook", "--settings", settings.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        std::fs::read_to_string(&settings)
            .unwrap()
            .contains("kudo-shim wait-message")
    );
}

/// A flag with no value is refused rather than silently falling back.
#[test]
fn puppet_hook_refuses_a_flag_without_a_value() {
    let store = store();
    let out = shim(&store, &["puppet", "hook", "--settings"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

/// `puppet hook` also installs UserPromptSubmit and Notification status hooks,
/// updates them on session change, and removes all three.
#[test]
fn puppet_hook_manages_status_hooks_alongside_wake() {
    let store = store();
    let settings = store.join("settings.local.json");
    std::fs::write(
        &settings,
        r#"{"hooks":{"Notification":[{"hooks":[{"type":"command","command":"other-notify"}]}]}}"#,
    )
    .unwrap();
    let path = settings.to_str().unwrap();
    assert!(
        shim(
            &store,
            &["puppet", "hook", "--settings", path, "--session", "s1"]
        )
        .status
        .success()
    );
    let text = std::fs::read_to_string(&settings).unwrap();
    assert_eq!(
        text.matches("kudo-shim puppet notify user-prompt-submit")
            .count(),
        1,
        "{text}"
    );
    assert_eq!(
        text.matches("kudo-shim puppet notify notification").count(),
        1,
        "{text}"
    );
    assert!(text.contains("other-notify"), "{text}");

    assert!(
        shim(
            &store,
            &["puppet", "hook", "--settings", path, "--session", "s2"]
        )
        .status
        .success()
    );
    let text = std::fs::read_to_string(&settings).unwrap();
    assert_eq!(text.matches("kudo-shim puppet notify").count(), 2, "{text}");
    assert!(text.contains("--session s2"), "{text}");
    assert!(!text.contains("--session s1"), "{text}");

    assert!(
        shim(&store, &["puppet", "hook", "--settings", path, "--remove"])
            .status
            .success()
    );
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(!text.contains("kudo-shim"), "{text}");
    assert!(text.contains("other-notify"), "{text}");
}

fn shim_stdin(store: &Path, args: &[&str], stdin_json: &str) -> Output {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(args)
        .env("KUDO_CONTEXT_STORE", store)
        .env_remove("KUDO_SESSION_ID")
        .env_remove("KUDO_HUB_ADDR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin_json.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

/// Without target+controller state, notify is inert and never dials a hub.
#[test]
fn puppet_notify_is_inert_without_target_controller() {
    let store = store();
    let out = shim_stdin(
        &store,
        &["puppet", "notify", "notification", "--session", "off"],
        r#"{"message":"hi"}"#,
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");

    enable(&store, "drv", "drive", Some("123456"));
    shim(
        &store,
        &["puppet", "state", "--session", "drv", "--target", "t1"],
    );
    let out = shim_stdin(
        &store,
        &["puppet", "notify", "user-prompt-submit", "--session", "drv"],
        r#"{"prompt":"PUPPET 123456 #1: go"}"#,
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

/// Started fires only for matching PUPPET prompts; waiting dedupes per
/// (seq, message) and collapses whitespace to one line.
#[tokio::test(flavor = "multi_thread")]
async fn puppet_notify_sends_started_and_deduped_waiting_over_hub() {
    let listener = hub::HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    let _server = tokio::spawn(listener.serve(hub::ServedHub::new().with_auth_token("secret")));
    let driver = kudo_shim::HubClient::dial_session_with_token(
        &addr,
        "secret",
        SessionInfo {
            id: "driver".into(),
            node: "n".into(),
            harness: "test".into(),
            workspace: "/w".into(),
            context: None,
        },
    )
    .await
    .unwrap();

    let store = store();
    let env_file = store.join("hub.env");
    std::fs::write(
        &env_file,
        format!("KUDO_HUB_ADDR={addr}\nHUB_AUTH_TOKEN=secret\n"),
    )
    .unwrap();
    enable(&store, "tgt", "target", Some("123456"));
    shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "tgt",
            "--controller",
            "driver",
        ],
    );
    // Simulate the by-CLI record's hub hints via the target's own env file:
    // write the hints where resolve_with_parent reads them for --session.
    let hints_info = SessionInfo {
        id: "tgt".into(),
        node: "yolo".into(),
        harness: "claude".into(),
        workspace: "/w".into(),
        context: None,
    };
    kudo_shim::puppet::save_hub_hint(
        &parent(&store),
        "tgt",
        &addr,
        Some(&env_file),
        Some(&hints_info),
    )
    .unwrap();

    let notify = |event: &str, json: &str| {
        let out = shim_stdin(
            &store,
            &["puppet", "notify", event, "--session", "tgt"],
            json,
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    notify("user-prompt-submit", r#"{"prompt":"local question"}"#);
    notify(
        "user-prompt-submit",
        r#"{"prompt":"PUPPET 000000 #1: wrong code"}"#,
    );
    notify(
        "user-prompt-submit",
        r#"{"prompt":"PUPPET 123456 #3: build it"}"#,
    );
    notify(
        "notification",
        r#"{"message":"Permission\n  needed\t to run Bash"}"#,
    );
    notify(
        "notification",
        r#"{"message":"Permission needed to run Bash"}"#,
    );
    notify(
        "notification",
        &format!(r#"{{"message":"{}"}}"#, "x".repeat(300)),
    );
    // Alternating back to an already-sent message at the same seq is deduped.
    notify(
        "notification",
        r#"{"message":"Permission needed to run Bash"}"#,
    );
    notify(
        "notification",
        &format!(r#"{{"message":"{}"}}"#, "x".repeat(300)),
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    let messages = driver.take_session_messages().unwrap();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[0].body, "PUPPET STATUS #3: started");
    let status = shim(&store, &["puppet", "status", "--session", "tgt"]);
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(
        status.contains("seq=0\n"),
        "started must not advance seq: {status}"
    );
    assert!(status.contains("started_seq=3\n"), "{status}");
    assert_eq!(
        messages[1].body,
        "PUPPET STATUS #3: waiting — Permission needed to run Bash"
    );
    assert!(messages[2].body.starts_with("PUPPET STATUS #3: waiting — "));
    assert_eq!(
        messages[2].body.chars().count(),
        "PUPPET STATUS #3: waiting — ".chars().count() + 200
    );
}

#[test]
fn notify_started_matches_only_a_leading_puppet_prompt() {
    use kudo_shim::puppet::{NotifyStatus, Role, State, classify_notify};
    let state = State {
        role: Some(Role::Target),
        code: Some("123456".into()),
        controller: Some("driver".into()),
        seq: 1,
        ..State::default()
    };
    for good in [
        "  PUPPET 123456 #4: go",
        "<task-notification>Stop hook blocking error from command \"Stop\": Message drive-1 from hub::driver on node hub::office-personal:\n\nPUPPET 123456 #4: go</task-notification>",
    ] {
        assert_eq!(
            classify_notify(
                &state,
                "user-prompt-submit",
                &serde_json::json!({"prompt": good})
            ),
            Some(NotifyStatus::Started { seq: 4 }),
            "missed {good:?}"
        );
    }
    for bad in [
        "quoted:\nPUPPET 123456 #9: pasted from a log",
        "PUPPET 123456 #0: zero",
        "PUPPET 123456 #x: not a number",
    ] {
        assert_eq!(
            classify_notify(
                &state,
                "user-prompt-submit",
                &serde_json::json!({"prompt": bad})
            ),
            None,
            "accepted {bad:?}"
        );
    }
    // A started prompt in flight reports its number without touching seq.
    let in_flight = State {
        seq: 2,
        started_seq: 4,
        ..state.clone()
    };
    assert_eq!(
        classify_notify(
            &in_flight,
            "notification",
            &serde_json::json!({"message": "wait"})
        ),
        Some(NotifyStatus::Waiting {
            seq: 4,
            message: "wait".into()
        })
    );
}

#[test]
fn concurrent_puppet_saves_use_unique_temp_files() {
    let parent = parent(&store());
    let state = kudo_shim::puppet::State {
        role: Some(kudo_shim::puppet::Role::Target),
        code: Some("123456".into()),
        ..kudo_shim::puppet::State::default()
    };
    let handles: Vec<_> = (0..16)
        .map(|i| {
            let parent = parent.clone();
            let mut state = state.clone();
            std::thread::spawn(move || {
                state.seq = i;
                kudo_shim::puppet::save(&parent, "shared", &state)
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap().unwrap();
    }
    assert!(kudo_shim::puppet::load(&parent, "shared").is_some());
}

/// An orchestrating controller tracks several targets' codes and prompt
/// sequences without overwriting one another, and mirrors the most recently
/// recorded target to the legacy top-level fields.
// implements: ed27586339a56999472940bf08ae8e202b6bcdee1f1af9eeb2ad9e3db72abb9c
#[test]
fn controller_tracks_multiple_targets_independently() {
    let store = store();
    enable(&store, "ctrl", "drive", None);
    let state = |args: &[&str]| {
        let out = shim(&store, args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let status = || {
        let out = shim(&store, &["puppet", "status", "--session", "ctrl"]);
        String::from_utf8(out.stdout).unwrap()
    };

    state(&[
        "puppet",
        "state",
        "--session",
        "ctrl",
        "--target",
        "t1",
        "--code",
        "111111",
        "--seq",
        "0",
    ]);
    state(&[
        "puppet",
        "state",
        "--session",
        "ctrl",
        "--target",
        "t2",
        "--code",
        "222222",
        "--seq",
        "3",
    ]);
    let text = status();
    assert!(text.contains("target=t2\n"), "{text}");
    assert!(text.contains("code=222222\n"), "{text}");
    assert!(text.contains("seq=3\n"), "{text}");
    assert!(text.contains("peer=t1 code=111111 seq=0\n"), "{text}");
    assert!(text.contains("peer=t2 code=222222 seq=3\n"), "{text}");

    // Updating t1's sequence without a code keeps t1's own code.
    state(&[
        "puppet",
        "state",
        "--session",
        "ctrl",
        "--target",
        "t1",
        "--seq",
        "2",
    ]);
    let text = status();
    assert!(text.contains("target=t1\n"), "{text}");
    assert!(text.contains("code=111111\n"), "{text}");
    assert!(text.contains("peer=t1 code=111111 seq=2\n"), "{text}");
    assert!(text.contains("peer=t2 code=222222 seq=3\n"), "{text}");

    // A new code for a known target without an explicit seq resets its seq.
    state(&[
        "puppet",
        "state",
        "--session",
        "ctrl",
        "--target",
        "t2",
        "--code",
        "333333",
    ]);
    let text = status();
    assert!(text.contains("peer=t2 code=333333 seq=0\n"), "{text}");
    assert!(text.contains("peer=t1 code=111111 seq=2\n"), "{text}");
}

/// A single-target state written before multi-target tracking still has its
/// top-level code preserved when its sequence is next updated, and can be
/// released by its default target.
#[test]
fn legacy_single_target_state_upgrades_and_releases() {
    let store = store();
    enable(&store, "ctrl", "drive", Some("123456"));
    shim(
        &store,
        &["puppet", "state", "--session", "ctrl", "--target", "t1"],
    );
    let legacy = parent(&store).join("puppet/ctrl.state");
    let text = std::fs::read_to_string(&legacy).unwrap();
    let stripped: String = text
        .lines()
        .filter(|line| !line.starts_with("peer="))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&legacy, stripped).unwrap();

    shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "ctrl",
            "--target",
            "t1",
            "--seq",
            "5",
        ],
    );
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("peer=t1 code=123456 seq=5\n"), "{text}");

    let out = shim(&store, &["puppet", "release", "--session", "ctrl"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("puppet off")
    );
}

/// Releasing the currently mirrored target re-mirrors the last remaining one;
/// an unknown target or a target-role session cannot be released.
#[test]
fn release_re_mirrors_remaining_target_and_rejects_bad_requests() {
    let store = store();
    enable(&store, "ctrl", "drive", None);
    for (target, code, seq) in [("t1", "111111", "2"), ("t2", "222222", "4")] {
        assert!(
            shim(
                &store,
                &[
                    "puppet",
                    "state",
                    "--session",
                    "ctrl",
                    "--target",
                    target,
                    "--code",
                    code,
                    "--seq",
                    seq,
                ],
            )
            .status
            .success()
        );
    }

    let out = shim(
        &store,
        &["puppet", "release", "--session", "ctrl", "--target", "t2"],
    );
    assert!(out.status.success());
    let text =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "ctrl"]).stdout).unwrap();
    assert!(text.contains("target=t1\n"), "{text}");
    assert!(text.contains("code=111111\n"), "{text}");
    assert!(text.contains("seq=2\n"), "{text}");
    assert!(text.contains("peer=t1 code=111111 seq=2\n"), "{text}");

    let before = std::fs::read_to_string(parent(&store).join("puppet/ctrl.state")).unwrap();
    let unknown = shim(
        &store,
        &["puppet", "release", "--session", "ctrl", "--target", "nope"],
    );
    assert_eq!(unknown.status.code(), Some(1), "{unknown:?}");
    assert_eq!(
        std::fs::read_to_string(parent(&store).join("puppet/ctrl.state")).unwrap(),
        before,
        "unknown release must not touch state"
    );

    enable(&store, "tgt", "target", Some("123456"));
    assert!(
        shim(
            &store,
            &["puppet", "state", "--session", "tgt", "--target", "other"]
        )
        .status
        .success()
    );
    let text =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "tgt"]).stdout).unwrap();
    assert!(
        !text.contains("peer="),
        "a target-role session holds no peers: {text}"
    );
    let out = shim(&store, &["puppet", "release", "--session", "tgt"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

/// Empty target ids and malformed codes are refused; tabs cannot split a
/// `peer=` record into extra fields.
#[test]
fn peer_state_validates_ids_and_codes() {
    let store = store();
    enable(&store, "ctrl", "drive", None);
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "ctrl",
            "--target",
            "",
            "--code",
            "123456",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "ctrl",
            "--target",
            "t1",
            "--code",
            "abc",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");

    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "ctrl",
            "--target",
            "a\tb",
            "--code",
            "123456",
        ],
    );
    assert!(out.status.success());
    let text =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "ctrl"]).stdout).unwrap();
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("peer="))
            .count(),
        1,
        "{text}"
    );
}

/// Releasing one of several targets keeps the controller awake; releasing the
/// last target disables puppet mode and lets a running waiter exit on its own.
// implements: ed27586339a56999472940bf08ae8e202b6bcdee1f1af9eeb2ad9e3db72abb9c
#[test]
fn release_drops_one_target_and_disables_on_the_last() {
    let store = store();
    enable(&store, "ctrl", "drive", None);
    for (target, code) in [("t1", "111111"), ("t2", "222222")] {
        assert!(
            shim(
                &store,
                &[
                    "puppet",
                    "state",
                    "--session",
                    "ctrl",
                    "--target",
                    target,
                    "--code",
                    code,
                ],
            )
            .status
            .success()
        );
    }

    let out = shim(
        &store,
        &["puppet", "release", "--session", "ctrl", "--target", "t1"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("role=drive\n"), "{text}");
    assert!(!text.contains("peer=t1 "), "{text}");
    assert!(text.contains("peer=t2 code=222222 seq=0\n"), "{text}");
    assert!(text.contains("target=t2\n"), "{text}");
    assert!(text.contains("code=222222\n"), "{text}");

    let child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["wait-message", "--session", "ctrl", "--window", "30"])
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let out = shim(
        &store,
        &["puppet", "release", "--session", "ctrl", "--target", "t2"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("puppet off")
    );
    let (exit, stderr) = finish(child, Duration::from_secs(10));
    assert!(
        exit.success(),
        "waiter should exit 0 when disabled: {stderr}"
    );
}

/// Releasing with nothing recorded is an error, not a silent disable.
#[test]
fn release_without_a_recorded_target_fails() {
    let store = store();
    let out = shim(&store, &["puppet", "release", "--session", "off"]);
    assert!(!out.status.success(), "{out:?}");

    enable(&store, "ctrl", "drive", None);
    let out = shim(&store, &["puppet", "release", "--session", "ctrl"]);
    assert!(!out.status.success(), "{out:?}");
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    assert!(
        String::from_utf8(status.stdout)
            .unwrap()
            .contains("role=drive")
    );
}

/// A target id or code with a newline cannot inject state lines or peers.
#[test]
fn peer_values_cannot_add_lines() {
    let store = store();
    enable(&store, "ctrl", "drive", None);
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "ctrl",
            "--target",
            "evil\nrole=target",
            "--code",
            "123456",
        ],
    );
    assert!(out.status.success());
    let status = shim(&store, &["puppet", "status", "--session", "ctrl"]);
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.lines().all(|line| line != "role=target"), "{text}");
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("peer="))
            .count(),
        1,
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn puppet_notify_budget_bounds_dial_and_send_together() {
    // A TCP listener that accepts but never answers the Vox handshake.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let _accept = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    let store = store();
    let env_file = store.join("hub.env");
    std::fs::write(&env_file, format!("KUDO_HUB_ADDR={addr}\n")).unwrap();
    enable(&store, "slow", "target", Some("123456"));
    shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "slow",
            "--controller",
            "driver",
        ],
    );
    kudo_shim::puppet::save_hub_hint(&parent(&store), "slow", &addr, Some(&env_file), None)
        .unwrap();

    let started = std::time::Instant::now();
    // Put a prompt in flight so `notification` attempts the hub send.
    let mut st = kudo_shim::puppet::load(&parent(&store), "slow").unwrap();
    st.started_seq = 1;
    kudo_shim::puppet::save(&parent(&store), "slow", &st).unwrap();
    let out = shim_stdin(
        &store,
        &["puppet", "notify", "notification", "--session", "slow"],
        r#"{"message":"stuck"}"#,
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn wait_message_help_prints_usage_without_blocking() {
    let store = store();
    enable(&store, "help-sess", "target", Some("123456"));

    let started = Instant::now();
    let out = shim(&store, &["wait-message", "--session", "help-sess", "--help"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait-message --help blocked for {:?}",
        started.elapsed()
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("usage: kudo-shim wait-message"),
        "expected usage on stdout, got: {stdout:?}"
    );
}

#[test]
fn puppet_state_records_and_preserves_spawned_job_and_node_per_peer() {
    let store = store();
    enable(&store, "driver", "drive", None);

    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "driver",
            "--target",
            "edger::t1",
            "--code",
            "111111",
            "--seq",
            "0",
            "--job",
            "1797-1-1",
            "--node",
            "yolo",
        ],
    );
    assert!(out.status.success(), "{out:?}");

    // Advancing seq without --job/--node preserves them; a second unspawned peer has neither.
    assert!(
        shim(
            &store,
            &[
                "puppet",
                "state",
                "--session",
                "driver",
                "--target",
                "edger::t1",
                "--seq",
                "1",
            ],
        )
        .status
        .success()
    );
    assert!(
        shim(
            &store,
            &[
                "puppet",
                "state",
                "--session",
                "driver",
                "--target",
                "edger::t2",
                "--code",
                "222222",
                "--seq",
                "0",
            ],
        )
        .status
        .success()
    );

    let status = shim(&store, &["puppet", "status", "--session", "driver"]);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(
        text.contains("peer=edger::t1 code=111111 seq=1 job=1797-1-1 node=yolo"),
        "expected job and node on spawned peer: {text}"
    );
    assert!(
        text.contains("peer=edger::t2 code=222222 seq=0\n"),
        "unspawned peer must keep original format: {text}"
    );

    // Releasing t1 drops its job/node and leaves t2 intact.
    assert!(
        shim(
            &store,
            &[
                "puppet",
                "release",
                "--session",
                "driver",
                "--target",
                "edger::t1",
            ],
        )
        .status
        .success()
    );
    let status = shim(&store, &["puppet", "status", "--session", "driver"]);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(!text.contains("edger::t1"), "{text}");
    assert!(text.contains("peer=edger::t2 code=222222 seq=0"), "{text}");
}

#[test]
fn notify_suppresses_idle_waiting_after_reply_is_recorded() {
    use kudo_shim::puppet::{NotifyStatus, Role, State, classify_notify};

    // Prompt #3 in flight (started_seq=3 > seq=2): real waiting prompt is sent.
    let in_flight = State {
        role: Some(Role::Target),
        code: Some("123456".into()),
        controller: Some("driver".into()),
        seq: 2,
        started_seq: 3,
        ..State::default()
    };
    assert_eq!(
        classify_notify(
            &in_flight,
            "notification",
            &serde_json::json!({"message": "Claude needs your permission"})
        ),
        Some(NotifyStatus::Waiting {
            seq: 3,
            message: "Claude needs your permission".into(),
        })
    );

    // Reply for #3 already recorded (seq=3 >= started_seq=3): idle notification is suppressed.
    let idle = State {
        seq: 3,
        started_seq: 3,
        ..in_flight
    };
    assert_eq!(
        classify_notify(
            &idle,
            "notification",
            &serde_json::json!({"message": "Claude is waiting for your input"})
        ),
        None
    );
}

#[test]
fn puppet_state_renames_zellij_session_only_when_env_present_and_ignores_errors() {
    use std::os::unix::fs::PermissionsExt as _;

    let store = store();
    let bin_dir = store.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let log_file = store.join("zellij.log");
    let fake_zellij = bin_dir.join("zellij");
    std::fs::write(
        &fake_zellij,
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexit ${{FAKE_ZELLIJ_EXIT:-0}}\n",
            log_file.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake_zellij).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_zellij, perms).unwrap();

    let session = "edger::f9ffe14ea69538d4";
    enable(&store, session, "target", Some("123456"));

    // Without ZELLIJ env: fake zellij must NOT be called.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::5da9edfc-fc26",
            "--seq",
            "0",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("PATH", &bin_dir)
        .env_remove("ZELLIJ")
        .env_remove("ZELLIJ_SESSION_NAME")
        .env_remove("KUDO_PUPPET_LABEL")
        .env_remove("KUDO_PUPPET_DIR")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        !log_file.exists(),
        "zellij must not be called when ZELLIJ env is absent"
    );

    // With ZELLIJ + puppet.* + KUDO_PUPPET_LABEL/DIR + KUDO_PUPPET_NAME_FILE:
    // renames session and atomically writes the new name to the name file.
    let name_file = store.join("zellij-session-name");
    std::fs::write(&name_file, "puppet.claude-deepseek.kudo.ab12").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::5da9edfc-fc26",
            "--seq",
            "0",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("PATH", &bin_dir)
        .env("ZELLIJ", "0")
        .env("ZELLIJ_SESSION_NAME", "puppet.claude-deepseek.kudo.ab12")
        .env("KUDO_PUPPET_LABEL", "claude-deepseek")
        .env("KUDO_PUPPET_DIR", "kudo")
        .env("KUDO_PUPPET_NAME_FILE", &name_file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(&name_file).unwrap(),
        "puppet.5da9edfc.f9ffe14e.claude-deepseek.kudo"
    );

    // Re-pair with a new controller while zellij fails: still exits 0, logs to
    // stderr, and leaves KUDO_PUPPET_NAME_FILE untouched.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::11223344-9999",
            "--seq",
            "0",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("PATH", &bin_dir)
        .env("ZELLIJ", "0")
        .env("ZELLIJ_SESSION_NAME", "puppet.claude-deepseek.kudo.ab12")
        .env("KUDO_PUPPET_LABEL", "claude-deepseek")
        .env("KUDO_PUPPET_DIR", "kudo")
        .env("KUDO_PUPPET_NAME_FILE", &name_file)
        .env("FAKE_ZELLIJ_EXIT", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "zellij failure must not fail state: {out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("zellij rename-session"),
        "expected stderr warning on zellij failure"
    );
    assert_eq!(
        std::fs::read_to_string(&name_file).unwrap(),
        "puppet.5da9edfc.f9ffe14e.claude-deepseek.kudo",
        "failed rename must leave KUDO_PUPPET_NAME_FILE untouched"
    );

    let logged = std::fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(
        lines,
        vec![
            "action rename-session puppet.5da9edfc.f9ffe14e.claude-deepseek.kudo",
            "action rename-session puppet.11223344.f9ffe14e.claude-deepseek.kudo",
        ]
    );
}

#[test]
fn puppet_state_writes_controller_file_atomically_on_hello_and_takeover() {
    let store = store();
    let session = "target-ctrl-file";
    let ctrl_file = store.join("controller-id");
    std::fs::write(&ctrl_file, "").unwrap();

    // Enable puppet target mode.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["puppet", "enable", "--role", "target", "--session", session])
        .env("KUDO_CONTEXT_STORE", &store)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    // First HELLO writes controller id atomically.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::ctrl-first",
            "--seq",
            "0",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_PUPPET_CONTROLLER_FILE", &ctrl_file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(&ctrl_file).unwrap(),
        "hub::ctrl-first"
    );

    // Takeover overwrites controller file atomically and leaves no temp files behind.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::ctrl-second",
            "--seq",
            "0",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_PUPPET_CONTROLLER_FILE", &ctrl_file)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(&ctrl_file).unwrap(),
        "hub::ctrl-second"
    );
    let stray_temps: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(stray_temps.is_empty(), "leftover tmp files: {stray_temps:?}");
}
