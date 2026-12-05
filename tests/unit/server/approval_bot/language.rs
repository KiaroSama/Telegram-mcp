use super::*;

fn callback_rows(body: &Value) -> Vec<Vec<&str>> {
    body["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|button| button["callback_data"].as_str().unwrap())
                .collect()
        })
        .collect()
}

fn persian(text: &Value) -> bool {
    text.as_str()
        .and_then(|s| s.lines().next())
        .is_some_and(|line| line.starts_with("\u{200f}\u{2067}") && line.ends_with('\u{2069}'))
}

fn assert_direction(text: &str) {
    for line in text.lines() {
        let has_persian = line
            .chars()
            .any(|ch| ('\u{0600}'..='\u{06ff}').contains(&ch));
        assert_eq!(
            line.starts_with("\u{200f}\u{2067}"),
            has_persian,
            "{line:?}"
        );
        assert_eq!(line.ends_with('\u{2069}'), has_persian, "{line:?}");
    }
}

#[tokio::test]
async fn owners_choose_independent_languages_and_refresh_existing_menus() {
    let f = Fixture::new(false, Duration::from_secs(8)).await;
    let default = f
        .wire
        .message("setMyCommands", |b| {
            b["scope"]["type"] == "all_private_chats"
        })
        .await;
    let names = |b: &Value| {
        b["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["command"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        json!(names(&default)),
        json!([
            "pending",
            "always",
            "reset_always",
            "folders",
            "status",
            "bypass",
            "accounts",
            "language",
            "help"
        ])
    );
    f.command(1, 101, "/bypass 1h");
    let english = f
        .wire
        .message("sendMessage", |b| {
            b["text"]
                .as_str()
                .is_some_and(|s| s.starts_with("🔓 Bypass mode: <b>ON</b>"))
        })
        .await;
    let bypass = f
        .server
        .runtime
        .state
        .read_json("bypass.json", Value::Null)
        .unwrap();
    f.command(2, 101, "/language@resolved_helper_bot");
    let picker = f
        .wire
        .message("sendMessage", |b| {
            b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:lang:en"
        })
        .await;
    assert_eq!(callback_rows(&picker), [vec!["mn:lang:en", "mn:lang:fa"]]);
    f.callback_from(3, 303, 101, "private", 999, "mn:lang:fa");
    f.callback_from(4, 101, 101, "group", 999, "mn:lang:fa");
    f.callback_from(5, 101, 101, "private", 999, "mn:lang:fa");
    f.command(6, 101, "/language@another_bot fa");
    f.command(7, 202, "/language en");
    let en = f
        .wire
        .message("setMyCommands", |b| b["scope"]["chat_id"] == 202)
        .await;
    assert_eq!(en["commands"], default["commands"]);
    assert_eq!(
        f.count("setMyCommands", |b| b["scope"]["chat_id"] == 101),
        0
    );
    f.callback(8, 101, "mn:lang:fa");
    let fa = f
        .wire
        .message("setMyCommands", |b| b["scope"]["chat_id"] == 101)
        .await;
    assert_eq!(fa["scope"], json!({"type":"chat","chat_id":101}));
    assert_eq!(names(&fa), names(&en));
    for c in fa["commands"].as_array().unwrap() {
        assert!(persian(&c["description"]));
    }
    let button = f
        .wire
        .message("setChatMenuButton", |b| b["chat_id"] == 101)
        .await;
    assert_eq!(button["menu_button"], json!({"type":"commands"}));
    let localized = f
        .wire
        .message("editMessageText", |b| {
            b["chat_id"] == 101
                && b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:bp:1h"
        })
        .await;
    let english_id = f
        .wire
        .sent
        .lock()
        .unwrap()
        .iter()
        .position(|(_, b)| b == &english)
        .unwrap()
        + 1;
    assert_eq!(localized["message_id"], english_id);
    assert_eq!(callback_rows(&localized), callback_rows(&english));
    assert_eq!(
        f.server
            .runtime
            .state
            .read_json("bypass.json", Value::Null)
            .unwrap(),
        bypass
    );
    assert_direction(localized["text"].as_str().unwrap());
    for row in localized["reply_markup"]["inline_keyboard"]
        .as_array()
        .unwrap()
    {
        for label in row.as_array().unwrap() {
            assert!(persian(&label["text"]));
        }
    }
    let fa_picker = f
        .wire
        .message("editMessageText", |b| {
            b["chat_id"] == 101
                && b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:lang:en"
        })
        .await;
    assert_eq!(callback_rows(&fa_picker), callback_rows(&picker));
    assert!(persian(&fa_picker["text"]));
    f.command(9, 202, "/help");
    f.command(10, 101, "/help");
    let help = |b: &Value| {
        b["text"]
            .as_str()
            .is_some_and(|s| s.contains("/reset_always"))
    };
    let en_help = f
        .wire
        .message("sendMessage", |b| b["chat_id"] == 202 && help(b))
        .await;
    let fa_help = f
        .wire
        .message("sendMessage", |b| b["chat_id"] == 101 && help(b))
        .await;
    assert!(
        en_help["text"]
            .as_str()
            .unwrap()
            .contains("Show approval counts")
    );
    assert!(persian(&fa_help["text"]));
    assert_direction(fa_help["text"].as_str().unwrap());
    assert_eq!(
        f.count("setMyCommands", |b| b["scope"]["chat_id"] == 303),
        0
    );
    let grants = json!({"grants":[["fixture","send_message","19"]],"folders":["folder <one>"]});
    f.server
        .runtime
        .state
        .write_json("always-approvals.json", &grants)
        .unwrap();
    for (index, (command, callback)) in [
        ("/always", "mn:rm:a:"),
        ("/folders", "mn:rm:f:"),
        ("/accounts", "mn:ac"),
        ("/reset_always", "mn:ra:y"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = 11 + 2 * index as i64;
        f.command(id, 202, command);
        f.command(id + 1, 101, command);
        let matches_menu = |b: &Value| {
            b["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
                .as_str()
                .is_some_and(|s| s.starts_with(callback))
        };
        let en = f
            .wire
            .message("sendMessage", |b| b["chat_id"] == 202 && matches_menu(b))
            .await;
        let fa = f
            .wire
            .message("sendMessage", |b| b["chat_id"] == 101 && matches_menu(b))
            .await;
        assert!(persian(&fa["text"]));
        assert_direction(fa["text"].as_str().unwrap());
        assert_eq!(callback_rows(&en), callback_rows(&fa));
    }
    f.callback(20, 101, "mn:ra:n");
    let cancel = f
        .wire
        .message("answerCallbackQuery", |b| b["callback_query_id"] == "20")
        .await;
    assert!(persian(&cancel["text"]));
    f.callback(21, 101, "mn:ra:y");
    let stale = f
        .wire
        .message("answerCallbackQuery", |b| b["callback_query_id"] == "21")
        .await;
    assert!(stale["text"].as_str().unwrap().contains("قدیمی"));
    assert_eq!(f.server.runtime.state.always_approvals(), grants);
}

#[tokio::test]
async fn language_switch_keeps_only_bound_revoke_buttons() {
    for (command, key) in [("/always", "grants"), ("/folders", "folders")] {
        let f = Fixture::new(false, Duration::from_secs(4)).await;
        let state = &f.server.runtime.state;
        let mut grants = json!({
            "grants": [["fixture", "send_message", "19"], ["fixture", "send_message", "20"]],
            "folders": ["folder one", "folder two"],
        });
        state.write_json("always-approvals.json", &grants).unwrap();
        f.command(1, 202, command);
        f.command(2, 101, command);
        let english = f.wire.message("sendMessage", |b| b["chat_id"] == 101).await;
        let english_id = f
            .wire
            .sent
            .lock()
            .unwrap()
            .iter()
            .position(|(method, body)| method == "sendMessage" && body == &english)
            .unwrap()
            + 1;
        let callbacks = callback_rows(&english);
        assert_eq!(callbacks.len(), 2);
        assert!(
            english["reply_markup"]["inline_keyboard"][0][0]["text"]
                .as_str()
                .unwrap()
                .contains("Revoke 1")
        );

        grants[key][1] = if key == "grants" {
            json!(["fixture", "send_message", "21"])
        } else {
            json!("folder three")
        };
        state.write_json("always-approvals.json", &grants).unwrap();
        f.command(3, 101, "/language");
        f.wire
            .message("sendMessage", |b| {
                b["chat_id"] == 101
                    && b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:lang:en"
            })
            .await;
        f.callback(4, 101, "mn:lang:fa");
        let localized = f
            .wire
            .message("editMessageText", |b| {
                b["chat_id"] == 101 && b["message_id"] == english_id
            })
            .await;
        assert_eq!(callback_rows(&localized), callbacks[..1]);
        let label = &localized["reply_markup"]["inline_keyboard"][0][0]["text"];
        assert!(persian(label));
        assert!(label.as_str().unwrap().contains("لغو مجوز ۱"));
        assert_eq!(f.count("editMessageText", |b| b["chat_id"] == 202), 0);
        assert_eq!(state.always_approvals(), grants);

        f.callback_from(5, 101, 101, "private", english_id, callbacks[0][0]);
        let removed = f
            .wire
            .message("answerCallbackQuery", |b| b["callback_query_id"] == "5")
            .await;
        assert!(removed["text"].as_str().unwrap().contains("مجوز حذف شد"));
        let mut after = grants.clone();
        after[key] = json!([grants[key][1]]);
        assert_eq!(state.always_approvals(), after);

        state.write_json("always-approvals.json", &grants).unwrap();
        f.callback_from(6, 101, 101, "private", english_id, callbacks[0][0]);
        let replay = f
            .wire
            .message("answerCallbackQuery", |b| b["callback_query_id"] == "6")
            .await;
        assert!(replay["text"].as_str().unwrap().contains("قدیمی"));
        assert_eq!(state.always_approvals(), grants);
    }
}

#[tokio::test]
async fn language_registration_retries_and_reopens_from_disk() {
    let mut f = Fixture::new(false, Duration::from_secs(8)).await;
    f.wire
        .message("setMyCommands", |b| {
            b["scope"]["type"] == "all_private_chats"
        })
        .await;
    *f.wire.fail_next.lock().unwrap() = Some("setChatMenuButton".into());
    f.command(1, 101, "/language fa");
    f.wire
        .message("setChatMenuButton", |b| b["chat_id"] == 101)
        .await;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let signal = f.wire.changed.notified();
            tokio::pin!(signal);
            signal.as_mut().enable();
            if f.count("setChatMenuButton", |b| b["chat_id"] == 101) >= 2 {
                break;
            }
            signal.await;
        }
    })
    .await
    .expect("The language menu must retry after a failed Telegram update");
    f.command(2, 101, "/accounts");
    let accounts = f
        .wire
        .message("sendMessage", |b| {
            b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:ac"
        })
        .await;
    let account_message = f
        .wire
        .sent
        .lock()
        .unwrap()
        .iter()
        .position(|(_, b)| b == &accounts)
        .unwrap()
        + 1;
    *f.wire.held_method.lock().unwrap() = Some("setChatMenuButton".into());
    f.command(3, 101, "/language fa");
    f.wire
        .message("editMessageText", |b| {
            b["message_id"] == account_message
                && b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:ac"
        })
        .await;
    drop(f._worker.take());
    let wire = Arc::new(Wire::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/{token}/{method}", post(bot_api))
        .with_state(Arc::clone(&wire));
    let http = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let root = f.server.runtime.state.root().to_owned();
    let blocked_write = root.join("account-rename-transaction.json");
    let restored = Arc::new(crate::state::State::at(root, vec![]).unwrap());
    let bot =
        crate::safeguard::bot::ApprovalBot::for_loopback(restored, address, Duration::from_secs(8));
    let _guard = bot.start();
    let fa = wire
        .message("setMyCommands", |b| b["scope"]["chat_id"] == 101)
        .await;
    assert!(persian(&fa["commands"][0]["description"]));
    wire.message("setChatMenuButton", |b| b["chat_id"] == 101)
        .await;
    let resumed = wire
        .message("editMessageText", |b| {
            b["chat_id"] == 101
                && b["message_id"] == account_message
                && b["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "mn:ac"
        })
        .await;
    assert!(persian(&resumed["text"]));
    wire.push(json!({"update_id":2,"message":{"from":{"id":101},"chat":{"id":101,"type":"private"},"text":"/status"}}));
    wire.push(json!({"update_id":3,"message":{"from":{"id":202},"chat":{"id":202,"type":"private"},"text":"/status"}}));
    let a = wire.message("sendMessage", |b| b["chat_id"] == 101).await;
    let b = wire.message("sendMessage", |b| b["chat_id"] == 202).await;
    assert!(persian(&a["text"]));
    assert!(b["text"].as_str().unwrap().contains("Approval status"));
    std::fs::create_dir(&blocked_write).unwrap();
    wire.push(json!({"update_id":4,"message":{"from":{"id":101},"chat":{"id":101,"type":"private"},"text":"/language en"}}));
    let failed = wire
        .message("sendMessage", |b| {
            b["text"]
                .as_str()
                .is_some_and(|s| s.contains("زبان ذخیره نشد"))
        })
        .await;
    assert!(persian(&failed["text"]));
    std::fs::remove_dir(blocked_write).unwrap();
    wire.push(json!({"update_id":5,"message":{"from":{"id":101},"chat":{"id":101,"type":"private"},"text":"/language en"}}));
    let en = wire
        .message("setMyCommands", |b| {
            b["scope"]["chat_id"] == 101
                && b["commands"][0]["description"] == "Show pending requests"
        })
        .await;
    assert_eq!(en["scope"]["type"], "chat");
    http.abort();
}

#[tokio::test]
async fn language_switch_refreshes_the_bound_prompt_and_preserves_its_decision() {
    let f = Fixture::new(false, Duration::from_secs(12)).await;
    let task = f.execute("delete_message", delete_args());
    let english = f.prompt().await;
    let code = prompt_code(&english);
    let delivered = f
        .wait_delivery(&code, |state| state.registered.len() == 2)
        .await;
    f.command(1, 101, "/language fa");
    let fa = f
        .wire
        .message("editMessageText", |b| {
            b["chat_id"] == 101
                && b["message_id"] == delivered.registered[&101]
                && persian(&b["text"])
        })
        .await;
    assert_eq!(callback_rows(&english), callback_rows(&fa));
    assert_direction(fa["text"].as_str().unwrap());
    for button in fa["reply_markup"]["inline_keyboard"][0].as_array().unwrap() {
        assert!(persian(&button["text"]));
    }
    let seals = crate::safeguard::sealed::SealedStore::new(Arc::clone(&f.server.runtime.state));
    for prompt in [&english, &fa] {
        assert_eq!(
            seals.redact_text(prompt["text"].as_str().unwrap()),
            crate::safeguard::sealed::HIDDEN_REQUEST
        );
    }
    f.callback(2, 101, &button(&fa, ":deny"));
    let answer = f
        .wire
        .message("answerCallbackQuery", |b| b["callback_query_id"] == "2")
        .await;
    assert!(persian(&answer["text"]));
    assert!(
        task.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("denied")
    );
    assert_eq!(f.calls("channels.deleteMessages"), 0);
    for (owner, localized) in [(101, true), (202, false)] {
        let notice = f
            .wire
            .message("editMessageText", |b| {
                b["chat_id"] == owner && b["reply_markup"]["inline_keyboard"] == json!([])
            })
            .await;
        assert_eq!(persian(&notice["text"]), localized);
    }
}
