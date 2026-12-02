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
