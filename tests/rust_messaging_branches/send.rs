use super::support::*;
use serde_json::{Value, json};

#[tokio::test]
async fn message_formatting_and_send_identity_are_encoded_in_the_actual_request() {
    let api = Api::new(vec![("messages.sendMessage", updates())]).identity(
        json!("sender"),
        json!({"_":"inputPeerChannel","channel_id":"9","access_hash":"19"}),
    );
    run(&api,"send_message",json!({"chat_id":7,"message":"<b>سلام</b> 🙂","parse_mode":"html","send_as":"sender","effect_id":"9223372036854775807"})).await.unwrap();
    let req = &api.calls()[0].1;
    assert_eq!(req["message"], "سلام 🙂");
    assert_eq!(
        req["entities"][0],
        json!({"_":"messageEntityBold","offset":0,"length":4})
    );
    assert_eq!(req["send_as"]["channel_id"], "9");
    assert_eq!(req["effect"], "9223372036854775807");
    let api = Api::new(vec![("messages.editMessage", updates())]);
    run(
        &api,
        "edit_message",
        json!({"chat_id":7,"message_id":8,"new_text":"**edited**","parse_mode":"markdown"}),
    )
    .await
    .unwrap();
    assert_eq!(api.calls()[0].1["message"], "edited");
    assert_eq!(api.calls()[0].1["id"], 8);
    assert!(api.calls()[0].1.get("random_id").is_none());
}
#[tokio::test]
async fn rich_modes_keep_native_source_flags_and_accept_bodies_beyond_plain_text_limits() {
    for (mode, field, constructor) in [
        ("rich_html", "html", "inputRichMessageHTML"),
        ("rich_markdown", "markdown", "inputRichMessageMarkdown"),
    ] {
        let api = Api::new(vec![("messages.sendMessage", updates())]);
        let text = "paragraph ".repeat(500);
        run(&api,"send_message",json!({"chat_id":7,"message":text,"parse_mode":mode,"rich_rtl":true,"rich_no_autolink":true})).await.unwrap();
        let calls = api.calls();
        let rich = &calls[0].1["rich_message"];
        assert_eq!(rich["_"], constructor);
        assert_eq!(rich[field], text);
        assert_eq!(rich["rtl"], true);
        assert_eq!(rich["noautolink"], true);
    }
}
#[tokio::test]
async fn rich_and_plain_formatting_validation_prevents_ambiguous_sends() {
    for args in [
        json!({"message":" "}),
        json!({"message":"🙂".repeat(2049)}),
        json!({"message":"text","parse_mode":"rich_invalid"}),
        json!({"message":"text","parse_mode":"rich_html","entities":[]}),
        json!({"message":"text","parse_mode":"rich_html","rich_files":[]}),
        json!({"message":"text","parse_mode":"html","entities":[]}),
        json!({"message":"text","rich_files":{"attachment":"unused"}}),
    ] {
        let api = Api::new(vec![]);
        let mut args = args;
        args["chat_id"] = json!(7);
        assert!(run(&api, "send_message", args).await.is_err());
        assert!(api.calls().is_empty());
    }
    let api = Api::new(vec![]);
    let files: serde_json::Map<String, Value> =
        (0..21).map(|i| (i.to_string(), json!("unused"))).collect();
    assert!(
        run(
            &api,
            "send_message",
            json!({"chat_id":7,"message":"text","parse_mode":"rich_html","rich_files":files})
        )
        .await
        .is_err()
    );
    assert!(api.calls().is_empty());
}
#[tokio::test]
async fn scheduled_sends_encode_the_future_date_and_recurrence_exactly_once() {
    let when = numera_telegram_mcp::tools::messaging::helpers::unix_time() + 3600;
    for (name, field, repeat, period) in [
        ("send_scheduled_message", "schedule_date", "daily", 86400),
        ("schedule_message", "when", "weekly", 604800),
    ] {
        let api = Api::new(vec![("messages.sendMessage", updates())]);
        let mut args = json!({"chat_id":7,"message":"later","repeat":repeat});
        args[field] = json!(when);
        run(&api, name, args).await.unwrap();
        assert_eq!(api.calls()[0].1["schedule_date"], when);
        assert_eq!(api.calls()[0].1["schedule_repeat_period"], period);
    }
    let api = Api::new(vec![]);
    assert!(
        run(
            &api,
            "send_scheduled_message",
            json!({"chat_id":7,"message":"later"})
        )
        .await
        .is_err()
    );
    assert!(api.calls().is_empty());
}
#[tokio::test]
async fn scheduled_date_only_edit_preserves_body_formatting_and_recurrence() {
    let mut queued = message(8, "stored body");
    queued["schedule_repeat_period"] = json!(604800);
    queued["entities"] = json!([{"_":"messageEntityBold","offset":0,"length":6}]);
    let api = Api::new(vec![
        ("messages.getScheduledHistory", messages(vec![queued])),
        ("messages.editMessage", updates()),
    ]);
    let when = numera_telegram_mcp::tools::messaging::helpers::unix_time() + 3600;
    run(
        &api,
        "edit_scheduled_message",
        json!({"chat_id":7,"message_id":8,"when":when}),
    )
    .await
    .unwrap();
    let calls = api.calls();
    let req = &calls[1].1;
    assert_eq!(req["id"], 8);
    assert_eq!(req["schedule_date"], when);
    assert_eq!(req["message"], "stored body");
    assert_eq!(
        req["entities"],
        json!([{"_":"messageEntityBold","offset":0,"length":6}])
    );
    assert_eq!(req["schedule_repeat_period"], 604800);
    assert_eq!(calls[0].1["hash"], "0");
}

#[tokio::test]
async fn scheduled_date_only_edit_preserves_decoded_unformatted_body() {
    let schema = numera_telegram_mcp::tl::Schema::global();
    let raw = json!({"_":"message","id":8,"peer_id":{"_":"peerUser","user_id":"7"},"date":123,"message":"stored plain body"});
    let queued = schema
        .decode("Message", &schema.encode_object(&raw).unwrap())
        .unwrap();
    assert_eq!(queued.get("entities"), Some(&Value::Null));
    let api = Api::new(vec![
        ("messages.getScheduledHistory", messages(vec![queued])),
        ("messages.editMessage", updates()),
    ]);
    let when = numera_telegram_mcp::tools::messaging::helpers::unix_time() + 3600;
    run(
        &api,
        "edit_scheduled_message",
        json!({"chat_id":7,"message_id":8,"when":when}),
    )
    .await
    .unwrap();
    let calls = api.calls();
    assert_eq!(calls[1].1["message"], "stored plain body");
    assert_eq!(calls[1].1["entities"], json!([]));
    assert_eq!(calls[1].1["schedule_date"], when);
}

#[tokio::test]
async fn explicit_general_topic_sends_do_not_create_a_thread_reply() {
    for reply_to in [None, Some(88)] {
        let api = Api::new(vec![("messages.sendMessage", updates())]);
        run(
            &api,
            "send_message",
            json!({"chat_id":7,"message":"General topic","topic_id":1,"reply_to_message_id":reply_to}),
        )
        .await
        .unwrap();
        let calls = api.calls();
        if let Some(reply_to) = reply_to {
            assert_eq!(
                calls[0].1["reply_to"],
                json!({"_":"inputReplyToMessage","reply_to_msg_id":reply_to})
            );
        } else {
            assert!(calls[0].1.get("reply_to").is_none());
        }
    }
}

#[tokio::test]
async fn emoji_replacement_rebuilds_received_named_mentions_before_editing() {
    let schema = numera_telegram_mcp::tl::Schema::global();
    let raw = json!({"_":"message","id":8,"peer_id":{"_":"peerUser","user_id":"7"},"date":123,"message":"Alice 🙂","entities":[{"_":"messageEntityMentionName","offset":0,"length":5,"user_id":"9"},{"_":"messageEntityCustomEmoji","offset":6,"length":2,"document_id":"11"}]});
    let original = schema
        .decode("Message", &schema.encode_object(&raw).unwrap())
        .unwrap();
    let api = Api::new(vec![
        ("messages.getMessages", messages(vec![original])),
        ("messages.editMessage", updates()),
    ])
    .identity(
        json!("9"),
        json!({"_":"inputPeerUser","user_id":"9","access_hash":"19"}),
    );
    let result = run(
        &api,
        "replace_custom_emoji",
        json!({"chat_id":7,"message_id":8,"old_document_id":"11","new_document_id":"22"}),
    )
    .await
    .unwrap();
    assert_eq!(result["changed"], 1);
    let calls = api.calls();
    assert_eq!(calls[1].1["message"], "Alice 🙂");
    assert_eq!(
        calls[1].1["entities"],
        json!([{"_":"inputMessageEntityMentionName","offset":0,"length":5,"user_id":{"_":"inputUser","user_id":"9","access_hash":"19"}},{"_":"messageEntityCustomEmoji","offset":6,"length":2,"document_id":"22"}])
    );
}
#[tokio::test]
async fn scheduled_text_edit_keeps_the_original_date_even_if_the_queue_is_overdue() {
    let queued = message(8, "old text");
    let api = Api::new(vec![
        ("messages.getScheduledHistory", messages(vec![queued])),
        ("messages.editMessage", updates()),
    ]);
    run(
        &api,
        "edit_scheduled_message",
        json!({"chat_id":7,"message_id":8,"message":"new text"}),
    )
    .await
    .unwrap();
    let req = &api.calls()[1].1;
    assert_eq!(req["schedule_date"], 123);
    assert_eq!(req["message"], "new text");
    assert!(req.get("entities").is_none());
}
#[tokio::test]
async fn scheduled_edits_refuse_ids_outside_the_scheduled_queue_before_mutation() {
    let api = Api::new(vec![(
        "messages.getScheduledHistory",
        messages(vec![message(9, "a different queued ID")]),
    )]);
    assert!(
        run(
            &api,
            "edit_scheduled_message",
            json!({"chat_id":7,"message_id":8,"message":"replacement"})
        )
        .await
        .is_err()
    );
    assert_eq!(api.calls().len(), 1);
}
#[tokio::test]
async fn scheduled_edits_refuse_unreadable_bodies_and_missing_dates_without_sending() {
    let mut missing_date = message(8, "body");
    missing_date.as_object_mut().unwrap().remove("date");
    for queued in [message(8, ""), missing_date] {
        let api = Api::new(vec![(
            "messages.getScheduledHistory",
            messages(vec![queued]),
        )]);
        assert!(
            run(
                &api,
                "edit_scheduled_message",
                json!({"chat_id":7,"message_id":8})
            )
            .await
            .is_err()
        );
        assert_eq!(api.calls().len(), 1);
    }
}
#[tokio::test]
async fn scheduled_repeat_off_does_not_reapply_the_old_period_and_bodyless_entities_are_ignored() {
    let mut queued = message(8, "stored body");
    queued["schedule_repeat_period"] = json!(86400);
    queued["entities"] = json!([{"_":"messageEntityItalic","offset":0,"length":6}]);
    let api = Api::new(vec![
        ("messages.getScheduledHistory", messages(vec![queued])),
        ("messages.editMessage", updates()),
    ]);
    run(&api,"edit_scheduled_message",json!({"chat_id":7,"message_id":8,"repeat":"off","entities":[{"type":"bold","offset":999,"length":1}]})).await.unwrap();
    let req = &api.calls()[1].1;
    assert!(req.get("schedule_repeat_period").is_none());
    assert_eq!(req["entities"][0]["_"], "messageEntityItalic");
    assert_eq!(req["message"], "stored body");
}
#[tokio::test]
async fn unchanged_message_edits_return_the_idempotent_native_outcome() {
    let api = Api::new(vec![]);
    api.error("messages.editMessage", "MESSAGE_NOT_MODIFIED");
    let result = run(
        &api,
        "edit_message",
        json!({"chat_id":7,"message_id":8,"new_text":"same"}),
    )
    .await
    .unwrap();
    assert_eq!(result, json!({"edited_message_id":8,"not_modified":true}));
    assert_eq!(api.calls().len(), 1);
}
#[tokio::test]
async fn plain_quote_fallback_preserves_utf16_offsets_and_clips_existing_formatting() {
    let mut original = message(8, "🙂before quoted tail");
    original["entities"] = json!([{"_":"messageEntityBold","offset":2,"length":6},{"_":"messageEntityItalic","offset":9,"length":6},{"_":"messageEntityUnderline","offset":16,"length":4}]);
    let api = Api::new(vec![]);
    api.error("messages.getRichMessage", "MESSAGE_ID_INVALID");
    api.push("messages.getMessages", messages(vec![original]));
    api.push("messages.sendMessage", updates());
    run(
        &api,
        "reply_to_message",
        json!({"chat_id":7,"message_id":8,"text":"response","quote_text":"fore quoted"}),
    )
    .await
    .unwrap();
    let calls = api.calls();
    let reply = &calls[2].1["reply_to"];
    assert_eq!(reply["quote_text"], "fore quoted");
    assert_eq!(reply["quote_offset"], 4);
    assert_eq!(
        reply["quote_entities"],
        json!([{"_":"messageEntityBold","offset":0,"length":4},{"_":"messageEntityItalic","offset":5,"length":6}])
    );
}
#[tokio::test]
async fn rich_quote_sends_exact_rich_fragments_without_fetching_the_plain_message() {
    let mut original = message(8, "");
    original["rich_message"] = json!({"blocks":[{"_":"pageBlockParagraph","text":{"_":"textBold","text":{"_":"textPlain","text":"rich quoted"}}}]});
    let api = Api::new(vec![
        ("messages.getRichMessage", messages(vec![original])),
        ("messages.sendMessage", updates()),
    ]);
    run(&api,"reply_to_message",json!({"chat_id":7,"message_id":8,"text":"response","quote_text":"quoted","quote_block_index":0})).await.unwrap();
    let reply = &api.calls()[1].1["reply_to"];
    assert_eq!(reply["quote_offset"], 5);
    assert_eq!(
        reply["quote_rich"],
        json!([{"_":"textBold","text":{"_":"textPlain","text":"quoted"}}])
    );
    assert!(reply.get("quote_text").is_none());
    assert_eq!(api.calls().len(), 2);
}
#[tokio::test]
async fn invalid_quote_types_offsets_and_source_failures_never_send_a_reply() {
    for quote in [json!(7), json!("")] {
        let api = Api::new(vec![]);
        assert!(
            run(
                &api,
                "reply_to_message",
                json!({"chat_id":7,"message_id":8,"text":"response","quote_text":quote})
            )
            .await
            .is_err()
        );
        assert!(api.calls().is_empty());
    }
    for args in [
        json!({"quote_text":"word","quote_offset":-1}),
        json!({"quote_text":"word","quote_offset":1}),
        json!({"quote_text":"missing"}),
    ] {
        let api = Api::new(vec![]);
        api.error("messages.getRichMessage", "MESSAGE_ID_INVALID");
        api.push("messages.getMessages", messages(vec![message(8, "word")]));
        let mut args = args;
        args["chat_id"] = json!(7);
        args["message_id"] = json!(8);
        args["text"] = json!("response");
        assert!(run(&api, "reply_to_message", args).await.is_err());
        assert_eq!(api.calls().len(), 2);
    }
    let api = Api::new(vec![(
        "messages.getRichMessage",
        messages(vec![message(8, "word")]),
    )]);
    assert!(run(&api,"reply_to_message",json!({"chat_id":7,"message_id":8,"text":"response","quote_text":"word","quote_block_index":0})).await.is_err());
    assert_eq!(api.calls().len(), 1);
    let api = Api::new(vec![]);
    api.error("messages.getRichMessage", "CHANNEL_PRIVATE");
    assert!(
        run(
            &api,
            "reply_to_message",
            json!({"chat_id":7,"message_id":8,"text":"response","quote_text":"word"})
        )
        .await
        .is_err()
    );
    assert_eq!(api.calls().len(), 1);
}
fn isolated(test: &str) -> bool {
    if std::env::var("MESSAGING_BRANCH_CHILD").ok().as_deref() == Some(test) {
        return true;
    }
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    std::fs::create_dir(&files).unwrap();
    let mut command =
        numera_telegram_mcp::tools::messaging::media::child(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--nocapture"])
        .env("MESSAGING_BRANCH_CHILD", test)
        .env("TELEGRAM_STATE_DIR", dir.path().join("state"))
        .env(
            "TELEGRAM_FILE_ROOTS",
            serde_json::to_string(&[&files]).unwrap(),
        );
    let output = command.as_std_mut().output().unwrap();
    assert!(
        output.status.success(),
        "Isolated native rich-file test failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let proof: Value = serde_json::from_slice(
        &std::fs::read(files.join("verified-rich-request.json"))
            .expect("The isolated test must execute and publish its actual wire request"),
    )
    .unwrap();
    assert_eq!(proof["rich_message"]["files"][0]["id"], "a-photo");
    assert_eq!(proof["rich_message"]["files"][1]["id"], "b-document");
    false
}
#[tokio::test]
async fn rich_file_uploads_bind_named_photo_and_document_references_within_private_roots() {
    if !isolated(
        "rust_messaging_branches::send::rich_file_uploads_bind_named_photo_and_document_references_within_private_roots",
    ) {
        return;
    }
    let state = numera_telegram_mcp::state::State::global().unwrap();
    let dir = tempfile::tempdir_in(&state.file_roots()[0]).unwrap();
    let photo = dir.path().join("photo.png");
    let document = dir.path().join("document.bin");
    std::fs::write(&photo, crate::media_support::png()).unwrap();
    std::fs::write(&document, b"attachment").unwrap();
    let api = Api::new(vec![
        (
            "messages.uploadMedia",
            json!({"_":"messageMediaPhoto","photo":crate::media_support::photo(3)}),
        ),
        (
            "messages.uploadMedia",
            json!({"_":"messageMediaDocument","document":crate::media_support::document(4,"document.bin",10)}),
        ),
        ("messages.sendMessage", updates()),
    ]);
    run(&api,"send_message",json!({"chat_id":7,"message":"<p>attachments</p>","parse_mode":"rich_html","rich_files":{"a-photo":photo,"b-document":document}})).await.unwrap();
    let calls = api.calls();
    let files = &calls[2].1["rich_message"]["files"];
    std::fs::write(
        state.file_roots()[0].join("verified-rich-request.json"),
        serde_json::to_vec(&calls[2].1).unwrap(),
    )
    .unwrap();
    assert_eq!(files[0]["_"], "inputRichFilePhoto");
    assert_eq!(files[0]["id"], "a-photo");
    assert_eq!(files[0]["photo"]["id"], "3");
    assert_eq!(files[1]["_"], "inputRichFileDocument");
    assert_eq!(files[1]["document"]["id"], "4");
    assert_eq!(api.uploaded.lock().unwrap().len(), 2);
    std::fs::write(
        state.root().join("private.json"),
        b"private readable state fixture",
    )
    .unwrap();
    for files in [
        json!({"bad":3}),
        json!({"bad":state.root().join("private.json")}),
    ] {
        let api = Api::new(vec![]);
        let invalid_type = files["bad"].is_number();
        let error = run(
            &api,
            "send_message",
            json!({"chat_id":7,"message":"rich","parse_mode":"rich_markdown","rich_files":files}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            if invalid_type {
                error.contains("path")
            } else {
                error.contains("root") || error.contains("private") || error.contains("protected")
            },
            "{error}"
        );
        assert!(api.uploaded.lock().unwrap().is_empty());
    }
    let api = Api::new(vec![(
        "messages.uploadMedia",
        json!({"_":"messageMediaEmpty"}),
    )]);
    assert!(run(&api,"send_message",json!({"chat_id":7,"message":"rich","parse_mode":"rich_markdown","rich_files":{"file":document}})).await.unwrap_err().to_string().contains("reference"));
    assert_eq!(api.calls().len(), 1);
}
#[tokio::test]
async fn forwarding_and_draft_mutations_preserve_topics_schedule_and_source_bounds() {
    let when = numera_telegram_mcp::tools::messaging::helpers::unix_time() + 3600;
    let api = Api::new(vec![("messages.forwardMessages", updates())]);
    run(&api,"forward_messages",json!({"from_chat_id":7,"to_chat_id":7,"message_ids":[8,9],"topic_id":55,"when":when,"repeat":"daily","drop_author":true,"drop_captions":true,"send_as":7})).await.unwrap();
    let req = &api.calls()[0].1;
    assert_eq!(req["id"], json!([8, 9]));
    assert_eq!(req["random_id"].as_array().unwrap().len(), 2);
    assert_eq!(req["top_msg_id"], 55);
    assert_eq!(req["schedule_date"], when);
    assert_eq!(req["schedule_repeat_period"], 86400);
    let api = Api::new(vec![
        ("messages.saveDraft", json!(true)),
        ("messages.saveDraft", json!(true)),
        ("messages.deleteScheduledMessages", updates()),
    ]);
    run(
        &api,
        "save_draft",
        json!({"chat_id":7,"message":"draft","reply_to_msg_id":8,"topic_id":55,"no_webpage":true}),
    )
    .await
    .unwrap();
    run(&api, "clear_draft", json!({"chat_id":7}))
        .await
        .unwrap();
    run(
        &api,
        "cancel_scheduled_message",
        json!({"chat_id":7,"message_id":8}),
    )
    .await
    .unwrap();
    let calls = api.calls();
    assert_eq!(calls[0].1["reply_to"]["reply_to_msg_id"], 8);
    assert_eq!(calls[0].1["reply_to"]["top_msg_id"], 55);
    assert_eq!(calls[1].1["message"], "");
    assert_eq!(calls[2].1["id"], json!([8]));
}

#[tokio::test]
async fn forwarding_to_general_omits_the_topic_root() {
    for name in ["forward_message", "forward_messages", "copy_message"] {
        let api = Api::new(vec![("messages.forwardMessages", updates())]);
        run(
            &api,
            name,
            json!({"from_chat_id":7,"to_chat_id":7,"message_id":8,"message_ids":[8],"topic_id":1,"expand_album":false}),
        )
        .await
        .unwrap();
        let calls = api.calls();
        assert!(calls[0].1.get("top_msg_id").is_none());
        assert_eq!(calls[0].1["id"], json!([8]));
    }
}

#[tokio::test]
async fn preserving_scheduled_mentions_rebuilds_the_outgoing_input_user() {
    let mut queued = message(8, "Alice");
    queued["entities"] =
        json!([{"_":"messageEntityMentionName","offset":0,"length":5,"user_id":"7"}]);
    let api = Api::new(vec![
        ("messages.getScheduledHistory", messages(vec![queued])),
        ("messages.editMessage", updates()),
    ]);
    run(
        &api,
        "edit_scheduled_message",
        json!({"chat_id":7,"message_id":8}),
    )
    .await
    .unwrap();
    let calls = api.calls();
    assert_eq!(
        calls[1].1["entities"][0],
        json!({"_":"inputMessageEntityMentionName","offset":0,"length":5,"user_id":{"_":"inputUser","user_id":"7","access_hash":"13"}})
    );
}

#[tokio::test]
async fn supergroup_history_clearing_uses_the_channel_api_for_both_deletion_scopes() {
    for revoke in [false, true] {
        let peer = json!({"_":"inputPeerChannel","channel_id":"7","access_hash":"13"});
        let api = Api::new(vec![("channels.deleteHistory", updates())]).identity(json!(7), peer);
        let result = run(
            &api,
            "delete_chat_history",
            json!({"chat_id":7,"max_id":50,"revoke":revoke}),
        )
        .await
        .unwrap();
        assert_eq!(result["deleted"], true);
        assert_eq!(
            api.calls()[0].1,
            json!({"channel":{"_":"inputChannel","channel_id":"7","access_hash":"13"},"max_id":50,"for_everyone":revoke})
        );
    }
}

#[tokio::test]
async fn explicit_forward_id_lists_never_fetch_or_expand_album_neighbors() {
    let api = Api::new(vec![("messages.forwardMessages", updates())]);
    run(
        &api,
        "forward_message",
        json!({"from_chat_id":7,"to_chat_id":7,"message_id":[10,20],"expand_album":true}),
    )
    .await
    .unwrap();
    assert_eq!(api.calls().len(), 1);
    assert_eq!(api.calls()[0].1["id"], json!([10, 20]));
}

#[tokio::test]
async fn unpin_all_continues_affected_history_until_no_batches_remain() {
    let api = Api::new(vec![
        (
            "messages.unpinAllMessages",
            json!({"_":"messages.affectedHistory","pts":1,"pts_count":1,"offset":10}),
        ),
        (
            "messages.unpinAllMessages",
            json!({"_":"messages.affectedHistory","pts":2,"pts_count":1,"offset":0}),
        ),
    ]);
    let result = run(&api, "unpin_all_messages", json!({"chat_id":7}))
        .await
        .unwrap();
    assert_eq!(result["completed"], true);
    assert_eq!(result["passes"], 2);
    assert_eq!(api.calls().len(), 2);
}

#[tokio::test]
async fn guarded_edits_refuse_changed_text_or_entities_before_any_mutation() {
    for (text, entities) in [
        ("changed", json!([])),
        (
            "original",
            json!([{"_":"messageEntityBold","offset":0,"length":8}]),
        ),
    ] {
        let mut current = message(8, text);
        current["entities"] = entities;
        let api = Api::new(vec![("messages.getMessages", messages(vec![current]))]);
        let error=run(&api,"edit_message",json!({"chat_id":7,"message_id":8,"new_text":"replacement","expected_source":{"text":"original","entities":[]}})).await.unwrap_err().to_string();
        assert!(error.contains("changed"));
        assert_eq!(api.calls().len(), 1);
    }
}

#[tokio::test]
async fn guarded_edit_matches_raw_source_against_normalized_inspection_entities() {
    let mut current = message(8, "original");
    current["entities"] =
        json!([{"_":"messageEntityCustomEmoji","offset":0,"length":8,"document_id":"12345"}]);
    let api = Api::new(vec![
        ("messages.getMessages", messages(vec![current])),
        ("messages.editMessage", updates()),
    ]);
    let result=run(&api,"edit_message",json!({"chat_id":7,"message_id":8,"new_text":"replacement","expected_source":{"text":"original","entities":[{"type":"custom_emoji","offset":0,"length":8,"custom_emoji_id":12345,"text":"original"}]}})).await.unwrap();
    assert_eq!(result, updates());
    assert_eq!(
        api.calls()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["messages.getMessages", "messages.editMessage"]
    );
}

#[tokio::test]
async fn guarded_edits_accept_native_null_entities_as_unformatted_source() {
    for (actual, expected) in [
        (Value::Null, json!([])),
        (json!([]), Value::Null),
        (Value::Null, Value::Null),
    ] {
        let mut current = message(8, "original");
        current["entities"] = actual;
        let api = Api::new(vec![
            ("messages.getMessages", messages(vec![current])),
            ("messages.editMessage", updates()),
        ]);
        let result = run(&api,"edit_message",json!({"chat_id":7,"message_id":8,"new_text":"replacement","expected_source":{"text":"original","entities":expected}})).await.unwrap();
        assert_eq!(result, updates());
        assert_eq!(api.calls().len(), 2);
        assert_eq!(api.calls()[1].1["message"], "replacement");
    }
}

#[tokio::test]
async fn guarded_edits_reject_formatting_changes_when_one_entity_list_is_null() {
    let bold = json!([{"_":"messageEntityBold","offset":0,"length":8}]);
    for (actual, expected) in [(Value::Null, bold.clone()), (bold, Value::Null)] {
        let mut current = message(8, "original");
        current["entities"] = actual;
        let api = Api::new(vec![("messages.getMessages", messages(vec![current]))]);
        let error=run(&api,"edit_message",json!({"chat_id":7,"message_id":8,"new_text":"replacement","expected_source":{"text":"original","entities":expected}})).await.unwrap_err().to_string();
        assert!(error.contains("Source message changed"), "{error}");
        assert_eq!(api.calls().len(), 1);
    }
}

#[tokio::test]
async fn incomplete_unpin_batches_preserve_progress_without_claiming_completion() {
    let api = Api::new(vec![(
        "messages.unpinAllMessages",
        json!({"_":"messages.affectedHistory","pts":1,"pts_count":1,"offset":10}),
    )]);
    api.error(
        "messages.unpinAllMessages",
        "synthetic lost continuation response",
    );
    let result = run(&api, "unpin_all_messages", json!({"chat_id":7}))
        .await
        .unwrap();
    assert_eq!(result["completed"], false);
    assert_eq!(result["result"]["offset"], 10);
    assert_eq!(api.calls().len(), 2);
    let api = Api::new(
        (0..20)
            .map(|_| {
                (
                    "messages.unpinAllMessages",
                    json!({"_":"messages.affectedHistory","pts":1,"pts_count":1,"offset":10}),
                )
            })
            .collect(),
    );
    let result = run(&api, "unpin_all_messages", json!({"chat_id":7}))
        .await
        .unwrap();
    assert_eq!(result["completed"], false);
    assert_eq!(result["passes"], 20);
    assert_eq!(api.calls().len(), 20);
}
