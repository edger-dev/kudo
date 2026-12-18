use std::collections::HashMap;
use std::path::PathBuf;

use kudo_agent::env::{CONTEXT_ENV, LEASE_ENV, STORE_ENV, SessionSetup, node_name_from};

fn env<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    let values: HashMap<&str, &str> = values.iter().copied().collect();
    move |key| values.get(key).map(|value| (*value).to_owned())
}

#[test]
fn context_binding_reads_only_the_session_fields() {
    let setup = SessionSetup::from_lookup(env(&[
        (STORE_ENV, "/tmp/kudo-contexts"),
        (CONTEXT_ENV, "context-id"),
        (LEASE_ENV, "session-id"),
    ]))
    .unwrap();
    assert_eq!(setup.store_dir, PathBuf::from("/tmp/kudo-contexts"));
    assert_eq!(setup.context.0, "context-id");
    assert_eq!(setup.lease, "session-id");
    assert_eq!(
        setup.leases_dir(),
        PathBuf::from("/tmp/kudo-contexts/leases")
    );
    assert!(SessionSetup::from_lookup(env(&[])).is_none());
}

#[test]
fn node_name_prefers_explicit_then_machine_names() {
    fn no_files(_: &str) -> Option<String> {
        None
    }
    assert_eq!(
        node_name_from(env(&[("NODE_ID", " pc-main \n")]), no_files),
        "pc-main"
    );
    assert_eq!(
        node_name_from(env(&[]), |path| (path == "/etc/hostname")
            .then(|| "yolo\n".to_owned())),
        "yolo"
    );
    assert_eq!(
        node_name_from(env(&[]), |path| (path == "/proc/sys/kernel/hostname")
            .then(|| "box\n".to_owned())),
        "box"
    );
    assert_eq!(node_name_from(env(&[]), no_files), "unnamed");
}
