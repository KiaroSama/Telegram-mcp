use super::*;
use grammers_secret_chat::{
    binding_migration::LegacyAuthorizationBinding,
    chat::{Chat, ChatState, Envelope},
    crypto::SharedKey,
    enums::{DecryptedMessageAction, DecryptedMessageLayer as WrappedMessage},
    storage::{FileStorage, SecretRecord, State, StoreMode},
    types::{DecryptedMessageLayer, DecryptedMessageService},
};
use grammers_tl_types::Serializable;
use telegram_mcp::secret::{open_store_with_legacy, restore_pre_upgrade_v2_snapshot};

const STORE: &str = ".v1.enc";
const KEY: [u8; 32] = [71; 32];

struct V2 {
    root: tempfile::TempDir,
    custody: std::path::PathBuf,
}

impl V2 {
    fn empty() -> Self {
        let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let custody = root.path().join("secret-chats");
        fs::create_dir(&custody).unwrap();
        Self { root, custody }
    }

    fn existing() -> Self {
        let fixture = Self::empty();
        private_fixture_write(&fixture.live(".store.key"), &KEY);
        drop(EncryptedIngressStorage::open(fixture.live(STORE), KEY, binding(), 64 << 20).unwrap());
        fixture
    }

    fn snapshot_candidate_dir(&self) {
        let path = self.snapshot();
        fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    fn live(&self, suffix: &str) -> std::path::PathBuf {
        self.custody.join(format!("{LABEL}{suffix}"))
    }

    fn snapshot(&self) -> std::path::PathBuf {
        self.custody
            .join(format!("upgrade-v080-{}", binding().digest()))
    }

    fn open(&self, create: bool) -> anyhow::Result<Option<EncryptedIngressStorage>> {
        open_store_with_legacy(self.root.path(), LABEL, &binding(), None, create)
    }

    fn restore(&self, root: &Path) -> anyhow::Result<()> {
        restore_pre_upgrade_v2_snapshot(self.root.path(), LABEL, &binding(), root)
    }
}

fn bytes(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn lowercase_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn private_fixture_write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    clear_readonly(path);
}

fn clear_readonly(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = fs::metadata(path).unwrap().permissions();
        p.set_mode(0o600);
        fs::set_permissions(path, p).unwrap();
    }
    #[cfg(windows)]
    {
        let mut p = fs::metadata(path).unwrap().permissions();
        p.set_readonly(false);
        fs::set_permissions(path, p).unwrap();
    }
}

fn pending_consumer(message_id: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "version":1,"chats":{"13":{"0":{
            "seq_no":0,"committed_at":1700000000,
            "message":{"message_id":message_id,"text":"pending consumer history",
                "can_be_saved":true,"self_destructs_after_seconds":0},
            "media_reference":null
        }}}
    }))
    .unwrap()
}

fn imported_v2_fixture(pending: bool) -> V2 {
    let (root, _) = fixture(&json!({
        "chats":{"13":{
            "id":13,"access_hash":31,"peer_user_id":43,"is_outbound":true,
            "state":"ready","key":lowercase_hex(&[0x5a;256]),
            "in_seq_no":0,"out_seq_no":0
        }},
        "in":{},"out":{},"settings":{}
    }));
    let custody = root.path().join("secret-chats");
    let fixture = V2 { root, custody };
    private_fixture_write(
        &fixture.live("-history.json"),
        br#"{"13":[{"message_id":321,"text":"retained native history"}]}"#,
    );
    drop(fixture.open(false).unwrap().unwrap());
    for entry in fs::read_dir(fixture.snapshot()).unwrap() {
        clear_readonly(&entry.unwrap().path());
    }
    fs::remove_dir_all(fixture.snapshot()).unwrap();
    if pending {
        private_fixture_write(&fixture.live("-consumer.json"), &pending_consumer(501));
    }
    fixture
}

fn supply_recovery_key(fixture: &V2, recovery: &Path, label: &str) {
    let target = recovery
        .join("secret-chats")
        .join(format!("{label}.store.key"));
    assert!(
        !target.exists(),
        "Snapshot recovery must never copy the storage key"
    );
    private_fixture_write(
        &target,
        &bytes(&fixture.custody.join(format!("{label}.store.key"))),
    );
}

fn tree_fingerprint(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (Option<String>, bool)> {
    use sha2::{Digest, Sha256};
    fn visit(
        base: &Path,
        path: &Path,
        result: &mut std::collections::BTreeMap<std::path::PathBuf, (Option<String>, bool)>,
    ) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".lock"))
            {
                continue;
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            assert!(!metadata.file_type().is_symlink());
            let digest = if metadata.is_dir() {
                visit(base, &path, result);
                None
            } else {
                assert!(metadata.is_file());
                Some(lowercase_hex(&Sha256::digest(bytes(&path))))
            };
            result.insert(
                path.strip_prefix(base).unwrap().to_owned(),
                (digest, metadata.permissions().readonly()),
            );
        }
    }
    let mut result = std::collections::BTreeMap::new();
    visit(root, root, &mut result);
    result
}

fn install_version_one_manifest(fixture: &V2, prepared_only: bool) {
    use hmac::{Hmac, KeyInit, Mac};
    #[derive(serde::Serialize)]
    struct VersionOneInventory {
        version: u32,
        authorization: String,
        kind: String,
        source_generation: Option<String>,
        files: std::collections::BTreeMap<String, String>,
    }
    #[derive(serde::Serialize)]
    struct VersionOneReceipt {
        inventory: VersionOneInventory,
        mac: Vec<u8>,
    }
    let path = fixture.snapshot();
    let saved: Value = serde_json::from_slice(&bytes(&path.join("receipt.json"))).unwrap();
    let mut files: std::collections::BTreeMap<String, String> =
        serde_json::from_value(saved["inventory"]["files"].clone()).unwrap();
    files.remove("-consumer.json");
    let pending = path.join("-consumer.json");
    if pending.exists() {
        clear_readonly(&pending);
        fs::remove_file(pending).unwrap();
    }
    let inventory = VersionOneInventory {
        version: 1,
        authorization: binding().digest(),
        kind: "snapshot".into(),
        source_generation: files.get(STORE).cloned(),
        files,
    };
    let key = bytes(&fixture.live(".store.key"));
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key).unwrap();
    mac.update(b"telegram-mcp/custody-upgrade/v080\0");
    mac.update(&serde_json::to_vec(&inventory).unwrap());
    let manifest = serde_json::to_vec(&VersionOneReceipt {
        inventory,
        mac: mac.finalize().into_bytes().to_vec(),
    })
    .unwrap();
    for name in ["prepared.json", "receipt.json"] {
        let target = path.join(name);
        clear_readonly(&target);
        fs::write(&target, &manifest).unwrap();
        let mut permissions = fs::metadata(&target).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(target, permissions).unwrap();
    }
    if prepared_only {
        let receipt = path.join("receipt.json");
        clear_readonly(&receipt);
        fs::remove_file(receipt).unwrap();
    }
}

impl Drop for V2 {
    fn drop(&mut self) {
        fn writable_owned_files(directory: &Path) {
            let Ok(entries) = fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if metadata.file_type().is_symlink() {
                    continue;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        continue;
                    }
                }
                if metadata.is_dir() {
                    writable_owned_files(&entry.path());
                } else if metadata.is_file() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ =
                            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
                    }
                    #[cfg(windows)]
                    {
                        let mut permissions = metadata.permissions();
                        permissions.set_readonly(false);
                        let _ = fs::set_permissions(entry.path(), permissions);
                    }
                }
            }
        }
        // Recovery now includes readonly backup files in nested fixture directories.
        // Only this temporary fixture is owned; never follow its link candidates.
        writable_owned_files(self.root.path());
    }
}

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
fn version_one_snapshots_and_unchanged_preparations_remain_recoverable() {
    let legacy =
        LegacyAuthorizationBinding::from_session_parts(17, 123, 2, "migration-test").unwrap();
    for (prepared_only, stale_receipt) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let fixture = imported_v2_fixture(false);
        if stale_receipt {
            let path = fixture.live(".migration.json");
            let mut saved: Value = serde_json::from_slice(&bytes(&path)).unwrap();
            saved["authorization"] = json!(legacy.fingerprint());
            private_fixture_write(&path, &serde_json::to_vec(&saved).unwrap());
        }
        let open = |root: &Path| {
            open_store_with_legacy(
                root,
                LABEL,
                &binding(),
                stale_receipt.then_some(&legacy),
                false,
            )
        };
        drop(open(fixture.root.path()).unwrap().unwrap());
        install_version_one_manifest(&fixture, prepared_only);
        let prepared = bytes(&fixture.snapshot().join("prepared.json"));
        let original = bytes(&fixture.live(STORE));
        let captured_receipt = bytes(&fixture.snapshot().join(".migration.json"));
        if prepared_only {
            // A real interrupted preparation still has the captured receipt. The
            // successful fixture setup above already normalized the live copy.
            private_fixture_write(&fixture.live(".migration.json"), &captured_receipt);
            drop(open(fixture.root.path()).unwrap().unwrap());
            assert_eq!(bytes(&fixture.live(STORE)), original);
        }
        let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
        fixture.restore(recovery.path()).unwrap();
        assert_eq!(
            bytes(
                &recovery
                    .path()
                    .join("secret-chats")
                    .join(format!("{LABEL}.migration.json"))
            ),
            captured_receipt
        );
        supply_recovery_key(&fixture, recovery.path(), LABEL);
        drop(open(recovery.path()).unwrap().unwrap());
        assert_eq!(bytes(&fixture.snapshot().join("prepared.json")), prepared);
        assert_eq!(bytes(&fixture.snapshot().join("receipt.json")), prepared);
        assert_eq!(bytes(&fixture.live(STORE)), original);
    }
}

#[test]
fn version_one_snapshots_refuse_uncaptured_consumer_recovery() {
    for indication in [
        "live source",
        "later receipt",
        "unfinished preparation",
        "unfinished preparation with retained input only",
    ] {
        let fixture = imported_v2_fixture(indication != "unfinished preparation");
        drop(fixture.open(false).unwrap().unwrap());
        let unfinished = indication.starts_with("unfinished preparation");
        install_version_one_manifest(&fixture, unfinished);
        if indication == "later receipt" {
            fs::remove_file(fixture.live("-consumer.json")).unwrap();
        } else if indication == "unfinished preparation" {
            private_fixture_write(&fixture.live("-consumer.json"), &pending_consumer(501));
        } else if unfinished {
            // Model an import interrupted after retaining the consumer backup but
            // before publishing native sidecars or the updated migration receipt.
            fs::remove_file(fixture.live("-consumer.json")).unwrap();
            for suffix in [
                ".history.v1.json",
                ".media.v1.json",
                ".archive.v1.json",
                ".migration.json",
            ] {
                let captured = fixture.snapshot().join(suffix);
                let live = fixture.live(suffix);
                if captured.is_file() {
                    private_fixture_write(&live, &bytes(&captured));
                } else if live.is_file() {
                    fs::remove_file(live).unwrap();
                }
            }
        }
        let recovery = tempfile::tempdir_in(fixture.root.path()).unwrap();
        let before = tree_fingerprint(fixture.root.path());
        if unfinished {
            assert!(
                fixture.open(false).is_err(),
                "An old prepared plan must not omit a now-pending input"
            );
        } else {
            let error = fixture.restore(recovery.path()).expect_err(
                "An old snapshot cannot recover a consumer input it never authenticated",
            );
            assert!(
                format!("{error:#}")
                    .to_ascii_lowercase()
                    .contains("incomplete")
            );
        }
        assert!(fs::read_dir(recovery.path()).unwrap().next().is_none());
        assert_eq!(
            tree_fingerprint(fixture.root.path()),
            before,
            "{indication}"
        );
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

fn gap() -> Envelope {
    Envelope {
        body: WrappedMessage::from(DecryptedMessageLayer {
            random_bytes: vec![0x5a; 15],
            layer: 73,
            in_seq_no: 1,
            out_seq_no: 4,
            message: DecryptedMessageService {
                random_id: 22,
                action: DecryptedMessageAction::Noop,
            }
            .into(),
        })
        .to_bytes(),
        file: None,
        date: 1,
    }
}

fn polyglot_state(auth: String, two_keys: bool, provenance: bool) -> State {
    let mut state = State::empty(auth).unwrap();
    state.mode = StoreMode::Ingress;
    let mut chat = Chat::new(13, 31, 43, true, ChatState::Ready);
    let current = SharedKey::from_slice(&[0x5a; 256]).unwrap();
    if two_keys {
        chat.previous_key = Some(SharedKey::from_slice(&[0x6a; 256]).unwrap());
    }
    if provenance {
        chat.gap_key_fingerprints.insert(2, current.fingerprint());
    }
    chat.key = Some(current);
    chat.gaps.insert(2, gap());
    state.chats.insert(chat.id, chat);
    state
}

fn write_historical(fixture: &V2, state: &State) {
    use aes_gcm::{
        Aes256Gcm, KeyInit, Nonce,
        aead::{Aead, Payload},
    };
    let nonce = [37; 12];
    let aad = [b"KIARO-INGRESS-RUST-1\0", state.authorization.as_bytes()].concat();
    let ciphertext = Aes256Gcm::new_from_slice(&KEY)
        .unwrap()
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &serde_json::to_vec(state).unwrap(),
                aad: &aad,
            },
        )
        .unwrap();
    let mut outer = State::empty(state.authorization.clone()).unwrap();
    outer.mode = StoreMode::Ingress;
    outer.private_records.insert(
        "aead/ingress-v1".into(),
        SecretRecord::new([nonce.as_slice(), ciphertext.as_slice()].concat()),
    );
    FileStorage::open(fixture.live(STORE))
        .unwrap()
        .commit(&outer)
        .unwrap();
    private_fixture_write(&fixture.live(".store.key"), &KEY);
}

#[test]
fn two_key_buffered_gaps_require_authenticated_provenance_in_v1_and_v2() {
    let legacy =
        LegacyAuthorizationBinding::from_session_parts(17, 123, 2, "migration-test").unwrap();
    for v1 in [false, true] {
        for (two, provenance) in [(false, false), (true, true), (true, false)] {
            let fixture = V2::empty();
            let auth = if v1 {
                legacy.fingerprint()
            } else {
                binding().digest()
            };
            let state = polyglot_state(auth, two, provenance);
            assert_eq!(state.validate().is_err(), two && !provenance);
            write_historical(&fixture, &state);
            let before = bytes(&fixture.live(STORE));
            let result = open_store_with_legacy(
                fixture.root.path(),
                LABEL,
                &binding(),
                v1.then_some(&legacy),
                false,
            );
            if two && !provenance {
                let error = result.err().unwrap();
                assert!(format!("{error:#}").contains("provenance"));
                assert_eq!(bytes(&fixture.live(STORE)), before);
                assert!(!fixture.snapshot().exists());
                assert!(!fixture.custody.join("legacy-backups").exists());
            } else {
                assert!(
                    result.unwrap().unwrap().load().unwrap().unwrap().chats[&13]
                        .gaps
                        .contains_key(&2)
                );
            }
        }
    }
}

#[test]
fn plaintext_two_key_buffered_gap_refuses_before_key_or_receipt() {
    for two in [false, true] {
        let state = polyglot_state(binding().digest(), two, false);
        let chat = &state.chats[&13];
        let mut row = json!({"id":13,"access_hash":31,"peer_user_id":43,"is_outbound":true,"state":"ready","key":lowercase_hex(&[0x5a;256]),"in_seq_no":0,"out_seq_no":0});
        if two {
            row["previous_key"] = json!(lowercase_hex(&[0x6a; 256]));
        }
        let source = json!({"chats":{"13":row},"in":{"13":[{"seq_no":2,"body":lowercase_hex(&chat.gaps[&2].body)}]},"out":{},"settings":{}});
        let (root, before) = fixture(&source);
        let result = migrate_legacy(root.path(), LABEL, &binding());
        assert_eq!(
            result.is_err(),
            two,
            "{result:?}",
            result = result.as_ref().err()
        );
        if two {
            let directory = root.path().join("secret-chats");
            assert_eq!(bytes(&directory.join(LABEL)), before);
            assert!(!directory.join(format!("{LABEL}.store.key")).exists());
            assert!(!directory.join(format!("{LABEL}.migration.json")).exists());
        }
    }
}
