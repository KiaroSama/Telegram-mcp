fn delete_args() -> Value {
    json!({"account":"default","chat_id":42,"message_id":20,"revoke":true})
}

#[tokio::test]
async fn owner_once_wait_releases_account_lock_and_ignores_non_owner() {
    let f = Fixture::new(false, Duration::from_secs(4)).await;
    let pending = f.execute("delete_message", delete_args());
    let prompt = f.prompt().await;
    let once = button(&prompt, ":once");
    assert!(once.len() <= 64);
    f.callback(1, 303, &once);
    f.command(2, 303, "/status");
    f.command(3, 101, "/status");
    f.wire
        .message("sendMessage", |body| {
            body["chat_id"] == 101
                && body["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("⏳ Pending requests: 1")
        })
        .await;
    assert_eq!(f.calls("channels.deleteMessages"), 0);
    assert!(!pending.is_finished());
    let duplicate = f
        .execute("delete_message", delete_args())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(duplicate["performed"], false);
    tokio::time::timeout(
        Duration::from_millis(500),
        f.server
            .execute("get_history", json!({"account":"default","chat_id":42})),
    )
    .await
    .expect("A bot wait held the account lock")
    .unwrap();
    let slot = f.server.account("default").await.unwrap();
    let lock = slot.serial.lock().await;
    f.callback(4, 101, &once);
    f.wire
        .message("answerCallbackQuery", |body| {
            body["callback_query_id"] == "4"
        })
        .await;
    f.server
        .runtime
        .state
        .grant_approval("default", "delete_message", &json!("-1000000000042"))
        .unwrap();
    drop(lock);
    assert!(
        pending
            .await
            .unwrap()
            .unwrap()
            .get("approval_required")
            .is_none()
    );
    assert_eq!(f.calls("channels.deleteMessages"), 1);
    let sent = f.wire.sent.lock().unwrap();
    assert!(!sent.iter().any(|(method, value)| value["chat_id"] == 303
        || (method == "answerCallbackQuery" && value["callback_query_id"] == "1")));
    assert_eq!(
        sent.iter().filter(|(m, _)| m == "editMessageText").count(),
        2
    );
    assert_eq!(
        f.server
            .runtime
            .state
            .read_json("approval-grants.json", json!({}))
            .unwrap(),
        json!({})
    );
}

#[tokio::test]
async fn owner_always_is_scoped_and_menu_revokes_chat_and_folder_grants() {
    let f = Fixture::new(false, Duration::from_secs(4)).await;
    let pending = f.execute("delete_message", delete_args());
    let always = button(&f.prompt().await, ":always");
    f.callback(1, 202, &always);
    pending.await.unwrap().unwrap();
    let state = &f.server.runtime.state;
    assert!(state.approval_is_granted("default", "delete_message", &json!("-1000000000042")));
    assert!(!state.approval_is_granted("other", "delete_message", &json!("-1000000000042")));
    f.execute("delete_message", delete_args())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.calls("channels.deleteMessages"), 2);
    state
        .update_json("always-approvals.json", json!({}), |value| {
            value["folders"] = json!(["fixture <folder>"]);
            Ok(())
        })
        .unwrap();
    f.command(2, 101, "/always");
    let list = f
        .wire
        .message("sendMessage", |body| {
            body["text"]
                .as_str()
                .unwrap_or("")
                .starts_with("<b>Permanent chat approvals")
        })
        .await;
    let revoke = list["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap();
    f.callback(3, 101, revoke);
    f.command(4, 101, "/folders@resolved_helper_bot");
    let folders = f
        .wire
        .message("sendMessage", |body| {
            body["text"]
                .as_str()
                .unwrap_or("")
                .contains("fixture &lt;folder&gt;")
        })
        .await;
    assert_eq!(state.always_approvals()["grants"], json!([]));
    f.callback(
        5,
        101,
        folders["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
            .as_str()
            .unwrap(),
    );
    f.wire
        .message("answerCallbackQuery", |body| {
            body["callback_query_id"] == "5"
        })
        .await;
    assert_eq!(state.always_approvals()["folders"], json!([]));
}

#[tokio::test(start_paused = true)]
async fn deny_and_timeout_never_dispatch_or_leave_a_pending_request() {
    with_manual_clock(async {
        for deny in [true, false] {
            let f = Fixture::new(false, Duration::from_millis(800)).await;
            let mut pending = Box::pin(tokio::time::timeout(
                Duration::from_secs(6),
                f.server.execute("delete_message", delete_args()),
            ));
            let prompt = tokio::select! {
                result = &mut pending => panic!("Approval completed before its prompt: {result:?}"),
                prompt = f.prompt() => prompt,
            };
            let code = prompt_code(&prompt);
            let delivered = tokio::select! {
                result = &mut pending => panic!("Approval completed before both deliveries: {result:?}"),
                delivered = f.wait_delivery(&code, |row| row.registered.len() == 2) => delivered,
            };
            assert_eq!(
                delivered.deadline.duration_since(tokio::time::Instant::now()),
                Duration::from_millis(800),
                "Real fixture I/O consumed the controlled approval budget"
            );
            assert!(futures_util::poll!(pending.as_mut()).is_pending());
            if deny {
                f.callback(1, 101, &button(&prompt, ":deny"));
                f.answer(1, "✅ Decision recorded").await;
            } else {
                tokio::time::advance(Duration::from_millis(799)).await;
                // Poll the actual operation, not its JoinHandle: this processes
                // its woken timers before claiming the deadline has not fired.
                assert!(
                    futures_util::poll!(pending.as_mut()).is_pending(),
                    "Approval expired before its exact deadline"
                );
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            let expected = if deny { "denied" } else { "timed out" };
            assert!(pending.await.unwrap().unwrap_err().to_string().contains(expected));
            assert_eq!(f.calls("channels.deleteMessages"), 0);
            f.assert_pending_and_once_cleared(&code);
            let terminal = if deny {
                "❌ Denied. The operation did not run."
            } else {
                "⌛ Timed out. The operation did not run."
            };
            f.assert_terminal_edits(&[101, 202], terminal);
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn delivered_owner_decision_survives_another_owner_delivery_failure() {
    with_manual_clock(async {
        // A successful peer delivery and an ambiguous peer response must both
        // preserve the first verified decision from an already-confirmed owner.
        for ambiguous in [false, true] {
            for deny in [false, true] {
                let f = Fixture::new(false, Duration::from_secs(60)).await;
                f.hold_owner(202, ambiguous);
                let pending = f.execute("delete_message", delete_args());
                let prompt = f.prompt().await;
                let code = prompt_code(&prompt);
                f.wire
                    .message("sendMessage", |body| body["chat_id"] == 202)
                    .await;
                let delivered = f
                    .wait_delivery(&code, |row| row.acknowledged.contains_key(&101))
                    .await;
                assert!(!delivered.acknowledged.contains_key(&202));
                assert!(!f.wire.release_owner.is_cancelled());
                let action = button(&prompt, if deny { ":deny" } else { ":once" });

                // Keep owner, private-chat and message binding checks active
                // when a confirmed owner is eligible during partial delivery.
                let message_id = usize::try_from(delivered.acknowledged[&101]).unwrap();
                f.callback_from(1, 303, 303, "private", message_id, &action);
                f.callback_from(2, 101, 202, "private", message_id, &action);
                f.callback_from(3, 101, 101, "group", message_id, &action);
                // A sent-but-unconfirmed owner cannot borrow that authority.
                f.callback(4, 202, &action);
                f.answer(4, "This request is no longer pending").await;
                for id in ["1", "2", "3"] {
                    assert_eq!(
                        f.count("answerCallbackQuery", |body| body["callback_query_id"]
                            == id),
                        0,
                        "An untrusted owner/chat callback must not be acknowledged"
                    );
                }
                f.callback_from(
                    5,
                    101,
                    101,
                    "private",
                    usize::try_from(delivered.acknowledged[&101] + 1000).unwrap(),
                    &action,
                );
                f.answer(5, "This request is no longer pending").await;
                assert!(f.delivery(&code).unwrap().accepting_reply);
                assert_eq!(f.calls("channels.deleteMessages"), 0);

                assert_eq!(
                    f.server
                        .runtime
                        .state
                        .read_json("approval-grants.json", json!({}))
                        .unwrap(),
                    json!({})
                );
                f.callback(6, 101, &action);
                f.answer(6, "✅ Decision recorded").await;
                assert!(!f.delivery(&code).unwrap().accepting_reply);
                assert!(!pending.is_finished());
                f.callback(7, 101, &action);
                f.answer(7, "This request is no longer pending").await;
                assert_eq!(f.calls("channels.deleteMessages"), 0);

                f.wire.release_owner.cancel();
                let result = pending.await.unwrap();
                let terminal = if deny {
                    assert!(result.unwrap_err().to_string().contains("Approval denied"));
                    "❌ Denied. The operation did not run."
                } else {
                    let result = result.unwrap();
                    assert!(result.get("approval_required").is_none());
                    "✅ Approved. The server will recheck the operation before running it."
                };
                assert_eq!(f.calls("channels.deleteMessages"), usize::from(!deny));
                f.assert_pending_and_once_cleared(&code);
                let owners: &[i64] = if ambiguous { &[101] } else { &[101, 202] };
                f.assert_terminal_edits(owners, terminal);
                f.callback(8, 101, &action);
                f.answer(8, "This request is no longer pending").await;
                assert_eq!(f.calls("channels.deleteMessages"), usize::from(!deny));
                f.assert_pending_and_once_cleared(&code);
            }
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn ambiguous_prompt_delivery_refuses_late_approval_before_returning() {
    with_manual_clock(async {
        let f = Fixture::new(false, Duration::from_secs(60)).await;
        f.hold_owner(202, true);
        *f.wire.held_method.lock().unwrap() = Some("editMessageText".to_owned());
        let mut pending = f.execute("delete_message", delete_args());
        let prompt = f.prompt().await;
        let code = prompt_code(&prompt);
        f.wire.message("sendMessage", |body| body["chat_id"] == 202).await;
        f.wait_delivery(&code, |row| row.acknowledged.contains_key(&101)).await;
        f.wire.release_owner.cancel();
        let terminal = "⚠️ Delivery could not be confirmed. The operation did not run.";
        tokio::select! {
            result = &mut pending => panic!("Ambiguous delivery returned without clearing its confirmed prompt: {result:?}"),
            _ = f.wire.message("editMessageText", |body| body["chat_id"] == 101 && body["text"] == terminal) => {},
        }
        // The request still exists while its terminal edit is held, so rejection
        // here proves finalization, rather than relying on Request::drop later.
        assert!(!f.delivery(&code).unwrap().accepting_reply);
        let once = button(&prompt, ":once");
        f.callback(1, 101, &once);
        f.answer(1, "This request is no longer pending").await;
        assert_eq!(f.calls("channels.deleteMessages"), 0);
        assert_eq!(
            f.server.runtime.state.read_json("approval-grants.json", json!({})).unwrap(),
            json!({})
        );
        assert!(!pending.is_finished());
        f.wire.release_held.cancel();
        assert!(pending.await.unwrap().unwrap_err().to_string().contains("Approval delivery was ambiguous"));
        f.assert_pending_and_once_cleared(&code);
        f.assert_terminal_edits(&[101], terminal);
        assert_eq!(f.calls("channels.deleteMessages"), 0);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_partial_prompt_delivery_clears_requests_and_one_shot_grants() {
    with_manual_clock(async {
        for approve_first in [false, true] {
            let f = Fixture::new(false, Duration::from_secs(60)).await;
            f.hold_owner(202, false);
            let pending = f.execute("delete_message", delete_args());
            let prompt = f.prompt().await;
            let code = prompt_code(&prompt);
            f.wire
                .message("sendMessage", |body| body["chat_id"] == 202)
                .await;
            f.wait_delivery(&code, |row| row.acknowledged.contains_key(&101))
                .await;
            let once = button(&prompt, ":once");
            if approve_first {
                f.callback(1, 101, &once);
                f.answer(1, "✅ Decision recorded").await;
                assert_eq!(
                    f.server
                        .runtime
                        .state
                        .read_json("approval-grants.json", json!({}))
                        .unwrap()
                        .as_object()
                        .unwrap()
                        .len(),
                    1,
                    "This branch must cancel a real recorded one-shot grant"
                );
            }
            assert!(!pending.is_finished());
            pending.abort();
            assert!(pending.await.unwrap_err().is_cancelled());
            f.assert_pending_and_once_cleared(&code);
            f.wire.release_owner.cancel();
            f.callback(2, 101, &once);
            f.answer(2, "This request is no longer pending").await;
            f.assert_pending_and_once_cleared(&code);
            assert_eq!(f.calls("channels.deleteMessages"), 0);
            f.assert_terminal_edits(&[], "");
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn restricted_prompt_rejects_forged_always_before_all_deliveries_finish() {
    with_manual_clock(async {
        let f = Fixture::new(false, Duration::from_secs(60)).await;
        f.hold_owner(202, false);
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("unapproved.bin");
        assert!(!target.starts_with(f.server.runtime.state.installation_root()));
        let pending = f.execute(
            "download_media",
            json!({
                "account":"default", "chat_id":42, "message_id":20, "file_path":target,
            }),
        );
        let prompt = f.prompt().await;
        let code = prompt_code(&prompt);
        assert!(!prompt["reply_markup"].to_string().contains(":always"));
        f.wire
            .message("sendMessage", |body| body["chat_id"] == 202)
            .await;
        let delivered = f
            .wait_delivery(&code, |row| row.acknowledged.contains_key(&101))
            .await;
        // Forge only the action, retaining the real confirmed owner/message binding.
        f.callback_from(
            1,
            101,
            101,
            "private",
            usize::try_from(delivered.acknowledged[&101]).unwrap(),
            &format!("ap:{code}:always"),
        );
        f.answer(1, "This request is no longer pending").await;
        assert!(f.delivery(&code).unwrap().accepting_reply);
        assert_eq!(
            f.server.runtime.state.always_approvals()["grants"],
            json!([])
        );
        assert_eq!(
            f.server
                .runtime
                .state
                .read_json("approval-grants.json", json!({}))
                .unwrap(),
            json!({})
        );
        f.callback(2, 101, &button(&prompt, ":deny"));
        f.answer(2, "✅ Decision recorded").await;
        assert!(!f.delivery(&code).unwrap().allow_always);
        f.wire.release_owner.cancel();
        assert!(
            pending
                .await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("Approval denied")
        );
        f.assert_pending_and_once_cleared(&code);
        f.assert_terminal_edits(&[101, 202], "❌ Denied. The operation did not run.");
        assert!(!target.exists());
        assert!(f.api.calls.lock().unwrap().is_empty());
        assert_eq!(
            f.server.runtime.state.always_approvals()["grants"],
            json!([])
        );
        assert_eq!(
            f.server
                .runtime
                .state
                .read_json("folder-grants.json", json!({"folders":[]}))
                .unwrap(),
            json!({"folders":[]})
        );
    })
    .await;
}

#[tokio::test]
async fn all_deliveries_failing_preserves_terminal_response_and_redacts_token() {
    let f = Fixture::new(true, Duration::from_secs(4)).await;
    let result = f
        .execute("delete_message", delete_args())
        .await
        .unwrap()
        .unwrap();
    let fingerprint = result["fingerprint"].as_str().unwrap();
    assert_eq!(result["approval_required"], true);
    assert_eq!(result["performed"], false);
    assert_eq!(
        result["human_action"],
        format!(
            "Run Numera-Telegram-mcp approve {fingerprint} in your terminal, then repeat the exact operation."
        )
    );
    assert_eq!(f.calls("channels.deleteMessages"), 0);
    let status = f
        .server
        .execute("safeguard_status", json!({"account":"default"}))
        .await
        .unwrap();
    assert_eq!(
        status["channels"]["telegram_bot"],
        "configured (2 owner accounts)"
    );
    assert_eq!(status["approval_timeout_seconds"], 4);
    assert!(!format!("{result}{status}").contains("fixture-only"));
}

#[tokio::test]
async fn terminal_grant_unblocks_wait_and_bot_identity_is_sealed() {
    let f = Fixture::new(false, Duration::from_secs(4)).await;
    let pending = f.execute("delete_message", delete_args());
    f.prompt().await;
    for target in [json!(7), json!("@Resolved_Helper_Bot")] {
        let error = f
            .server
            .execute("get_history", json!({"account":"default","chat_id":target}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("touches_approval_channel"));
    }
    let state = &f.server.runtime.state;
    let rows = state.read_json("approval-pending.json", json!({})).unwrap();
    let fingerprint = rows.as_object().unwrap().keys().next().unwrap();
    state
        .update_json("approval-grants.json", json!({}), |grants| {
            grants[fingerprint] = json!({"expires":crate::safeguard::unix_seconds()+60});
            Ok(())
        })
        .unwrap();
    pending.await.unwrap().unwrap();
    assert_eq!(f.calls("channels.deleteMessages"), 1);
}
