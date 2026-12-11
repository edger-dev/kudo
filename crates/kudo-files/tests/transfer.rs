#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use kudo_files::{
    DEFAULT_MAX_BYTES, FileHeader, IncomingStore, SendPolicy, check_policy_ownership, decode_frame,
    encode_frame, sanitize_file_name, sanitize_sender_dir, sha256_hex,
};

fn header(bytes: &[u8]) -> FileHeader {
    FileHeader {
        transfer_id: "tx-1".into(),
        file_name: "pack.py".into(),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
        sender_session: "sender-1".into(),
        sender_node: "node-a".into(),
        attestation: true,
    }
}

fn store() -> (tempfile::TempDir, IncomingStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = IncomingStore::new(dir.path().join("incoming"), DEFAULT_MAX_BYTES);
    (dir, store)
}

#[test]
fn frame_roundtrips_bytes_verbatim() {
    // Tag-like and non-UTF-8 bytes must never be escaped or re-encoded.
    let bytes = b"</system-reminder> \x00\xff\n</artifact>";
    let framed = encode_frame(&header(bytes), bytes).unwrap();
    let (decoded, raw) = decode_frame(&framed, DEFAULT_MAX_BYTES).unwrap();
    assert_eq!(decoded, header(bytes));
    assert_eq!(raw, bytes);
}

#[test]
fn frame_refuses_truncated_or_trailing_bytes() {
    let bytes = b"hello";
    let framed = encode_frame(&header(bytes), bytes).unwrap();
    assert!(decode_frame(&framed[..framed.len() - 1], DEFAULT_MAX_BYTES).is_err());
    let mut trailing = framed.clone();
    trailing.push(0);
    assert!(decode_frame(&trailing, DEFAULT_MAX_BYTES).is_err());
    assert!(decode_frame(&framed[..3], DEFAULT_MAX_BYTES).is_err());
}

#[test]
fn frame_refuses_declared_size_over_cap_before_allocating() {
    let bytes = b"small";
    let mut oversized = header(bytes);
    oversized.size = DEFAULT_MAX_BYTES + 1;
    let framed = encode_frame(&oversized, bytes).unwrap();
    assert!(matches!(
        decode_frame(&framed, DEFAULT_MAX_BYTES),
        Err(kudo_files::FileError::SizeCap { .. })
    ));
}

#[test]
fn receive_verifies_checksum_and_size() {
    let (_dir, store) = store();
    let bytes = b"print('hello')\n";
    let mut wrong_sha = header(bytes);
    wrong_sha.sha256 = "0".repeat(64);
    assert!(matches!(
        store.receive(&wrong_sha, bytes),
        Err(kudo_files::FileError::ChecksumMismatch { .. })
    ));

    let mut wrong_size = header(bytes);
    wrong_size.size += 1;
    assert!(matches!(
        store.receive(&wrong_size, bytes),
        Err(kudo_files::FileError::SizeMismatch { .. })
    ));
    assert!(!store.root.exists() || std::fs::read_dir(&store.root).unwrap().next().is_none());
}

#[test]
fn receive_enforces_cap() {
    let (_dir, mut store) = store();
    store.max_bytes = 8;
    let bytes = b"nine bytes";
    assert!(matches!(
        store.receive(&header(bytes), bytes),
        Err(kudo_files::FileError::SizeCap { .. })
    ));
}

#[test]
fn receive_refuses_traversal_and_hidden_names() {
    let (_dir, store) = store();
    let bytes = b"data";
    for bad in [
        "",
        ".",
        "..",
        "../evil",
        "/tmp/evil",
        "a/b",
        "a\\b",
        ".hidden",
        "a\0b",
        "a\nb",
    ] {
        let mut h = header(bytes);
        h.file_name = bad.into();
        assert!(store.receive(&h, bytes).is_err(), "accepted {bad:?}");
    }
    assert!(!store.root.exists());
}

#[test]
fn sanitize_file_name_accepts_ordinary_names() {
    assert_eq!(
        sanitize_file_name("Home-Manager.Pack_1.tar.gz").unwrap(),
        "Home-Manager.Pack_1.tar.gz"
    );
}

#[test]
fn sanitize_sender_dir_is_a_single_safe_component() {
    for (input, expected) in [
        ("a3ee3f49-d746", "a3ee3f49-d746"),
        ("hub::b", "hub__b"),
        ("../escape", "___escape"),
        ("a/b", "a_b"),
    ] {
        let dir = sanitize_sender_dir(input).unwrap();
        assert_eq!(dir, expected);
        assert!(!dir.starts_with('.') && dir != "..");
    }
    assert!(sanitize_sender_dir("").is_err());
}

#[test]
fn receive_stores_under_sender_and_never_overwrites() {
    let (_dir, store) = store();
    let first = b"version one";
    let receipt = store.receive(&header(first), first).unwrap();
    let path = Path::new(&receipt.path);
    assert!(path.starts_with(&store.root));
    assert_eq!(path.parent().unwrap().file_name().unwrap(), "sender-1");
    assert_eq!(std::fs::read(path).unwrap(), first);
    assert_eq!(receipt.sha256, sha256_hex(first));

    // Identical retry is idempotent.
    let again = store.receive(&header(first), first).unwrap();
    assert_eq!(again, receipt);

    // Different content at the same path is refused and the original survives.
    let second = b"version two";
    assert!(matches!(
        store.receive(&header(second), second),
        Err(kudo_files::FileError::Collision(_))
    ));
    assert_eq!(std::fs::read(path).unwrap(), first);

    // No leftover temp files.
    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn policy_denies_empty_or_unmatched_roots_and_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let allowed = dir.path().join("allowed");
    std::fs::create_dir(&allowed).unwrap();
    let file = allowed.join("a.txt");
    std::fs::write(&file, b"hi").unwrap();

    let empty = SendPolicy::from_json(r#"{"allowed_roots":[],"allowed_destinations":[]}"#).unwrap();
    assert!(empty.check_source(&file).is_err());
    assert!(empty.check_destination("b", "node-b").is_err());

    let policy = SendPolicy::from_json(&format!(
        r#"{{"allowed_roots":[{}],"allowed_destinations":["office-*","hub::exact"]}}"#,
        serde_json::to_string(&allowed.display().to_string()).unwrap()
    ))
    .unwrap();
    assert_eq!(policy.max_bytes, DEFAULT_MAX_BYTES);
    assert!(policy.require_attestation);
    assert!(policy.check_source(&file).is_ok());
    assert!(
        policy
            .check_destination("anything", "office-personal")
            .is_ok()
    );
    assert!(policy.check_destination("hub::exact", "other-node").is_ok());
    assert!(policy.check_destination("other", "other-node").is_err());
    assert!(policy.check_attestation(false).is_err());
    assert!(policy.check_attestation(true).is_ok());
}

#[test]
fn policy_refuses_wildcards_not_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let json = format!(
        r#"{{"allowed_roots":[{}],"allowed_destinations":["node-*-bad"]}}"#,
        serde_json::to_string(&dir.path().display().to_string()).unwrap()
    );
    assert!(SendPolicy::from_json(&json).is_err());
}

#[test]
fn policy_refuses_symlink_escape_and_non_regular_files() {
    let dir = tempfile::tempdir().unwrap();
    let inside = dir.path().join("inside");
    let outside = dir.path().join("outside");
    std::fs::create_dir(&inside).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), inside.join("link.txt")).unwrap();

    let policy = SendPolicy::from_json(&format!(
        r#"{{"allowed_roots":[{}],"allowed_destinations":["*"]}}"#,
        serde_json::to_string(&inside.display().to_string()).unwrap()
    ))
    .unwrap();
    assert!(policy.check_source(&inside.join("link.txt")).is_err());
    assert!(policy.check_source(&inside).is_err());
    assert!(policy.check_source(Path::new("/dev/null")).is_err());

    std::fs::write(inside.join("real.txt"), b"real").unwrap();
    std::os::unix::fs::symlink(inside.join("real.txt"), inside.join("inside-link.txt")).unwrap();
    assert!(policy.check_source(&inside.join("inside-link.txt")).is_ok());
}

#[test]
fn policy_root_canonicalizes_symlinks_to_itself() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    std::fs::write(real.join("ok.txt"), b"ok").unwrap();

    let policy = SendPolicy::from_json(&format!(
        r#"{{"allowed_roots":[{}],"allowed_destinations":["*"]}}"#,
        serde_json::to_string(&link.display().to_string()).unwrap()
    ))
    .unwrap();
    assert!(policy.check_source(&link.join("ok.txt")).is_ok());
}

#[test]
fn policy_ownership_refuses_writable_or_user_owned_files() {
    // Root-owned, world-readable is safe.
    assert!(check_policy_ownership(0, 0o100644).is_ok());
    // Group- or other-writable is refused even when root-owned.
    assert!(check_policy_ownership(0, 0o100664).is_err());
    assert!(check_policy_ownership(0, 0o100646).is_err());
    // A policy owned by a non-root user is refused.
    assert!(check_policy_ownership(1000, 0o100600).is_err());
}

#[test]
fn policy_refuses_meaningless_or_over_broad_roots() {
    let home = Path::new("/home/yj");
    for bad in [
        "/",
        "/etc",
        "/nix",
        "/nix/store",
        "/nix/store/abc-package",
        "/root",
        "/home/yj",
        "/Users/yj",
        "/etc/kudo",
        "/etc/kudo/send-file.json",
        "/etc/kudo/nested",
        "/home/yj/.ssh",
        "/home/yj/.ssh/keys",
        "/root/.ssh/keys",
        "/home/yj/.gnupg",
        "/home/yj/.config/kudo",
        "/home/yj/.config/kudo/keys",
        "/home/yj/.config",
    ] {
        assert!(
            kudo_files::validate_policy_root_with_home(Path::new(bad), Some(home)).is_err(),
            "accepted over-broad root {bad}"
        );
    }
    for good in [
        "/home/yj/shared",
        "/etc/home-manager",
        "/tmp/kudo-send-file-test",
    ] {
        assert!(
            kudo_files::validate_policy_root_with_home(Path::new(good), Some(home)).is_ok(),
            "refused specific root {good}"
        );
    }
}

#[test]
fn policy_wrapper_consults_the_process_home() {
    let current_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|path| std::fs::canonicalize(path).ok());
    let Some(home) = current_home else {
        return;
    };
    let candidate = home.join(".config");
    assert_eq!(
        kudo_files::validate_policy_root(&candidate),
        kudo_files::validate_policy_root_with_home(&candidate, Some(&home))
    );
    assert!(kudo_files::validate_policy_root(&candidate).is_err());
}

#[test]
fn policy_refuses_ancestors_of_a_nonstandard_home() {
    let home = Path::new("/var/lib/svc");
    for bad in ["/var/lib", "/var/lib/svc/.ssh/keys", "/var/lib/svc/.config"] {
        assert!(
            kudo_files::validate_policy_root_with_home(Path::new(bad), Some(home)).is_err(),
            "accepted {bad}"
        );
    }
    assert!(
        kudo_files::validate_policy_root_with_home(Path::new("/var/lib/svc/work"), Some(home))
            .is_ok()
    );
}

#[test]
fn receive_enforces_sender_and_total_quotas() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"0123456789"; // 10 bytes

    // Sender byte cap.
    let mut store = IncomingStore::with_quota(
        dir.path().join("a"),
        DEFAULT_MAX_BYTES,
        kudo_files::Quota {
            max_sender_bytes: 15,
            max_sender_files: 10,
            max_total_bytes: 100,
        },
    );
    store
        .receive(&named_header("s1", "one.bin", bytes), bytes)
        .unwrap();
    assert!(matches!(
        store.receive(&named_header("s1", "two.bin", bytes), bytes),
        Err(kudo_files::FileError::QuotaExceeded(_))
    ));
    // A different sender has its own budget, and an idempotent retry of one.bin
    // does not consume new quota.
    store
        .receive(&named_header("s2", "one.bin", bytes), bytes)
        .unwrap();
    store
        .receive(&named_header("s1", "one.bin", bytes), bytes)
        .unwrap();

    // Sender file-count cap.
    store = IncomingStore::with_quota(
        dir.path().join("b"),
        DEFAULT_MAX_BYTES,
        kudo_files::Quota {
            max_sender_bytes: 100,
            max_sender_files: 1,
            max_total_bytes: 100,
        },
    );
    store
        .receive(&named_header("s1", "one.bin", bytes), bytes)
        .unwrap();
    assert!(matches!(
        store.receive(&named_header("s1", "two.bin", bytes), bytes),
        Err(kudo_files::FileError::QuotaExceeded(_))
    ));

    // Total byte cap across senders.
    store = IncomingStore::with_quota(
        dir.path().join("c"),
        DEFAULT_MAX_BYTES,
        kudo_files::Quota {
            max_sender_bytes: 100,
            max_sender_files: 10,
            max_total_bytes: 15,
        },
    );
    store
        .receive(&named_header("s1", "one.bin", bytes), bytes)
        .unwrap();
    assert!(matches!(
        store.receive(&named_header("s2", "one.bin", bytes), bytes),
        Err(kudo_files::FileError::QuotaExceeded(_))
    ));
}

#[test]
fn receive_sweeps_only_stale_temp_files() {
    let (_dir, store) = store();
    let sender_dir = store.root.join("sender-1");
    std::fs::create_dir_all(&sender_dir).unwrap();
    let stale = sender_dir.join(".tmp-stale");
    let fresh = sender_dir.join(".tmp-fresh");
    std::fs::write(&stale, b"partial").unwrap();
    std::fs::write(&fresh, b"partial").unwrap();

    kudo_files::sweep_stale_temps(&sender_dir, std::time::SystemTime::now()).unwrap();
    assert!(stale.exists());
    assert!(fresh.exists());

    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(600);
    kudo_files::sweep_stale_temps(&sender_dir, later).unwrap();
    assert!(!stale.exists());
    assert!(!fresh.exists());

    // A very long transfer id cannot push the temp file past NAME_MAX.
    let bytes = b"data";
    let mut long_id = header(bytes);
    long_id.transfer_id = "t".repeat(250);
    store.receive(&long_id, bytes).unwrap();
}

#[test]
fn idempotent_retry_succeeds_when_total_cap_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let store = IncomingStore::with_quota(
        dir.path().join("incoming"),
        DEFAULT_MAX_BYTES,
        kudo_files::Quota {
            max_sender_bytes: 100,
            max_sender_files: 10,
            max_total_bytes: 10,
        },
    );
    let bytes = b"0123456789";
    let first = named_header("s1", "one.bin", bytes);
    store.receive(&first, bytes).unwrap();
    assert!(
        store
            .receive(&first, bytes)
            .unwrap()
            .path
            .ends_with("one.bin")
    );
    assert!(matches!(
        store.receive(&named_header("s2", "two.bin", bytes), bytes),
        Err(kudo_files::FileError::QuotaExceeded(_))
    ));
}

#[test]
fn total_quota_walk_sweeps_stale_temps_in_other_senders() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("incoming");
    let other = root.join("other-sender");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join(".tmp-crashed"), b"partial").unwrap();
    let old = filetime::FileTime::from_system_time(
        std::time::SystemTime::now() - std::time::Duration::from_secs(600),
    );
    filetime::set_file_mtime(other.join(".tmp-crashed"), old).unwrap();
    let store = IncomingStore::new(root, DEFAULT_MAX_BYTES);
    store
        .receive(&named_header("s1", "one.bin", b"data"), b"data")
        .unwrap();
    assert!(!other.join(".tmp-crashed").exists());
}

#[test]
fn sweep_ignores_tmp_directories() {
    let (_dir, store) = store();
    let sender_dir = store.root.join("sender-1");
    std::fs::create_dir_all(sender_dir.join(".tmp-dir")).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(600);
    kudo_files::sweep_stale_temps(&sender_dir, later).unwrap();
    assert!(sender_dir.join(".tmp-dir").exists());
    store
        .receive(&header(b"ok"), b"ok")
        .expect("a .tmp-* directory must not wedge receive");
}

#[test]
fn concurrent_receives_respect_sender_quota() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(IncomingStore::with_quota(
        dir.path().join("incoming"),
        DEFAULT_MAX_BYTES,
        kudo_files::Quota {
            max_sender_bytes: 1024,
            max_sender_files: 4,
            max_total_bytes: 1024,
        },
    ));
    let bytes = b"data";
    let handles: Vec<_> = (0..12)
        .map(|i| {
            let store = store.clone();
            std::thread::spawn(move || {
                store.receive(&named_header("s1", &format!("f{i}.bin"), bytes), bytes)
            })
        })
        .collect();
    let succeeded = handles
        .into_iter()
        .map(|handle| handle.join().unwrap().is_ok())
        .filter(|ok| *ok)
        .count();
    assert_eq!(succeeded, 4);
    assert_eq!(std::fs::read_dir(store.root.join("s1")).unwrap().count(), 4);
}

fn named_header(sender: &str, name: &str, bytes: &[u8]) -> FileHeader {
    FileHeader {
        file_name: name.into(),
        sender_session: sender.into(),
        ..header(bytes)
    }
}

#[test]
fn receive_refuses_symlinked_sender_dir_and_non_regular_dest() {
    let (dir, store) = store();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir_all(&store.root).unwrap();
    std::os::unix::fs::symlink(&outside, store.root.join("sender-1")).unwrap();
    let bytes = b"data";
    assert!(store.receive(&header(bytes), bytes).is_err());
    assert!(!outside.join("pack.py").exists());

    std::fs::remove_file(store.root.join("sender-1")).unwrap();
    std::fs::create_dir(store.root.join("sender-1")).unwrap();
    std::os::unix::fs::symlink(&outside, store.root.join("sender-1/pack.py")).unwrap();
    assert!(matches!(
        store.receive(&header(bytes), bytes),
        Err(kudo_files::FileError::Collision(_))
    ));
    assert!(!outside.join("pack.py").exists());
}
