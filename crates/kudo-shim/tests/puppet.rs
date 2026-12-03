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

/// Resolution is `--session`, then the env, then the by-CLI mapping.
#[test]
fn session_resolution_order() {
    use kudo_shim::puppet::{remember_session, resolve_session};
    let store = store();
    let parent = parent(&store);
    let env = |value: &'static str| {
        move |key: &str| (key == kudo_shim::SESSION_ID_ENV).then(|| value.to_owned())
    };

    assert_eq!(
        resolve_session(Some("arg"), env("env"), &parent),
        Some("arg".into())
    );
    assert_eq!(
        resolve_session(None, env("env"), &parent),
        Some("env".into())
    );

    remember_session(&parent, "by-cli");
    assert_eq!(
        resolve_session(None, |_| None, &parent),
        Some("by-cli".into())
    );
}
