use super::*;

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
