//! Deferred secret backend custody: synthetic local records, never Telegram I/O.
use base64::Engine;
use grammers_session::{Session, SessionData, types::UpdateState};
use numera_telegram_mcp::{
    session::{
        PersistentSession, check_deferred_custody, check_deferred_custody_with_config,
        wire::{serialize_dc_options, serialize_peer_infos, serialize_updates_state},
    },
    state::State,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

#[path = "rust_secret_custody/authorization.rs"]
mod authorization;

#[test]
fn custody_upgrade_status_contains_only_redacted_contract_fields() {
    use numera_telegram_mcp::secret::{CustodyUpgrade, CustodyUpgradeRefusal};

    let error = anyhow::anyhow!("private/state.key sha256=deadbeef fingerprint=12345")
        .context(CustodyUpgradeRefusal::SnapshotUnverified);
    for (upgrade, state, snapshot, reason) in [
        (
            CustodyUpgrade::NotApplicable,
            "not_applicable",
            "none",
            Value::Null,
        ),
        (
            CustodyUpgrade::Ready { snapshot: true },
            "ready",
            "verified",
            Value::Null,
        ),
        (CustodyUpgrade::Fresh, "fresh", "none", Value::Null),
        (
            CustodyUpgrade::blocked(&error),
            "blocked",
            "none",
            json!("snapshot_unverified"),
        ),
    ] {
        assert_eq!(
            upgrade.json(),
            json!({
                "backend_crate":"grammers-secret-chat", "backend_version":grammers_secret_chat::VERSION,
                "state":state, "snapshot":snapshot, "reason":reason,
            })
        );
    }
}
#[cfg(windows)]
#[path = "common/windows_acl.rs"]
mod windows_acl;

struct Fixture {
    _temporary: tempfile::TempDir,
    state: Arc<State>,
}
#[test]
fn history_keeps_the_newest_500_distinct_eligible_rows_per_chat() {
    use numera_telegram_mcp::secret::SecretHistory;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("work.history.v1.json");
    let mut rows: Vec<_> = (1..=501)
        .map(|id| json!({"message_id":id,"date":id}))
        .collect();
    rows.push(json!({"message_id":501,"date":502}));
    rows.push(json!({"message_id":502,"can_be_saved":false,"date":503}));
    rows.push(json!({"message_id":503,"self_destructs_after_seconds":3,"date":504}));
    std::fs::write(
        &path,
        json!({"10":rows,"11":[{"message_id":1}]}).to_string(),
    )
    .unwrap();
    let history = SecretHistory::open(dir.path(), "work", &Default::default()).unwrap();
    assert_eq!(
        history
            .read(10, 3)
            .unwrap()
            .iter()
            .map(|r| r["message_id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [499, 500, 501]
    );
    assert_eq!(history.read(10, 1000).unwrap().len(), 500);
    assert_eq!(history.read(11, 30).unwrap().len(), 1);
    history
        .append(10, json!({"message_id":504,"date":505}), None)
        .unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(stored["10"].as_array().unwrap().len(), 500);
    assert_eq!(stored["10"][0]["message_id"], 3);
    assert!(
        SecretHistory::open(dir.path(), "other", &Default::default())
            .unwrap()
            .read(10, 500)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn history_retention_preserves_leap_second_order_across_reopen() {
    use numera_telegram_mcp::secret::SecretHistory;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("work.history.v1.json");
    let leap = json!({
        "message_id": 2,
        "date": "2016-12-31T23:59:60.100+00:00",
        "text": "Retain the later historical message",
    });
    let mut rows = vec![
        json!({"message_id":1,"date":"2017-01-01T03:29:59.900+03:30"}),
        leap.clone(),
    ];
    rows.extend((3..=501).map(|id| json!({"message_id":id,"date":"2017-01-01T00:00:00+00:00"})));
    std::fs::write(&path, json!({"10":rows}).to_string()).unwrap();

    let history = SecretHistory::open(dir.path(), "work", &Default::default()).unwrap();
    let retained = history.read(10, usize::MAX).unwrap();
    assert_eq!(retained.len(), 500);
    assert_eq!(
        retained.first(),
        Some(&leap),
        "A leap-second row is later than every fraction of the preceding second"
    );
    assert!(retained.iter().all(|row| row["message_id"] != 1));
    let saved = std::fs::read(&path).unwrap();
    let persisted: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(persisted["10"], json!(retained));
    drop(history);

    for _ in 0..2 {
        let reopened = SecretHistory::open(dir.path(), "work", &Default::default()).unwrap();
        assert_eq!(reopened.read(10, usize::MAX).unwrap(), retained);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
}

#[test]
fn history_search_orders_normalized_dates_before_applying_the_limit() {
    use numera_telegram_mcp::secret::SecretHistory;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("work.history.v1.json");
    std::fs::write(
        &path,
        json!({
            "10": [
                {"message_id":1,"date":"2017-01-01T03:29:59.900+03:30","text":"Needle"},
                {"message_id":2,"date":"2016-12-31T23:59:60.100+00:00","text":"needle"},
                {"message_id":3,"date":"2016-12-31T18:59:60.800-05:00","caption":"NEEDLE"},
                {"message_id":4,"date":"2017-01-01T00:00:00+00:00","text":"needle"},
                {"message_id":5,"date":"2017-01-01T00:00:00Z","text":"needle"}
            ],
            "11": [
                {"message_id":6,"date":"2016-12-31T19:00:00.010-05:00","text":"needle"},
                {"message_id":7,"date":"2017-01-02T00:00:00Z","text":"unrelated"},
                {"message_id":8,"date":"unparseable","text":"undated"}
            ],
            "12": [
                {"message_id":9,"date":"2017-1-1 3:29:60.1 +0330","text":"legacy receipt"},
                {"message_id":10,"date":"2016-12-31 23:59:59.999 UTC","text":"legacy receipt"},
                {"message_id":11,"text":"legacy receipt"}
            ]
        })
        .to_string(),
    )
    .unwrap();

    for _ in 0..2 {
        let history = SecretHistory::open(dir.path(), "work", &Default::default()).unwrap();
        let before = std::fs::read(&path).unwrap();
        for (chat, limit, expected) in [
            (Some(10), 1, vec![(10, 5)]),
            (None, 1, vec![(11, 6)]),
            (
                Some(10),
                100,
                vec![(10, 5), (10, 4), (10, 3), (10, 2), (10, 1)],
            ),
            (
                None,
                100,
                vec![(11, 6), (10, 5), (10, 4), (10, 3), (10, 2), (10, 1)],
            ),
        ] {
            let actual: Vec<_> = history
                .search(chat, "nEeDlE", limit)
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["chat_id"].as_i64().unwrap(),
                        row["message_id"].as_i64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(actual, expected, "Search scope {chat:?}, limit {limit}");
        }
        assert!(history.search(Some(99), "needle", 1).unwrap().is_empty());
        assert_eq!(
            history.search(None, "undated", 1).unwrap()[0]["message_id"],
            8
        );
        let legacy = history.search(Some(12), "legacy receipt", 3).unwrap();
        let legacy_ids: Vec<_> = legacy
            .iter()
            .map(|row| row["message_id"].as_i64().unwrap())
            .collect();
        assert_eq!(legacy_ids, [9, 10, 11]);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

fn native_snapshot(data: &SessionData) -> Value {
    let options = data.dc_options.values().cloned().collect::<Vec<_>>();
    json!({
        "home_dc": data.home_dc,
        "dc_options": serialize_dc_options(&options).unwrap(),
        "peer_infos": [],
        "updates_state": serialize_updates_state(&data.updates_state).unwrap(),
    })
}

impl Fixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let state = Arc::new(State::at(temporary.path().join("state"), Vec::new()).unwrap());
        Self {
            _temporary: temporary,
            state,
        }
    }
    fn snapshot(&self, origin: Option<&str>, qts: i32) {
        let mut data = SessionData::default();
        data.updates_state.qts = qts;
        let mut value = native_snapshot(&data);
        if let Some(origin) = origin {
            value["authorization_origin"] = json!(origin);
        }
        self.state.write_json("work.session.json", &value).unwrap();
    }
    fn directory(&self) -> std::path::PathBuf {
        let path = self.state.root().join("secret-chats");
        std::fs::create_dir_all(&path).unwrap();
        path
    }
    fn read(&self) -> Value {
        self.state
            .read_json("work.session.json", Value::Null)
            .unwrap()
    }
}

#[test]
fn configured_custody_migrates_only_for_the_bound_account() {
    let f = Fixture::new();
    let mut session = SessionData::default();
    session
        .dc_options
        .get_mut(&session.home_dc)
        .unwrap()
        .auth_key = Some([73; 256]);
    let mut native = native_snapshot(&session);
    native["authorization_origin"] = json!("legacy");
    f.state.write_json("work.session.json", &native).unwrap();
    let directory = f.directory();
    let legacy = br#"{"chats":{},"in":{},"out":{},"settings":{}}"#;
    let config = numera_telegram_mcp::account_manager::ConfigSnapshot {
        values: Default::default(),
        digest: String::new(),
        process_keys: Default::default(),
        path: f.state.root().join("test.env"),
    };
    let source = directory.join("work");
    let owner = directory.join("work.owner.json");
    std::fs::write(&source, legacy).unwrap();
    std::fs::write(&owner, br#"{"user_id":91}"#).unwrap();
    // An imported session without a verified cached self peer must not bind or publish custody.
    assert!(check_deferred_custody_with_config(&f.state, "work", &config).is_err());
    assert!(!directory.join("work.v1.enc").exists());
    assert!(!directory.join("work.migration.json").exists());
    let wrong_self = grammers_session::types::PeerInfo::User {
        id: 92,
        auth: None,
        bot: Some(false),
        is_self: Some(true),
    };
    native["peer_infos"] = serialize_peer_infos(&[wrong_self]).unwrap();
    f.state.write_json("work.session.json", &native).unwrap();
    assert!(check_deferred_custody_with_config(&f.state, "work", &config).is_err());
    assert!(!directory.join("work.v1.enc").exists());
    assert!(!directory.join("work.migration.json").exists());
    let verified_self = grammers_session::types::PeerInfo::User {
        id: 91,
        auth: None,
        bot: Some(false),
        is_self: Some(true),
    };
    native["peer_infos"] = serialize_peer_infos(&[verified_self]).unwrap();
    f.state.write_json("work.session.json", &native).unwrap();
    std::fs::write(&source, b"broken-json").unwrap();
    assert!(check_deferred_custody_with_config(&f.state, "work", &config).is_err());
    assert_eq!(std::fs::read(&source).unwrap(), b"broken-json");
    assert!(!directory.join("work.v1.enc").exists());
    std::fs::write(&source, legacy).unwrap();
    check_deferred_custody_with_config(&f.state, "work", &config).unwrap();
    assert!(directory.join("work.v1.enc").is_file());

    use grammers_client::Client;
    use grammers_mtsender::SenderPool;
    use grammers_secret_chat::{
        manager::SecretChatManager, storage::MemoryStorage, transport::GrammersTransport,
    };
    use grammers_session::storages::MemorySession;
    use numera_telegram_mcp::secret::HISTORY_HANDLER_LABEL;

    let pool = SenderPool::new(Arc::new(MemorySession::from(session)), 1);
    let manager = SecretChatManager::new(
        GrammersTransport::new(Client::new(pool.handle.clone())),
        MemoryStorage::default(),
        "ab".repeat(32),
        Default::default(),
    )
    .unwrap();
    manager
        .on_async("MessageReceived", HISTORY_HANDLER_LABEL, |_| async {
            Ok(())
        })
        .unwrap();
    manager
        .on("ServiceActionReceived", HISTORY_HANDLER_LABEL, |_| Ok(()))
        .unwrap();
    manager
        .on("ChatClosed", HISTORY_HANDLER_LABEL, |_| Ok(()))
        .unwrap();
    assert!(directory.join("work.migration.json").is_file());
    let backup = std::fs::read_dir(directory.join("legacy-backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(std::fs::read(backup.join("work")).unwrap(), legacy);
    std::fs::write(&owner, br#"{"user_id":92}"#).unwrap();
    assert!(check_deferred_custody_with_config(&f.state, "work", &config).is_err());
    #[cfg(windows)]
    for entry in std::fs::read_dir(backup).unwrap() {
        let entry = entry.unwrap();
        let original = directory.join(entry.file_name());
        let permissions = std::fs::metadata(original).unwrap().permissions();
        std::fs::set_permissions(entry.path(), permissions).unwrap();
    }
}

fn string_session() -> String {
    let mut bytes = vec![2, 149, 154, 167, 50];
    bytes.extend(443u16.to_be_bytes());
    bytes.extend([0x72; 256]);
    format!(
        "1{}",
        base64::engine::general_purpose::URL_SAFE.encode(bytes)
    )
}

#[test]
fn legacy_custody_directory_blocks_before_any_session_or_lock_is_created() {
    let f = Fixture::new();
    let directory = f.directory().join("work");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("opaque-private-state");
    let canary = [0, 255, 17, 9, 0, 34];
    std::fs::write(&path, canary).unwrap();
    let error = check_deferred_custody(&f.state, "work")
        .unwrap_err()
        .to_string();
    assert!(error.contains("existing secret-chat custody"));
    assert!(!error.contains("opaque-private-state"));
    assert_eq!(std::fs::read(path).unwrap(), canary);
    assert!(!f.state.root().join("work.session.lock").exists());
    assert!(!f.state.root().join("work.session.json").exists());
}

#[test]
fn legacy_custody_owner_record_blocks_without_parsing_or_replacing_its_bytes() {
    let f = Fixture::new();
    let path = f.directory().join("work.owner.json");
    let bytes = b"not JSON; preserve every byte\0";
    std::fs::write(&path, bytes).unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[test]
fn old_snapshot_without_origin_is_treated_as_legacy_and_left_byte_identical() {
    let f = Fixture::new();
    f.snapshot(None, 17);
    std::fs::write(f.directory().join("work"), b"legacy storage file").unwrap();
    let path = f.state.root().join("work.session.json");
    let before = std::fs::read(&path).unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn explicit_legacy_origin_and_unknown_origins_cannot_bypass_existing_custody() {
    for origin in ["legacy", "unknown", ""] {
        let f = Fixture::new();
        f.snapshot(Some(origin), 0);
        std::fs::create_dir(f.directory().join("work")).unwrap();
        assert!(check_deferred_custody(&f.state, "work").is_err());
    }
}

#[test]
fn fresh_native_origin_is_allowed_without_touching_the_old_store() {
    let f = Fixture::new();
    f.snapshot(Some("native"), 0);
    let path = f.directory().join("work");
    std::fs::write(&path, b"old-key-canary").unwrap();
    check_deferred_custody(&f.state, "work").unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"old-key-canary");
}

#[test]
fn nonzero_qts_alone_does_not_claim_a_secret_chat_exists() {
    for origin in [None, Some("legacy"), Some("native")] {
        let f = Fixture::new();
        f.snapshot(origin, 999);
        check_deferred_custody(&f.state, "work").unwrap();
    }
}

#[test]
fn other_account_custody_does_not_block_an_unrelated_label() {
    let f = Fixture::new();
    std::fs::write(f.directory().join("other"), b"other-account-state").unwrap();
    check_deferred_custody(&f.state, "work").unwrap();
}

#[test]
fn empty_regular_custody_parent_is_allowed_without_creating_an_account_store() {
    let f = Fixture::new();
    let directory = f.directory();
    check_deferred_custody(&f.state, "work").unwrap();
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 0);
}

#[test]
fn malformed_native_record_refuses_instead_of_resetting_or_adopting_custody() {
    let f = Fixture::new();
    let path = f.state.root().join("work.session.json");
    let bytes = b"{invalid-native-json";
    std::fs::write(&path, bytes).unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}

#[test]
fn a_regular_file_at_the_custody_parent_fails_closed() {
    let f = Fixture::new();
    let path = f.state.root().join("secret-chats");
    std::fs::write(&path, b"opaque-owner-data").unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"opaque-owner-data");
}

fn directory_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Could not construct a directory junction fixture"
        );
    }
}

#[test]
fn redirected_parent_is_not_followed_even_when_its_target_has_no_account_data() {
    let f = Fixture::new();
    let target = f._temporary.path().join("redirected");
    std::fs::create_dir(&target).unwrap();
    directory_link(&f.state.root().join("secret-chats"), &target);
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read_dir(target).unwrap().count(), 0);
}

#[test]
fn dangling_parent_link_cannot_turn_a_custody_error_into_missing_children() {
    let f = Fixture::new();
    let target = f._temporary.path().join("removed");
    std::fs::create_dir(&target).unwrap();
    directory_link(&f.state.root().join("secret-chats"), &target);
    std::fs::remove_dir(target).unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
}

#[test]
fn linked_account_store_is_treated_as_existing_custody() {
    let f = Fixture::new();
    let target = f._temporary.path().join("external-store");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("canary"), b"untouched").unwrap();
    directory_link(&f.directory().join("work"), &target);
    assert!(check_deferred_custody(&f.state, "work").is_err());
    assert_eq!(std::fs::read(target.join("canary")).unwrap(), b"untouched");
}

#[test]
fn unreadable_custody_metadata_refuses_without_changing_permissions() {
    let f = Fixture::new();
    let directory = f.directory();
    std::fs::write(directory.join("work"), b"unreadable-canary").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let original = std::fs::metadata(&directory).unwrap().permissions();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o0)).unwrap();
        let result = check_deferred_custody(&f.state, "work");
        let mode = std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&directory, original).unwrap();
        assert!(result.is_err());
        assert_eq!(mode, 0);
    }
    #[cfg(windows)]
    {
        // The deny includes READ_CONTROL: restoring by reopening the path
        // would itself be denied. Keep the original handle until restoration.
        let mut denied = windows_acl::ReadDenied::new(&directory).unwrap();
        let before = denied.current_acl().unwrap();
        assert_eq!(
            std::fs::read_dir(&directory).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let result = check_deferred_custody(&f.state, "work");
        let after = denied.current_acl().unwrap();
        let access = std::fs::read_dir(&directory);
        denied.restore().unwrap();
        assert_eq!(before, after, "Custody inspection changed its DACL");
        assert_eq!(
            access.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(result.is_err());
        assert_eq!(denied.current_acl().unwrap(), denied.original_acl());
    }
    assert_eq!(
        std::fs::read(directory.join("work")).unwrap(),
        b"unreadable-canary"
    );
}

#[tokio::test]
async fn successful_string_import_persists_legacy_origin_across_reopen_and_checkpoint() {
    let f = Fixture::new();
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    session.import_string_session(&string_session()).unwrap();
    assert_eq!(f.read()["authorization_origin"], "legacy");
    drop(session);
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    session
        .set_update_state(UpdateState::Primary {
            pts: 9,
            date: 10,
            seq: 11,
        })
        .await
        .unwrap();
    assert_eq!(f.read()["authorization_origin"], "legacy");
    assert_eq!(
        session.dc_option(2).unwrap().unwrap().auth_key,
        Some([0x72; 256])
    );
    std::fs::write(f.directory().join("work"), b"now-detected").unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
}

#[tokio::test]
async fn failed_import_rolls_origin_back_before_the_next_successful_persistence() {
    let f = Fixture::new();
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    session.set_home_dc_id(2).await.unwrap();
    let path = f.state.root().join("work.session.json");
    let saved = f.state.root().join("saved-snapshot");
    std::fs::rename(&path, &saved).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(session.import_string_session(&string_session()).is_err());
    assert!(session.dc_option(2).unwrap().unwrap().auth_key.is_none());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(saved, &path).unwrap();
    session.set_home_dc_id(3).await.unwrap();
    assert_eq!(f.read()["authorization_origin"], "native");
}

#[tokio::test]
async fn old_snapshot_reopens_with_legacy_origin_and_primary_checkpoints_preserve_qts() {
    let f = Fixture::new();
    f.snapshot(None, 17);
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    session
        .set_update_state(UpdateState::Primary {
            pts: 20,
            date: 21,
            seq: 22,
        })
        .await
        .unwrap();
    session
        .set_update_state(UpdateState::Channel { id: 7, pts: 30 })
        .await
        .unwrap();
    assert_eq!(session.updates_state().await.unwrap().qts, 17);
    assert_eq!(f.read()["authorization_origin"], "legacy");
}

#[tokio::test]
async fn fresh_native_session_persistence_keeps_native_origin_with_synthetic_authorization() {
    let f = Fixture::new();
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    let mut option = session.dc_option(2).unwrap().unwrap();
    option.auth_key = Some([0x43; 256]);
    session.set_dc_option(&option).await.unwrap();
    assert_eq!(f.read()["authorization_origin"], "native");
    std::fs::write(f.directory().join("work"), b"legacy-store-unchanged").unwrap();
    check_deferred_custody(&f.state, "work").unwrap();
}

#[test]
fn sqlite_import_persists_legacy_origin_and_preserves_the_source_database() {
    let f = Fixture::new();
    // macOS exposes its temporary root through /var -> /private/var. Resolve
    // the owned fixture root before exercising the importer's symlink guard.
    let path = f
        ._temporary
        .path()
        .canonicalize()
        .unwrap()
        .join("legacy.session");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE version(version integer primary key);INSERT INTO version VALUES(7);CREATE TABLE sessions(dc_id integer primary key,server_address text,port integer,auth_key blob,takeout_id integer);CREATE TABLE entities(id integer primary key,hash integer not null,username text,phone integer,name text,date integer);CREATE TABLE sent_files(md5_digest blob,file_size integer,type integer,id integer,hash integer,primary key(md5_digest,file_size,type));CREATE TABLE update_state(id integer primary key,pts integer,qts integer,date integer,seq integer);").unwrap();
    db.execute(
        "INSERT INTO sessions VALUES(2,'149.154.167.50',443,?,NULL)",
        [vec![0x64u8; 256]],
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let session = PersistentSession::open(Arc::clone(&f.state), "work").unwrap();
    session.import_legacy_sqlite(&path).unwrap();
    assert_eq!(f.read()["authorization_origin"], "legacy");
    assert_eq!(std::fs::read(path).unwrap(), before);
    std::fs::write(
        f.directory().join("work.owner.json"),
        b"opaque-owner-binding",
    )
    .unwrap();
    assert!(check_deferred_custody(&f.state, "work").is_err());
}
