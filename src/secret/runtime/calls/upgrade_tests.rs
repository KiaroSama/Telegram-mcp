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

#[test]
fn read_cutoffs_keep_legacy_leap_seconds_after_the_previous_second() {
    let (_temporary, _state, directory, history) = status_fixture();
    for (id, date, outgoing) in [
        (5, "2016-12-31T23:59:59+00:00", false),
        (10, "2016-12-31T23:59:59.900+00:00", false),
        (20, "2016-12-31T23:59:60.100+00:00", false),
        (21, "2017-01-01T03:29:60.800+03:30", false),
        (30, "2017-01-01T00:00:00+00:00", false),
        (90, "2016-12-31T23:59:59.500+00:00", true),
        (91, "unknown date", false),
    ] {
        history
            .append(
                10,
                json!({"message_id":id,"date":date,"is_outgoing":outgoing}),
                None,
            )
            .unwrap();
    }
    history
        .append(10, json!({"message_id":92,"is_outgoing":false}), None)
        .unwrap();
    drop(history);
    let history = SecretHistory::open(&directory, "test", &Default::default()).unwrap();
    let before = std::fs::read(directory.join("test.history.v1.json")).unwrap();
    for (args, expected, cutoff) in [
        (
            json!({"message_id":10}),
            vec![5, 10],
            Some("2016-12-31T23:59:59.900+00:00"),
        ),
        (
            json!({"message_id":20}),
            vec![5, 10, 20],
            Some("2016-12-31T23:59:60.100+00:00"),
        ),
        (
            json!({"message_id":21}),
            vec![5, 10, 20, 21],
            Some("2016-12-31T23:59:60.800+00:00"),
        ),
        (
            json!({"max_date_or_ids":1_483_228_799_i64}),
            vec![5],
            Some("2016-12-31T23:59:59+00:00"),
        ),
        (
            json!({}),
            vec![5, 10, 20, 21, 30],
            Some("2017-01-01T00:00:00+00:00"),
        ),
        (json!({"max_date_or_ids":[21,10]}), vec![21, 10], None),
    ] {
        let selected = select_read_messages(&history, 10, &args).unwrap();
        assert_eq!(selected.0, expected, "Read selection for {args}");
        assert_eq!(selected.1.as_deref(), cutoff, "Read cutoff for {args}");
    }
    for id in [90, 91, 92] {
        assert!(select_read_messages(&history, 10, &json!({"message_id":id})).is_err());
    }
    assert_eq!(
        std::fs::read(directory.join("test.history.v1.json")).unwrap(),
        before,
        "Selecting read receipts must not rewrite persisted history"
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
