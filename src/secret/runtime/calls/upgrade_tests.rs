use super::*;

fn status_fixture() -> (tempfile::TempDir, State, PathBuf, SecretHistory) {
    let temporary = tempfile::tempdir().unwrap();
    let files = temporary.path().join("files");
    let installation = temporary.path().join("installation");
    std::fs::create_dir(&files).unwrap();
    std::fs::create_dir(&installation).unwrap();
    let state =
        State::at_with_installation(temporary.path().join("state"), vec![files], installation)
            .unwrap();
    let directory = state.root().join("secret-chats");
    crate::secret::private_directory(&directory).unwrap();
    let history = SecretHistory::open(&directory, "test", &Default::default()).unwrap();
    (temporary, state, directory, history)
}

#[test]
fn backend_status_tracks_auto_save_configuration_across_reopen() {
    let (_temporary, state, directory, history) = status_fixture();
    let upgrade = crate::secret::CustodyUpgrade::Ready { snapshot: true };
    let initial = SecretRuntime::backend_status("test", &history, upgrade).unwrap();
    assert_eq!(initial["auto_save_folder"], Value::Null);
    let first = state.file_roots()[0].join("archive-one");
    let second = state.file_roots()[0].join("archive-two");

    for folder in [first, second] {
        history.set_auto_save_folder(&state, Some(&folder)).unwrap();
        let expected = folder.canonicalize().unwrap();
        let reopened = SecretHistory::open(&directory, "test", &Default::default()).unwrap();
        for source in [&history, &reopened] {
            let status = SecretRuntime::backend_status("test", source, upgrade).unwrap();
            assert_eq!(status["auto_save_folder"], json!(expected));
            assert_eq!(status["account"], "test");
            assert_eq!(status["ready"], true);
            assert_eq!(status["durable_ingress"], true);
            assert_eq!(status["custody_upgrade"]["state"], "ready");
            assert_eq!(status["custody_upgrade"]["snapshot"], "verified");
        }
    }

    history.set_auto_save_folder(&state, None).unwrap();
    let reopened = SecretHistory::open(&directory, "test", &Default::default()).unwrap();
    for source in [&history, &reopened] {
        let status = SecretRuntime::backend_status("test", source, upgrade).unwrap();
        assert_eq!(status["auto_save_folder"], Value::Null);
        assert_eq!(status["ready"], true);
    }
}

#[test]
fn backend_status_propagates_unreadable_archive_configuration() {
    let (_temporary, _state, directory, history) = status_fixture();
    std::fs::write(directory.join("test.archive.v1.json"), b"{invalid").unwrap();
    assert!(
        SecretRuntime::backend_status("test", &history, crate::secret::CustodyUpgrade::Fresh)
            .is_err()
    );
}

#[tokio::test]
async fn chat_transport_retires_only_after_committed_close_or_confirmed_forget() {
    let pool = grammers_mtsender::SenderPool::new(
        Arc::new(grammers_session::storages::MemorySession::default()),
        123,
    );
    let transport = GrammersTransport::new(Client::new(pool.handle.clone()));
    let shared = transport.clone();
    let directory = tempfile::tempdir().unwrap();
    let history = SecretHistory::open(directory.path(), "test", &Default::default()).unwrap();
    let id = 7;
    transport.register_chat(id, 31).unwrap();
    assert!(
        retire_after_close(&shared, id, async { Err(SecretError::Storage) })
            .await
            .is_err()
    );
    assert!(transport.register_chat(id, 32).is_err());
    assert!(forget_closed(&shared, &history, id, ChatState::Suspended).is_err());
    assert!(transport.register_chat(id, 32).is_err());
    assert!(!history.is_forgotten(id).unwrap());

    retire_after_close(&shared, id, async { Ok(()) })
        .await
        .unwrap();
    transport.register_chat(id, 32).unwrap();
    on_chat_closed(
        &shared,
        &history,
        Event::ChatClosed {
            chat_id: id,
            reason: "the peer discarded the chat",
            history_deleted: false,
        },
    )
    .unwrap();
    transport.register_chat(id, 33).unwrap();
    forget_closed(&shared, &history, id, ChatState::Closed).unwrap();
    transport.register_chat(id, 34).unwrap();
    assert!(history.is_forgotten(id).unwrap());
}
