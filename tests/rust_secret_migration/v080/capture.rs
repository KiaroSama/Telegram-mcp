use super::*;

#[test]
fn fresh_custody_marker_never_creates_a_rollback_snapshot() {
    let fixture = V2::empty();
    drop(fixture.open(true).unwrap().unwrap());
    drop(fixture.open(false).unwrap().unwrap());
    assert!(fixture.snapshot().join("receipt.json").is_file());
    assert!(!fixture.snapshot().join(STORE).exists());
    let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
    assert!(fixture.restore(recovery.path()).is_err());
    assert!(!recovery.path().join("secret-chats").exists());
}

#[test]
fn interrupted_snapshot_resumes_only_from_unchanged_live_generation() {
    for changed in [false, true] {
        let fixture = V2::existing();
        let disk = fixture.live(STORE);
        let original = bytes(&disk);
        drop(fixture.open(false).unwrap().unwrap());
        let receipt = fixture.snapshot().join("receipt.json");
        clear_readonly(&receipt);
        fs::remove_file(&receipt).unwrap();
        if changed {
            let mut store = EncryptedIngressStorage::open(&disk, KEY, binding(), 64 << 20).unwrap();
            let state = store.load().unwrap().unwrap();
            store.commit(&state).unwrap();
        }
        let before = bytes(&disk);
        assert_eq!(fixture.open(false).is_err(), changed);
        assert_eq!(bytes(&disk), before);
        assert_eq!(bytes(&fixture.snapshot().join(STORE)), original);
        assert_eq!(receipt.is_file(), !changed);
    }
}

#[test]
fn snapshot_refuses_hard_link_conflict_and_tampered_receipt_without_rewriting_live() {
    for case in [
        "hard link",
        "conflict",
        "tampered receipt",
        "tampered artifact",
    ] {
        let fixture = V2::existing();
        let live = fixture.live(STORE);
        let original = bytes(&live);
        let artifact = fixture.snapshot().join(STORE);
        if case.starts_with("tampered") {
            drop(fixture.open(false).unwrap().unwrap());
            let path = if case == "tampered receipt" {
                fixture.snapshot().join("receipt.json")
            } else {
                artifact
            };
            clear_readonly(&path);
            fs::write(&path, b"{}").unwrap();
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(path, permissions).unwrap();
        } else {
            fixture.snapshot_candidate_dir();
            if case == "hard link" {
                fs::hard_link(&live, artifact).unwrap();
            } else {
                fs::write(artifact, b"invalid snapshot candidate").unwrap();
            }
        }
        assert!(fixture.open(false).is_err(), "{case}");
        let target = tempfile::tempdir_in(fixture.root.path()).unwrap();
        assert!(fixture.restore(target.path()).is_err(), "{case}");
        assert!(!target.path().join("secret-chats").exists());
        assert_eq!(bytes(&live), original);
    }
}

#[test]
fn snapshot_refuses_symlink_candidate_without_rewriting_live() {
    let fixture = V2::existing();
    let live = fixture.live(STORE);
    let original = bytes(&live);
    fixture.snapshot_candidate_dir();
    let link = fixture.snapshot().join(STORE);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&live, &link).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .current_dir(fixture.snapshot())
            .args(["/D", "/C", "mklink", "/J", STORE, ".."])
            .output()
            .unwrap();
        assert!(output.status.success(), "Cannot create snapshot junction");
    }
    assert!(fixture.open(false).is_err());
    let target = tempfile::tempdir_in(fixture.root.path()).unwrap();
    assert!(fixture.restore(target.path()).is_err());
    assert!(!target.path().join("secret-chats").exists());
    assert_eq!(bytes(&live), original);
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

#[test]
fn rejects_ambiguous_legacy_json_before_creating_store_key() {
    for source in [
        r#"{"chats":{},"chats":{},"in":{},"out":{},"settings":{}}"#,
        r#"{"chats":{},"in":{},"out":{},"settings":{"nested":{"1":1,"1":2}}}"#,
        r#"{"chats":{},"in":{},"out":{},"settings":{"01":1}}"#,
        r#"{"chats":{},"in":{},"out":{},"settings":{"+1":1}}"#,
        r#"{"chats":{},"in":{},"out":{},"settings":{" 1 ":1}}"#,
    ] {
        let fixture = V2::empty();
        fs::write(fixture.live(""), source).unwrap();
        assert!(fixture.open(false).is_err(), "{source}");
        assert_eq!(bytes(&fixture.live("")), source.as_bytes());
        assert!(!fixture.live(".store.key").exists());
        assert!(!fixture.live(".migration.json").exists());
    }
}

#[test]
fn rejects_duplicate_sidecar_and_migration_receipt_before_snapshot() {
    for suffix in [
        ".history.v1.json",
        ".media.v1.json",
        ".archive.v1.json",
        ".migration.json",
    ] {
        let fixture = V2::existing();
        let before = bytes(&fixture.live(STORE));
        let path = fixture.live(suffix);
        fs::write(&path, br#"{"version":1,"version":2}"#).unwrap();
        assert!(fixture.open(false).is_err(), "{suffix}");
        assert!(!fixture.snapshot().exists());
        assert_eq!(bytes(&fixture.live(STORE)), before);
    }
}

#[test]
fn rejects_nonempty_or_nonregular_migration_lock_before_any_output() {
    for nonempty in [true, false] {
        let fixture = V2::empty();
        let lock = fixture.live(".migrate.lock");
        if nonempty {
            fs::write(&lock, b"not a lock").unwrap();
        } else {
            fs::create_dir(&lock).unwrap();
        }
        assert!(fixture.open(true).is_err());
        assert!(!fixture.live(STORE).exists());
        assert!(!fixture.live(".store.key").exists());
        assert!(!fixture.snapshot().exists());
        if nonempty {
            assert_eq!(bytes(&lock), b"not a lock");
        }
    }
}

#[test]
fn fresh_v2_snapshot_refuses_unbound_retained_consumer_without_live_input() {
    for unsafe_path in [false, true] {
        let fixture = imported_v2_fixture(false);
        let saved: Value =
            serde_json::from_slice(&bytes(&fixture.live(".migration.json"))).unwrap();
        let name = format!("{LABEL}-consumer.json");
        assert!(saved["sha256"].get(&name).is_none());
        assert!(!fixture.live("-consumer.json").exists());
        assert!(!fixture.snapshot().exists());
        let retained = fixture
            .custody
            .join("legacy-backups")
            .join(saved["backup"].as_str().unwrap())
            .join(name);
        if unsafe_path {
            fs::create_dir(&retained).unwrap();
        } else {
            private_fixture_write(&retained, &pending_consumer(501));
            let mut permissions = fs::metadata(&retained).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&retained, permissions).unwrap();
        }
        let before = tree_fingerprint(&fixture.custody);
        let Err(error) = fixture.open(false) else {
            panic!("Fresh v2 capture accepted an unbound retained consumer path");
        };
        assert_eq!(
            error.downcast_ref::<numera_telegram_mcp::secret::CustodyUpgradeRefusal>(),
            Some(&numera_telegram_mcp::secret::CustodyUpgradeRefusal::SnapshotUnverified)
        );
        assert!(!fixture.snapshot().exists());
        assert_eq!(tree_fingerprint(&fixture.custody), before);
    }
}
