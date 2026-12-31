//! Puppet mode v1: the state store, the waiter, and the CLI around them.
//!
//! implements: 062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008@062802fa0a2ea29e7ca17e7c89b031efa7973774e52803c1f42d746a001ec008

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use hub_protocol::{SessionInfo, SessionMessage};
use kudo_agent::SessionMailbox;

fn store() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kudo-puppet-{}",
        kudo_agent::new_lease_id().unwrap()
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

/// Launcher enter performs setup once and publishes a per-job ready record.
/// implements: 535549be98266c055385281f0aff1911fcc3da7131229923650f348ca2325be5
#[test]
fn puppet_enter_sets_up_drains_and_publishes_readiness_atomically() {
    let store = store();
    let mailbox = SessionMailbox::new(&parent(&store), "target");
    mailbox
        .deliver(&message("old", "driver", "old mail"))
        .unwrap();
    let controller = store.join("controller");
    std::fs::write(&controller, "").unwrap();

    let run = || {
        Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
            .args([
                "puppet",
                "enter",
                "--session",
                "target",
                "--harness",
                "claude",
                "--code",
                "123456",
            ])
            .current_dir(&store)
            .env("KUDO_CONTEXT_STORE", &store)
            .env("KUDO_PUPPET_CONTROLLER_FILE", &controller)
            .env("KUDO_PUPPET_CONFIG", "launcher-v1")
            .env_remove("KUDO_SESSION_ID")
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "puppet on. id: target  code: 123456\n"
    );
    assert!(!mailbox.has_messages().unwrap());
    let ready: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(controller.with_extension("ready.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(ready["session"], "target");
    assert_eq!(ready["code"], "123456");
    assert_eq!(ready["config"], "launcher-v1");
    assert!(!ready["shim"].as_str().unwrap().is_empty());
    assert!(store.join(".claude/settings.local.json").is_file());

    mailbox
        .deliver(&message(
            "hello",
            "driver",
            "PUPPET HELLO 123456 FROM driver",
        ))
        .unwrap();
    let again = run();
    assert!(again.status.success(), "{again:?}");
    assert!(mailbox.has_messages().unwrap(), "re-entry drained HELLO");
    let after: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(controller.with_extension("ready.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(after, ready);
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

/// A stale pairing marker does not disable the ordinary waiter forever.
#[tokio::test]
async fn stale_pairing_marker_does_not_suppress_waiter() {
    let store = store();
    enable(&store, "s1", "drive", None);
    let parent = parent(&store);
    let guard = kudo_shim::puppet::pair_mailbox(&parent, "s1").unwrap();
    assert!(kudo_shim::puppet::pair_mailbox(&parent, "s1").is_err());
    drop(guard);
    std::fs::write(parent.join("puppet/s1.pairing"), "stale").unwrap();
    assert_eq!(
        kudo_shim::puppet::wait(&parent, "s1", Some(Duration::from_millis(1)))
            .await
            .unwrap(),
        kudo_shim::puppet::Wait::TimedOut
    );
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
    assert_eq!(
        text.matches("kudo-shim puppet notify post-tool-use")
            .count(),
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
    assert_eq!(text.matches("kudo-shim puppet notify").count(), 3, "{text}");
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
    assert!(messages.iter().all(|message| message.from.id == "tgt"));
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

/// A CLI send made for a target keeps that target's authenticated identity.
/// implements: 807bd4db135f1dc426af8d8bb4847e371411820155fcacfd4ddbd0d79a294d0f
#[tokio::test(flavor = "multi_thread")]
async fn puppet_send_reuses_the_recorded_target_identity() {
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
    let target = SessionInfo {
        id: "target-id".into(),
        node: "yolo".into(),
        harness: "claude".into(),
        workspace: "/w".into(),
        context: None,
    };
    kudo_shim::puppet::save_hub_hint(
        &parent(&store),
        "target-id",
        &addr,
        Some(&env_file),
        Some(&target),
    )
    .unwrap();

    let out = shim(
        &store,
        &[
            "puppet",
            "send",
            "--session",
            "target-id",
            "--target",
            "driver",
            "--id",
            "reply-1",
            "--body",
            "PUPPET OK",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let messages = driver.take_session_messages().unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].from.id, "target-id");
    assert_eq!(messages[0].id, "reply-1");
    assert_eq!(messages[0].body, "PUPPET OK");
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
    let out = shim(
        &store,
        &["wait-message", "--session", "help-sess", "--help"],
    );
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

    // A stale wrapper environment must not repeat a rename already recorded in
    // the durable name file.
    // implements: 78596d9e4dec7d76906140f5a45ffd022835690833c4b2453b78a7a561f8f208@78596d9e4dec7d76906140f5a45ffd022835690833c4b2453b78a7a561f8f208
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::5da9edfc-fc26",
            "--seq",
            "1",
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
    assert!(
        out.status.success(),
        "zellij failure must not fail state: {out:?}"
    );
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

// implements: cf29a23e5ca2cb0b35adb84a7ff9b03e74e920cf0d3d983c504b92f754fff219@cf29a23e5ca2cb0b35adb84a7ff9b03e74e920cf0d3d983c504b92f754fff219
#[test]
fn puppet_state_times_out_hanging_zellij_and_still_records_state() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixStream;

    let store = store();
    let bin_dir = store.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let log_file = store.join("zellij.log");
    let fake_zellij = bin_dir.join("zellij");
    std::fs::write(
        &fake_zellij,
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nIFS= read -r _\n",
            log_file.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake_zellij).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_zellij, perms).unwrap();

    let session = "target-zellij-timeout";
    enable(&store, session, "target", Some("123456"));
    let name_file = store.join("zellij-session-name");
    std::fs::write(&name_file, "puppet.claude-deepseek.kudo.ab12").unwrap();

    let (stdin, hang_release) = UnixStream::pair().unwrap();
    let started = Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::5da9edfc-fc26",
            "--seq",
            "7",
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("PATH", &bin_dir)
        .env("ZELLIJ", "0")
        .env("ZELLIJ_SESSION_NAME", "puppet.claude-deepseek.kudo.ab12")
        .env("KUDO_PUPPET_LABEL", "claude-deepseek")
        .env("KUDO_PUPPET_DIR", "kudo")
        .env("KUDO_PUPPET_NAME_FILE", &name_file)
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(stdin)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (status, stderr) = finish(child, Duration::from_secs(10));
    drop(hang_release);
    let elapsed = started.elapsed();

    assert!(status.success(), "status={status} stderr={stderr}");
    assert!(
        elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(15),
        "rename should time out after about five seconds, took {elapsed:?}"
    );
    assert!(
        stderr.contains("zellij rename-session timed out"),
        "expected timeout warning: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&name_file).unwrap(),
        "puppet.claude-deepseek.kudo.ab12",
        "timed-out rename must leave KUDO_PUPPET_NAME_FILE untouched"
    );
    let state = kudo_shim::puppet::load(&parent(&store), session).unwrap();
    assert_eq!(state.controller.as_deref(), Some("hub::5da9edfc-fc26"));
    assert_eq!(state.seq, 7);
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
    assert!(
        stray_temps.is_empty(),
        "leftover tmp files: {stray_temps:?}"
    );
}

#[test]
fn puppet_notify_post_tool_use_tracks_progress_and_hashes_diff_only_on_mutating_tools() {
    let store = store();
    let repo = store.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "t@t"]);
    run_git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);

    let session = "target-progress-1";
    let out = shim(
        &store,
        &[
            "puppet",
            "enable",
            "--role",
            "target",
            "--code",
            "123456",
            "--session",
            session,
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "ctrl-1",
            "--seq",
            "0",
        ],
    );
    assert!(out.status.success(), "{out:?}");

    let post_tool = |tool_name: &str, tool_input: serde_json::Value| {
        let payload = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": tool_name,
            "tool_input": tool_input,
            "cwd": repo.display().to_string(),
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
            .args(["puppet", "notify", "post-tool-use", "--session", session])
            .env("KUDO_CONTEXT_STORE", &store)
            .env_remove("KUDO_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };

    // No prompt in flight (started_seq == seq == 0): post-tool-use is inert.
    post_tool("Read", serde_json::json!({"file_path": "a.txt"}));
    assert!(
        kudo_shim::puppet::load_progress(&parent(&store), session).is_none(),
        "must not write progress when idle"
    );

    // Simulate prompt #1 arriving via UserPromptSubmit (started_seq -> 1).
    let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "notify",
            "user-prompt-submit",
            "--session",
            session,
        ])
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .env_remove("KUDO_HUB_ADDR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        let body = serde_json::json!({"prompt": "PUPPET 123456 #1: do work"}).to_string();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let rec0 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec0.seq, 1);
    assert!(rec0.in_flight);
    assert!(rec0.diff_hash.is_none());

    // Read tool: records call, does NOT compute git diff hash.
    post_tool("Read", serde_json::json!({"file_path": "a.txt"}));
    let rec1 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec1.last_tool.as_deref(), Some("Read"));
    assert_eq!(rec1.last_target.as_deref(), Some("a.txt"));
    assert!(rec1.diff_hash.is_none(), "Read must not hash git diff");
    assert_eq!(rec1.calls.len(), 1);

    // Mutate file and fire Edit (mutating tool): computes git diff hash.
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    post_tool("Edit", serde_json::json!({"file_path": "a.txt"}));
    let rec2 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec2.last_tool.as_deref(), Some("Edit"));
    assert!(rec2.diff_hash.is_some(), "Edit must compute git diff hash");
    let h1 = rec2.diff_hash.clone().unwrap();

    // Add untracked file and fire Bash: diff hash changes.
    std::fs::write(repo.join("untracked.txt"), "hi\n").unwrap();
    post_tool("Bash", serde_json::json!({"command": "cargo test"}));
    let rec3 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_ne!(rec3.diff_hash.as_deref(), Some(h1.as_str()));

    // Ring buffer caps at 20 calls.
    for i in 0..25 {
        post_tool("Read", serde_json::json!({"file_path": format!("f{i}.rs")}));
    }
    let rec_capped = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(
        rec_capped.calls.len(),
        kudo_agent::puppet_progress::PROGRESS_RING_CAP
    );

    // Completing prompt #1 via `puppet state --seq 1` marks progress idle.
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "ctrl-1",
            "--seq",
            "1",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let rec_idle = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert!(!rec_idle.in_flight);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn puppet_line_fetches_progress_caches_and_handles_errors_without_failing() {
    use hub_protocol::{Connector, ConnectorKind, LinkLabel, NodeId};
    use moco_job::{JobRegistry, NodePolicy, RuleSet};
    use std::sync::Arc;

    let store = store();
    let driver = "driver-line-1";
    let target = "target-line-1";

    // Start a real in-process hub + kudo-node PuppetsConnector pointing at `store`.
    let hub_state = hub::ServedHub::new();
    let listener = hub::HubListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().to_string();
    let hub_handle = tokio::spawn({
        let hub_state = hub_state.clone();
        async move {
            let _ = listener.serve(hub_state).await;
        }
    });

    let registry =
        Arc::new(JobRegistry::with_policy(NodePolicy::new(RuleSet::default(), "/")).unwrap());
    let mut connectors = node::Connectors::new();
    connectors.register(Box::new(
        kudo_node::puppets::PuppetsConnector::new(kudo_node::puppets::PUPPETS_CONNECTOR, registry)
            .with_puppet_state_dir(kudo_shim::puppet::state_dir(&parent(&store))),
    ));
    let connectors = Arc::new(connectors);
    let cfg = node::NodeConfig::new(
        NodeId("alpha".to_owned()),
        LinkLabel::stable(),
        Some(node::HubEndpoint(format!("tcp://{addr}"))),
        vec![Connector {
            id: kudo_node::puppets::PUPPETS_CONNECTOR.to_owned(),
            kind: ConnectorKind::Other("choice-recipes".to_owned()),
        }],
        "test".to_owned(),
    )
    .unwrap();
    let node_handle = tokio::spawn(async move {
        if let Ok(Some(link)) = node::tcp::dial(&cfg.hub).await {
            let _ = node::serve_and_register_with(link, &cfg, connectors).await;
        }
    });

    // Wait for node `alpha` to appear in topology.
    let probe = kudo_shim::HubClient::dial_consumer(&addr).await.unwrap();
    for _ in 0..40 {
        if probe
            .topology()
            .await
            .is_ok_and(|t| t.nodes.iter().any(|n| n.node.0 == "alpha"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Write a looping progress record for `target`.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let rec = kudo_agent::puppet_progress::ProgressRecord {
        version: kudo_agent::puppet_progress::PROGRESS_VERSION,
        session: target.to_owned(),
        seq: 4,
        in_flight: true,
        started_at: now.saturating_sub(12 * 60),
        last_tool_at: Some(now.saturating_sub(3 * 60)),
        last_tool: Some("Bash".into()),
        last_target: Some("cargo test".into()),
        diff_hash: Some("d1".into()),
        diff_changed_at: now.saturating_sub(12 * 60),
        calls: (0..4)
            .map(|i| kudo_agent::puppet_progress::CallSample {
                ts: now.saturating_sub((6 - i) * 60),
                fingerprint: "samefp".into(),
                diff_hash: Some("d1".into()),
            })
            .collect(),
    };
    let progress_file = kudo_shim::puppet::progress_path(&parent(&store), target);
    std::fs::create_dir_all(progress_file.parent().unwrap()).unwrap();
    std::fs::write(&progress_file, serde_json::to_string(&rec).unwrap()).unwrap();

    // Configure driver state with target on node `alpha`.
    let out = shim(
        &store,
        &["puppet", "enable", "--role", "drive", "--session", driver],
    );
    assert!(out.status.success(), "{out:?}");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            driver,
            "--target",
            target,
            "--code",
            "123456",
            "--node",
            "alpha",
        ],
    );
    assert!(out.status.success(), "{out:?}");

    // Query live -> renders compact line with `loop?`.
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["puppet", "line", "--session", driver])
        .env("HOME", &store)
        .env("XDG_CONFIG_HOME", &store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_HUB_ADDR", &addr)
        .env_remove("KUDO_SESSION_ID")
        .env_remove("HUB_AUTH_TOKEN")
        .env_remove("HUB_PRIVATE_KEY_FILE")
        .env_remove("CF_ACCESS_CLIENT_ID")
        .env_remove("CF_ACCESS_CLIENT_SECRET")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    assert!(
        line.contains("#4 12m") && line.contains("3m since tool") && line.contains("loop?"),
        "unexpected puppet line: {line:?}"
    );

    // Stop hub: cached call still returns the cached line cleanly.
    node_handle.abort();
    hub_handle.abort();
    let out_cached = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["puppet", "line", "--session", driver])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_HUB_ADDR", "127.0.0.1:1")
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap();
    assert!(out_cached.status.success());
    assert_eq!(String::from_utf8_lossy(&out_cached.stdout).trim(), line);

    // With --no-cache against unreachable hub: prints short marker and exits 0.
    let out_err = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["puppet", "line", "--session", driver, "--no-cache"])
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_HUB_ADDR", "127.0.0.1:1")
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap();
    assert!(out_err.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out_err.stdout).trim(),
        "puppets: ?"
    );
}

#[test]
fn wait_message_records_started_seq_and_progress_idempotently_for_authenticated_prompt() {
    let store = store();
    let session = "target-agy-wait";
    let out = shim(
        &store,
        &[
            "puppet",
            "enable",
            "--role",
            "target",
            "--code",
            "654321",
            "--session",
            session,
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::ctrl-agy",
            "--seq",
            "1",
        ],
    );
    assert!(out.status.success(), "{out:?}");

    let mailbox = SessionMailbox::new(&parent(&store), session);

    // Wrong sender does not advance started_seq or create .progress.
    mailbox
        .deliver(&message(
            "m-stranger",
            "hub::stranger",
            "PUPPET 654321 #2: spoofed",
        ))
        .unwrap();
    let out = shim(
        &store,
        &["wait-message", "--session", session, "--window", "2"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        kudo_shim::puppet::load(&parent(&store), session)
            .unwrap()
            .started_seq,
        0
    );
    assert!(kudo_shim::puppet::load_progress(&parent(&store), session).is_none());

    // Authenticated controller prompt #2 advances started_seq=2 and initializes .progress.
    mailbox
        .deliver(&message(
            "m-auth-2",
            "hub::ctrl-agy",
            "PUPPET 654321 #2: do work",
        ))
        .unwrap();
    let out = shim(
        &store,
        &["wait-message", "--session", session, "--window", "2"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        kudo_shim::puppet::load(&parent(&store), session)
            .unwrap()
            .started_seq,
        2
    );
    let rec = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec.seq, 2);
    assert!(rec.in_flight);
}

#[test]
fn puppet_notify_post_tool_use_handles_agy_camel_case_payload_and_prints_empty_json() {
    let store = store();
    let repo = store.join("agy-repo");
    let hooks_dir = store.join("hooks-dir");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&hooks_dir).unwrap();

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "t@t"]);
    run_git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);

    let session = "target-agy-hook";
    let out = shim(
        &store,
        &[
            "puppet",
            "enable",
            "--role",
            "target",
            "--code",
            "111222",
            "--session",
            session,
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            session,
            "--controller",
            "hub::ctrl-1",
            "--seq",
            "0",
        ],
    );
    assert!(out.status.success(), "{out:?}");

    // Write session_info hub hint so workspace fallback resolves `session` without --session.
    let info = SessionInfo {
        id: session.to_owned(),
        node: "yolo".into(),
        harness: "agy".into(),
        workspace: repo.display().to_string(),
        context: None,
    };
    let hub_hint = kudo_shim::puppet::state_dir(&parent(&store)).join(format!("{session}.hub"));
    std::fs::write(
        &hub_hint,
        format!("session_info={}\n", facet_json::to_string(&info).unwrap()),
    )
    .unwrap();

    // Deliver prompt #1 via wait-message to mark prompt in flight.
    let mailbox = SessionMailbox::new(&parent(&store), session);
    mailbox
        .deliver(&message(
            "m-agy-1",
            "hub::ctrl-1",
            "PUPPET 111222 #1: edit file",
        ))
        .unwrap();
    let out = shim(
        &store,
        &["wait-message", "--session", session, "--window", "2"],
    );
    assert_eq!(out.status.code(), Some(2));

    let run_agy_hook = |tool_name: &str, args: serde_json::Value| -> Output {
        let payload = serde_json::json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-unrelated-to-kudo-session",
            "workspacePaths": [repo.display().to_string()],
            "cwd": repo.display().to_string(),
            "stepIdx": 1,
            "toolCall": {
                "id": "tc-1",
                "name": tool_name,
                "args": args,
            }
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
            .args(["puppet", "notify", "post-tool-use"])
            .current_dir(&hooks_dir) // agy runs hooks from hooks.json's dir, NOT workspace
            .env("KUDO_CONTEXT_STORE", &store)
            .env("XDG_STATE_HOME", &store)
            .env_remove("KUDO_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write as _;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    // Read tool: prints `{}`, records read_file, no git diff hash.
    let out = run_agy_hook("read_file", serde_json::json!({"Path": "a.txt"}));
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    let rec1 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec1.last_tool.as_deref(), Some("read_file"));
    assert_eq!(rec1.last_target.as_deref(), Some("a.txt"));
    assert!(rec1.diff_hash.is_none());

    // Mutate file and fire edit_file: prints `{}`, hashes git diff from workspace (not hooks_dir).
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    let out = run_agy_hook(
        "edit_file",
        serde_json::json!({"Path": "a.txt", "Target": "one", "Replacement": "two"}),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    let rec2 = kudo_shim::puppet::load_progress(&parent(&store), session).unwrap();
    assert_eq!(rec2.last_tool.as_deref(), Some("edit_file"));
    assert!(
        rec2.diff_hash.is_some(),
        "edit_file must compute git diff hash from workspacePaths/cwd"
    );

    // Even when no session matches (different workspace), agy payload still prints `{}`.
    let mut child = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args(["puppet", "notify", "post-tool-use"])
        .current_dir(&hooks_dir)
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        let payload = serde_json::json!({
            "hookEventName": "PostToolUse",
            "workspacePaths": ["/nonexistent/workspace"],
            "toolCall": { "id": "tc-2", "name": "read_file", "args": {} }
        });
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
}

fn fresh_store() -> PathBuf {
    store()
}

// ---------------------------------------------------------------------------
// Both role: one session is an inbound target and an outbound controller.
// ---------------------------------------------------------------------------

/// A drive session can add the target role with `puppet enter` without losing
/// its drive peers, and a target session can add drive with `enable --role
/// drive` without losing its inbound pairing or readiness.
#[test]
fn both_role_addition_preserves_other_role() {
    // Order A: Drive first, then `puppet enter` adds target.
    let store = store();
    enable(&store, "s", "drive", None);
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "s",
            "--target",
            "peer-a",
            "--code",
            "111111",
            "--seq",
            "2",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "enter",
            "--session",
            "s",
            "--harness",
            "agy",
            "--code",
            "222222",
        ])
        .current_dir(&store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let status =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "s"]).stdout).unwrap();
    assert!(status.contains("role=both\n"), "{status}");
    assert!(status.contains("code=222222\n"), "{status}");
    assert!(
        status.contains("peer=peer-a code=111111 seq=2\n"),
        "drive peers wiped: {status}"
    );

    // Order B: Target (paired, ready) first, then `enable --role drive`.
    let store = fresh_store();
    let controller = store.join("controller");
    std::fs::write(&controller, "").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "enter",
            "--session",
            "t",
            "--harness",
            "agy",
            "--code",
            "654321",
        ])
        .current_dir(&store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env("KUDO_PUPPET_CONTROLLER_FILE", &controller)
        .env("KUDO_PUPPET_CONFIG", "launcher-v1")
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let ready_before = std::fs::read_to_string(controller.with_extension("ready.json")).unwrap();
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "t",
            "--controller",
            "hub::ctrl",
            "--seq",
            "7",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let out = shim(
        &store,
        &["puppet", "enable", "--session", "t", "--role", "drive"],
    );
    assert!(out.status.success(), "{out:?}");
    let shown = String::from_utf8(out.stdout).unwrap();
    assert!(shown.contains("role=both"), "{shown}");
    assert!(shown.contains("code=654321"), "{shown}");
    let status =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "t"]).stdout).unwrap();
    assert!(status.contains("role=both\n"), "{status}");
    assert!(status.contains("controller=hub::ctrl\n"), "{status}");
    assert!(status.contains("code=654321\n"), "{status}");
    let state = kudo_shim::puppet::load(&parent(&store), "t").unwrap();
    assert_eq!(state.target_seq_value(), 7);
    assert_eq!(state.seq, 0, "drive mirror must not inherit inbound seq");
    assert_eq!(state.code.as_deref().unwrap_or_default(), "");
    assert_eq!(
        std::fs::read_to_string(controller.with_extension("ready.json")).unwrap(),
        ready_before,
        "adding drive must not rewrite readiness"
    );
}

/// Releasing the last drive peer on a both session drops only the drive role;
/// each role's exit and QUIT preserve the other role.
#[test]
fn both_role_release_and_exit_preserve_other_role() {
    let store = fresh_store();
    // Both from a drive session with a peer.
    enable(&store, "b", "drive", None);
    assert!(
        shim(
            &store,
            &[
                "puppet",
                "state",
                "--session",
                "b",
                "--target",
                "p1",
                "--code",
                "111111"
            ]
        )
        .status
        .success()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_kudo-shim"))
        .args([
            "puppet",
            "enter",
            "--session",
            "b",
            "--harness",
            "agy",
            "--code",
            "222222",
        ])
        .current_dir(&store)
        .env("KUDO_CONTEXT_STORE", &store)
        .env_remove("KUDO_SESSION_ID")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    // Releasing p1 keeps target role, code and pairing intact.
    let out = shim(
        &store,
        &["puppet", "release", "--session", "b", "--target", "p1"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status =
        String::from_utf8(shim(&store, &["puppet", "status", "--session", "b"]).stdout).unwrap();
    assert!(status.contains("role=target\n"), "{status}");
    assert!(status.contains("code=222222\n"), "{status}");
    assert!(!status.contains("peer="), "{status}");

    // `puppet exit --role target` (QUIT) keeps the drive role and peers.
    let store_x = fresh_store();
    enable(&store_x, "c", "target", Some("333333"));
    shim(
        &store_x,
        &[
            "puppet",
            "state",
            "--session",
            "c",
            "--controller",
            "hub::ctrl",
        ],
    );
    let out = shim(
        &store_x,
        &["puppet", "enable", "--session", "c", "--role", "drive"],
    );
    assert!(out.status.success(), "{out:?}");
    shim(
        &store_x,
        &[
            "puppet",
            "state",
            "--session",
            "c",
            "--target",
            "t1",
            "--code",
            "444444",
        ],
    );
    let out = shim(
        &store_x,
        &["puppet", "exit", "--session", "c", "--role", "target"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status =
        String::from_utf8(shim(&store_x, &["puppet", "status", "--session", "c"]).stdout).unwrap();
    assert!(status.contains("role=drive\n"), "{status}");
    assert!(status.contains("peer=t1 code=444444 seq=0\n"), "{status}");
    assert!(!status.contains("role=both"), "{status}");

    // `enable --role both` explicitly enables both capabilities.
    let store_d = fresh_store();
    let out = shim(
        &store_d,
        &["puppet", "enable", "--session", "d", "--role", "both"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let shown = String::from_utf8(out.stdout).unwrap();
    assert!(shown.contains("role=both"), "{shown}");
    let status =
        String::from_utf8(shim(&store_d, &["puppet", "status", "--session", "d"]).stdout).unwrap();
    assert!(status.contains("role=both\n"), "{status}");
}

/// Default Stop-hook wait-message on a Both session wakes only for the
/// authenticated upstream controller; unrelated mail and lower peer replies
/// stay queued untouched.
#[test]
fn both_wait_message_filters_to_authenticated_upstream_controller() {
    let store_m = fresh_store();
    enable(&store_m, "m", "target", Some("123456"));
    shim(
        &store_m,
        &[
            "puppet",
            "state",
            "--session",
            "m",
            "--controller",
            "hub::ctrl",
        ],
    );
    let out = shim(
        &store_m,
        &["puppet", "enable", "--session", "m", "--role", "drive"],
    );
    assert!(out.status.success(), "{out:?}");
    shim(
        &store_m,
        &[
            "puppet",
            "state",
            "--session",
            "m",
            "--target",
            "lower-peer",
            "--code",
            "555555",
            "--seq",
            "1",
        ],
    );
    let mailbox = SessionMailbox::new(&parent(&store_m), "m");
    // Base mail: lower peer reply, unrelated sender.
    mailbox
        .deliver(&message(
            "m-lower",
            "lower-peer",
            "PUPPET REPLY #1: lower answer",
        ))
        .unwrap();
    mailbox
        .deliver(&message(
            "m-unrelated",
            "hub::stranger",
            "hello from a stranger",
        ))
        .unwrap();
    // First wait with a short window: must not wake on either.
    let out = shim(
        &store_m,
        &["wait-message", "--session", "m", "--window", "1"],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert!(
        mailbox.has_messages().unwrap(),
        "unrelated mail must stay queued"
    );
    // Take them briefly to prove both files are still present, then put back.
    let drained = mailbox.take().unwrap();
    assert_eq!(drained.len(), 2);
    mailbox.put_back(&drained).unwrap();
    mailbox
        .deliver(&message("m-up", "hub::ctrl", "PUPPET 123456 #1: do work"))
        .unwrap();
    let out = shim(
        &store_m,
        &["wait-message", "--session", "m", "--window", "2"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("PUPPET 123456 #1: do work"), "{stderr}");
    assert!(!stderr.contains("lower answer"), "{stderr}");
    assert!(!stderr.contains("stranger"), "{stderr}");
    let left = mailbox.take().unwrap();
    assert_eq!(left.len(), 2, "unrelated mail stayed queued");
    assert!(left.iter().all(|m| m.from.id != "hub::ctrl"));

    // A spoofed "FROM hub::ctrl" from another sender stays queued; only the
    // authenticated envelope sender counts.
    mailbox
        .deliver(&message(
            "m-spoof",
            "hub::attacker",
            "PUPPET HELLO 123456 FROM hub::ctrl",
        ))
        .unwrap();
    let out = shim(
        &store_m,
        &["wait-message", "--session", "m", "--window", "1"],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(mailbox.has_messages().unwrap());
    assert_eq!(mailbox.take().unwrap()[0].id, "m-spoof");
}

/// Lower-peer wait path: `--lower` ignores queued upstream work and wakes on
/// the peer's reply, leaving upstream unread/lower mail untouched.
#[test]
fn both_lower_peer_wait_ignores_queued_upstream_work() {
    let store_l = fresh_store();
    enable(&store_l, "m", "target", Some("123456"));
    shim(
        &store_l,
        &[
            "puppet",
            "state",
            "--session",
            "m",
            "--controller",
            "hub::ctrl",
        ],
    );
    assert!(
        shim(
            &store_l,
            &["puppet", "enable", "--session", "m", "--role", "drive"]
        )
        .status
        .success()
    );
    shim(
        &store_l,
        &[
            "puppet",
            "state",
            "--session",
            "m",
            "--target",
            "lower-peer",
            "--code",
            "555555",
            "--seq",
            "1",
        ],
    );
    let mailbox = SessionMailbox::new(&parent(&store_l), "m");
    mailbox
        .deliver(&message(
            "m-up",
            "hub::ctrl",
            "PUPPET 123456 #2: upstream work",
        ))
        .unwrap();
    mailbox
        .deliver(&message(
            "m-lower",
            "lower-peer",
            "PUPPET REPLY #1: lower answer",
        ))
        .unwrap();
    let out = shim(
        &store_l,
        &["wait-message", "--session", "m", "--window", "2", "--lower"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("lower answer"), "{stderr}");
    assert!(!stderr.contains("upstream work"), "{stderr}");
    let left = mailbox.take().unwrap();
    assert_eq!(left.len(), 1, "upstream mail stayed queued");
    assert_eq!(left[0].id, "m-up");
}

#[test]
fn both_role_transitions_keep_progress_and_clear_only_removed_fields() {
    use kudo_shim::puppet::{Role, classify_notify, load, load_progress, start_progress};

    let store = store();
    let parent = parent(&store);
    enable(&store, "s", "both", Some("123456"));
    let call = |args: &[&str]| {
        let mut full = vec!["puppet", args[0], "--session", "s"];
        full.extend_from_slice(&args[1..]);
        let out = shim(&store, &full);
        assert!(out.status.success(), "{out:?}");
    };
    call(&["state", "--controller", "upstream", "--seq", "7"]);
    call(&[
        "state", "--target", "lower", "--code", "654321", "--seq", "10",
    ]);
    let before = load(&parent, "s").unwrap();
    call(&["enable", "--role", "both"]);
    assert_eq!(load(&parent, "s").unwrap(), before);

    let mailbox = SessionMailbox::new(&parent, "s");
    mailbox
        .deliver(&message("work", "upstream", "PUPPET 123456 #8: do work"))
        .unwrap();
    let out = shim(&store, &["wait-message", "--session", "s", "--window", "0"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    call(&["state", "--target", "lower", "--seq", "11"]);
    let both = load(&parent, "s").unwrap();
    assert_eq!(both.started_seq, 8);
    assert_eq!(both.target_seq_value(), 7);
    assert_eq!(both.seq, 11);
    assert!(load_progress(&parent, "s").unwrap().in_flight);
    assert!(
        classify_notify(
            &both,
            "notification",
            &serde_json::json!({"message": "approval"})
        )
        .is_some()
    );

    for command in [
        &["release", "--target", "lower"][..],
        &["exit", "--role", "drive"],
    ] {
        call(command);
        let target = load(&parent, "s").unwrap();
        assert_eq!(target.role, Some(Role::Target));
        assert_eq!(target.controller.as_deref(), Some("upstream"));
        assert_eq!(target.code.as_deref(), Some("123456"));
        assert_eq!(target.seq, 7);
        assert_eq!(target.started_seq, 8);
        assert_eq!(target.target_code, None);
        assert_eq!(target.target_seq, 0);
        assert_eq!(target.target, None);
        assert!(target.peers.is_empty());
        call(&["enable", "--role", "both"]);
        call(&[
            "state", "--target", "lower", "--code", "654321", "--seq", "11",
        ]);
    }
    // Even when there is an old in-flight progress record, only inbound
    // state commands may mark it idle. The outbound seq and cursor are separate.
    call(&["state", "--seq", "8"]);
    start_progress(&parent, "s", 8, 1);
    call(&["state", "--target", "lower", "--seq", "12"]);
    assert!(load_progress(&parent, "s").unwrap().in_flight);
    call(&["exit", "--role", "target"]);
    let drive = load(&parent, "s").unwrap();
    assert_eq!(drive.role, Some(Role::Drive));
    assert_eq!(drive.controller, None);
    assert_eq!(drive.target_code, None);
    assert_eq!(drive.target_seq, 0);
    assert_eq!(drive.started_seq, 0);
    assert_eq!(drive.target.as_deref(), Some("lower"));
    assert_eq!(drive.code.as_deref(), Some("654321"));
    assert_eq!(drive.seq, 12);
    assert!(!load_progress(&parent, "s").unwrap().in_flight);
}

#[test]
fn both_wait_accepts_only_authentic_matching_hello_before_pairing() {
    let store = store();
    enable(&store, "s", "both", Some("123456"));
    let mailbox = SessionMailbox::new(&parent(&store), "s");
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "s",
            "--target",
            "lower",
            "--code",
            "654321",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let unmatched = [
        message("lower", "lower", "PUPPET REPLY #1: lower answer"),
        message("unrelated", "stranger", "ordinary mail"),
        message("spoof", "other", "PUPPET HELLO 123456 FROM upstream"),
        message("wrong-code", "other", "PUPPET HELLO 654321 FROM other"),
    ];
    for mail in &unmatched {
        mailbox.deliver(mail).unwrap();
    }
    let wait = || shim(&store, &["wait-message", "--session", "s", "--window", "0"]);
    assert_eq!(wait().status.code(), Some(0));
    for id in ["hello", "reconnect"] {
        mailbox
            .deliver(&message(
                id,
                "upstream",
                "PUPPET HELLO 123456 FROM upstream",
            ))
            .unwrap();
        let out = wait();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&format!("Message {id} from upstream")),
            "{out:?}"
        );
        let out = shim(
            &store,
            &[
                "puppet",
                "state",
                "--session",
                "s",
                "--controller",
                "upstream",
            ],
        );
        assert!(out.status.success(), "{out:?}");
    }
    let mut left: Vec<_> = mailbox
        .take()
        .unwrap()
        .into_iter()
        .map(|mail| mail.id)
        .collect();
    left.sort();
    assert_eq!(left, ["lower", "spoof", "unrelated", "wrong-code"]);
}

#[tokio::test]
async fn armed_wait_observes_changed_role_and_controller() {
    use kudo_shim::puppet::{Wait, wait};

    let store = store();
    let parent = parent(&store);
    enable(&store, "s", "target", Some("123456"));
    let pending = wait(&parent, "s", Some(Duration::from_secs(2)));
    tokio::pin!(pending);
    // Poll once to arm against the original role and let it reach its sleep.
    tokio::select! {
        biased;
        result = &mut pending => panic!("wait finished before any mail: {result:?}"),
        () = std::future::ready(()) => {}
    }
    enable(&store, "s", "drive", None);
    let out = shim(
        &store,
        &[
            "puppet",
            "state",
            "--session",
            "s",
            "--controller",
            "upstream",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let mailbox = SessionMailbox::new(&parent, "s");
    mailbox
        .deliver(&message("unrelated", "other", "ordinary mail"))
        .unwrap();
    let upstream = message("upstream", "upstream", "PUPPET 123456 #1: work");
    mailbox.deliver(&upstream).unwrap();
    assert_eq!(pending.await.unwrap(), Wait::Woke(vec![upstream]));
    assert_eq!(mailbox.take().unwrap()[0].id, "unrelated");
}
