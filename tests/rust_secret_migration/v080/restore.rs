use super::*;

#[test]
fn snapshot_captures_original_v2_and_sidecars_then_restores_offline() {
    let (root, _) = fixture(&json!({"chats":{},"in":{},"out":{},"settings":{}}));
    let custody = root.path().join("secret-chats");
    let fixture = V2 { root, custody };
    drop(fixture.open(false).unwrap().unwrap());
    // The pre-upgrade release had the legacy receipt but no v0.8 marker.
    for entry in fs::read_dir(fixture.snapshot()).unwrap() {
        clear_readonly(&entry.unwrap().path());
    }
    fs::remove_dir_all(fixture.snapshot()).unwrap();
    let mut sidecars = [".history.v1.json", ".media.v1.json", ".archive.v1.json"]
        .map(|suffix| {
            fs::write(fixture.live(suffix), b"{ }\n").unwrap();
            (suffix, bytes(&fixture.live(suffix)))
        })
        .to_vec();
    sidecars.push((".migration.json", bytes(&fixture.live(".migration.json"))));
    let original = bytes(&fixture.live(STORE));
    let mut store = fixture.open(false).unwrap().unwrap();
    let artifact = fixture.snapshot().join(STORE);
    assert_eq!(bytes(&artifact), original);
    for (suffix, expected) in &sidecars {
        let artifact = fixture.snapshot().join(suffix);
        assert_eq!(&bytes(&artifact), expected);
        assert!(fs::metadata(artifact).unwrap().permissions().readonly());
    }
    assert!(fs::metadata(&artifact).unwrap().permissions().readonly());
    assert!(!fixture.snapshot().join(".store.key").exists());
    let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
    assert!(fixture.restore(recovery.path()).is_err());
    assert!(!recovery.path().join("secret-chats").exists());
    let state = store.load().unwrap().unwrap();
    store.commit(&state).unwrap();
    drop(store);
    let current = bytes(&fixture.live(STORE));
    assert_ne!(current, original);
    fixture.restore(recovery.path()).unwrap();
    let recovered = recovery.path().join("secret-chats");
    assert_eq!(bytes(&recovered.join(format!("{LABEL}{STORE}"))), original);
    for (suffix, expected) in sidecars {
        assert_eq!(bytes(&recovered.join(format!("{LABEL}{suffix}"))), expected);
    }
    assert!(!recovered.join(format!("{LABEL}.store.key")).exists());
    assert_eq!(bytes(&fixture.live(STORE)), current);

    // The operator supplies the retained key separately; recovery never exports it.
    // A raw encrypted-store open is insufficient when the restored receipt still
    // requires its checksum-bound legacy backups at the application boundary.
    private_fixture_write(
        &recovered.join(format!("{LABEL}.store.key")),
        &bytes(&fixture.live(".store.key")),
    );
    let reopened = open_store_with_legacy(recovery.path(), LABEL, &binding(), None, false)
        .expect("A restored snapshot must reopen through the application migration boundary")
        .expect("The restored encrypted store must remain present");
    assert_eq!(
        serde_json::to_value(reopened.load().unwrap().unwrap()).unwrap(),
        serde_json::to_value(state).unwrap(),
    );
}

#[test]
fn snapshot_restore_preserves_pending_consumer_and_native_history() {
    let source = json!({
        "chats":{"13":{
            "id":13,"access_hash":31,"peer_user_id":43,"is_outbound":true,
            "state":"ready","key":lowercase_hex(&[0x5a;256]),
            "in_seq_no":0,"out_seq_no":0
        }},
        "in":{},"out":{},"settings":{}
    });
    let (root, _) = fixture(&source);
    let custody = root.path().join("secret-chats");
    let fixture = V2 { root, custody };
    private_fixture_write(
        &fixture.live("-history.json"),
        br#"{"13":[{"message_id":321,"text":"retained native history"}]}"#,
    );
    let store = fixture.open(false).unwrap().unwrap();
    let expected_state = serde_json::to_value(store.load().unwrap().unwrap()).unwrap();
    drop(store);
    for entry in fs::read_dir(fixture.snapshot()).unwrap() {
        clear_readonly(&entry.unwrap().path());
    }
    fs::remove_dir_all(fixture.snapshot()).unwrap();

    // This input is pending at the snapshot boundary, before apply_upgrade imports it.
    let consumer = serde_json::to_vec(&json!({
        "version":1,"chats":{"13":{"0":{
            "seq_no":0,"committed_at":1700000000,
            "message":{"message_id":501,"text":"pending consumer history",
                "can_be_saved":true,"self_destructs_after_seconds":0},
            "media_reference":null
        }}}
    }))
    .unwrap();
    private_fixture_write(&fixture.live("-consumer.json"), &consumer);
    drop(fixture.open(false).unwrap().unwrap());
    let captured_receipt: Value =
        serde_json::from_slice(&bytes(&fixture.snapshot().join(".migration.json"))).unwrap();
    assert!(
        captured_receipt["sha256"]
            .get(format!("{LABEL}-consumer.json"))
            .is_none()
    );
    let live_ciphertext = bytes(&fixture.live(STORE));
    let captured_ciphertext = bytes(&fixture.snapshot().join(STORE));
    let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
    fixture.restore(recovery.path()).unwrap();
    let recovered = recovery.path().join("secret-chats");
    assert!(!recovered.join(format!("{LABEL}.store.key")).exists());
    private_fixture_write(
        &recovered.join(format!("{LABEL}.store.key")),
        &bytes(&fixture.live(".store.key")),
    );
    let store = open_store_with_legacy(recovery.path(), LABEL, &binding(), None, false)
        .expect("Recovery must preserve the pending consumer input needed by application reopen")
        .unwrap();
    assert_eq!(
        serde_json::to_value(store.load().unwrap().unwrap()).unwrap(),
        expected_state
    );
    drop(store);
    let history_path = recovered.join(format!("{LABEL}.history.v1.json"));
    let history: Value = serde_json::from_slice(&bytes(&history_path)).unwrap();
    let mut ids: Vec<_> = history["13"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_i64().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![321, 501]);
    let before_reopen = [
        STORE,
        ".history.v1.json",
        ".media.v1.json",
        ".archive.v1.json",
        ".migration.json",
    ]
    .map(|suffix| (suffix, bytes(&recovered.join(format!("{LABEL}{suffix}")))));
    drop(open_store_with_legacy(recovery.path(), LABEL, &binding(), None, false).unwrap());
    for (suffix, before) in before_reopen {
        assert_eq!(bytes(&recovered.join(format!("{LABEL}{suffix}"))), before);
    }
    assert_eq!(bytes(&fixture.live(STORE)), live_ciphertext);
    assert_eq!(bytes(&fixture.snapshot().join(STORE)), captured_ciphertext);
    assert_eq!(bytes(&fixture.live("-consumer.json")), consumer);
}

#[test]
fn snapshot_restore_without_legacy_receipt_reopens_in_one_call() {
    let fixture = V2::existing();
    let original = bytes(&fixture.live(STORE));
    drop(fixture.open(false).unwrap().unwrap());
    assert!(!fixture.snapshot().join(".migration.json").exists());
    let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
    fixture.restore(recovery.path()).unwrap();
    supply_recovery_key(&fixture, recovery.path(), LABEL);
    let store = open_store_with_legacy(recovery.path(), LABEL, &binding(), None, false)
        .unwrap()
        .unwrap();
    assert!(store.load().unwrap().unwrap().chats.is_empty());
    drop(store);
    assert_eq!(
        bytes(
            &recovery
                .path()
                .join("secret-chats")
                .join(format!("{LABEL}{STORE}"))
        ),
        original
    );
    assert_eq!(bytes(&fixture.live(STORE)), original);
    assert!(
        !recovery
            .path()
            .join("secret-chats")
            .join("legacy-backups")
            .exists()
    );
}

#[test]
fn snapshot_restore_preserves_original_backup_names_after_label_rename() {
    let fixture = imported_v2_fixture(false);
    drop(fixture.open(false).unwrap().unwrap());
    let saved: Value = serde_json::from_slice(&bytes(&fixture.live(".migration.json"))).unwrap();
    let backup = saved["backup"].as_str().unwrap();
    let renamed = "renamed";
    for entry in fs::read_dir(&fixture.custody).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let Some(suffix) = name.to_str().unwrap().strip_prefix(LABEL) else {
            continue;
        };
        assert!(entry.file_type().unwrap().is_file());
        fs::rename(
            entry.path(),
            fixture.custody.join(format!("{renamed}{suffix}")),
        )
        .unwrap();
    }
    let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
    let before = tree_fingerprint(&fixture.custody);
    restore_pre_upgrade_v2_snapshot(fixture.root.path(), renamed, &binding(), recovery.path())
        .unwrap();
    let recovered = recovery.path().join("secret-chats");
    assert_eq!(
        bytes(&recovered.join(format!("{renamed}.migration.json"))),
        bytes(&fixture.custody.join(format!("{renamed}.migration.json")))
    );
    let retained = recovered.join("legacy-backups").join(backup);
    for (name, expected) in saved["sha256"].as_object().unwrap() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            lowercase_hex(&Sha256::digest(bytes(&retained.join(name)))),
            expected.as_str().unwrap()
        );
        assert!(
            fs::metadata(retained.join(name))
                .unwrap()
                .permissions()
                .readonly()
        );
    }
    assert!(retained.join(LABEL).exists());
    assert!(!retained.join(renamed).exists());
    supply_recovery_key(&fixture, recovery.path(), renamed);
    drop(
        open_store_with_legacy(recovery.path(), renamed, &binding(), None, false)
            .unwrap()
            .unwrap(),
    );
    assert_eq!(tree_fingerprint(&fixture.custody), before);
}

#[test]
fn snapshot_restore_refuses_missing_tampered_or_aliased_legacy_backups_before_publication() {
    for problem in ["missing", "tampered", "hard link"] {
        let fixture = imported_v2_fixture(false);
        drop(fixture.open(false).unwrap().unwrap());
        let saved: Value =
            serde_json::from_slice(&bytes(&fixture.live(".migration.json"))).unwrap();
        let source = fixture
            .custody
            .join("legacy-backups")
            .join(saved["backup"].as_str().unwrap())
            .join(LABEL);
        match problem {
            "missing" => {
                clear_readonly(&source);
                fs::remove_file(&source).unwrap();
            }
            "tampered" => {
                clear_readonly(&source);
                fs::write(&source, b"different retained source").unwrap();
                let mut permissions = fs::metadata(&source).unwrap().permissions();
                permissions.set_readonly(true);
                fs::set_permissions(&source, permissions).unwrap();
            }
            "hard link" => {
                fs::hard_link(&source, fixture.root.path().join("source-alias")).unwrap();
            }
            _ => unreachable!(),
        }
        let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
        let before = tree_fingerprint(fixture.root.path());
        for _ in 0..2 {
            assert!(fixture.restore(recovery.path()).is_err(), "{problem}");
            assert!(
                fs::read_dir(recovery.path()).unwrap().next().is_none(),
                "{problem}"
            );
            assert_eq!(tree_fingerprint(fixture.root.path()), before, "{problem}");
        }
    }
}

#[test]
fn snapshot_restore_uses_captured_pending_consumer_after_source_changes() {
    for pending in [false, true] {
        let fixture = imported_v2_fixture(pending);
        let captured = pending.then(|| bytes(&fixture.live("-consumer.json")));
        drop(fixture.open(false).unwrap().unwrap());
        let manifest: Value =
            serde_json::from_slice(&bytes(&fixture.snapshot().join("receipt.json"))).unwrap();
        assert_eq!(manifest["inventory"]["version"], 2);
        assert_eq!(
            manifest["inventory"]["files"]
                .get("-consumer.json")
                .is_some(),
            pending
        );
        private_fixture_write(&fixture.live("-consumer.json"), &pending_consumer(502));
        let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
        let before = tree_fingerprint(&fixture.custody);
        fixture.restore(recovery.path()).unwrap();
        let recovered = recovery.path().join("secret-chats");
        let consumer_path = recovered.join(format!("{LABEL}-consumer.json"));
        if let Some(captured) = captured {
            assert_eq!(bytes(&consumer_path), captured);
        } else {
            assert!(!consumer_path.exists());
        }
        supply_recovery_key(&fixture, recovery.path(), LABEL);
        drop(
            open_store_with_legacy(recovery.path(), LABEL, &binding(), None, false)
                .unwrap()
                .unwrap(),
        );
        let history: Value =
            serde_json::from_slice(&bytes(&recovered.join(format!("{LABEL}.history.v1.json"))))
                .unwrap();
        let mut ids: Vec<_> = history["13"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["message_id"].as_i64().unwrap())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, if pending { vec![321, 501] } else { vec![321] });
        assert_eq!(tree_fingerprint(&fixture.custody), before);
    }
}
