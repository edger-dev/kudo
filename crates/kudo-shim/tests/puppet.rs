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
