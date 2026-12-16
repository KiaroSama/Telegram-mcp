use super::common::{Mock, run};
use numera_telegram_mcp::server::access::AccessPolicy;
use serde_json::{Value, json};

#[tokio::test]
async fn common_chats_keeps_raw_default_and_validates_lossless_bare_cursors() {
    let api = Mock::new();
    let raw = json!({"_":"messages.chats","chats":[{"_":"chat","id":"9","title":"Fixture"}]});
    api.reply("messages.getCommonChats", raw.clone());
    assert_eq!(
        run(&api, "get_common_chats", json!({"user_id":8}))
            .await
            .unwrap(),
        raw
    );
    api.reply("messages.getCommonChats", raw.clone());
    assert_eq!(
        run(
            &api,
            "get_common_chats",
            json!({"user_id":8,"format":"raw","max_id":"9223372036854775807"})
        )
        .await
        .unwrap(),
        raw
    );
    assert_eq!(api.sent("messages.getCommonChats")[1]["max_id"], i64::MAX);
    for max_id in [
        json!(-1),
        json!("-1"),
        json!("+1"),
        json!("1 "),
        json!("9223372036854775808"),
        json!(1.5),
    ] {
        assert!(
            run(
                &api,
                "get_common_chats",
                json!({"user_id":8,"max_id":max_id})
            )
            .await
            .is_err()
        );
    }
    assert!(
        run(
            &api,
            "get_common_chats",
            json!({"user_id":8,"format":"json"})
        )
        .await
        .is_err()
    );
    assert_eq!(api.sent("messages.getCommonChats").len(), 2);
}

#[tokio::test]
async fn summary_keeps_order_and_advances_after_hidden_predecessors() {
    let api = Mock::new();
    api.reply("messages.getCommonChats", json!({"_":"messages.chatsSlice","count":8,"chats":[
        {"_":"channel","id":"7","title":"Community","megagroup":true,"username":"community","participants_count":42},
        {"_":"channel","id":"7","title":"Duplicate"},
        {"_":"chat","id":"7","title":"Unrelated basic group"},
        {"_":"chat","id":"9007199254740993","title":"Old group","migrated_to":{"_":"inputChannel","channel_id":"7","access_hash":"70"}}
    ]}));
    api.reply(
        "messages.getCommonChats",
        json!({"_":"messages.chats","chats":[{"_":"channel","id":"6","title":"Broadcast"}]}),
    );
    api.reply(
        "messages.getCommonChats",
        json!({"_":"messages.chats","chats":[]}),
    );
    let first = run(
        &api,
        "get_common_chats",
        json!({"user_id":8,"format":"summary"}),
    )
    .await
    .unwrap();
    assert_eq!(
        first["chats"],
        json!([
            {"chat_id":"-1000000000007","name":"Community","type":"supergroup","username":"community","member_count":42},
            {"chat_id":"-7","name":"Unrelated basic group","type":"group","username":null,"member_count":null}
        ])
    );
    assert_eq!(first["returned"], 2);
    assert_eq!(first["total"], 8);
    assert_eq!(first["next_max_id"], "9007199254740993");
    assert_eq!(first["has_more"], true);
    let second = run(
        &api,
        "get_common_chats",
        json!({"user_id":8,"format":"summary","max_id":first["next_max_id"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        api.sent("messages.getCommonChats")[1]["max_id"],
        9_007_199_254_740_993i64
    );
    assert_eq!(second["chats"][0]["type"], "channel");
    assert_eq!(second["next_max_id"], "6");
    assert_eq!(second["has_more"], true);
    let exhausted = run(
        &api,
        "get_common_chats",
        json!({"user_id":8,"format":"summary","max_id":second["next_max_id"]}),
    )
    .await
    .unwrap();
    assert_eq!(exhausted["next_max_id"], Value::Null);
    assert_eq!(exhausted["has_more"], false);
}

#[tokio::test]
async fn common_chat_allowlist_uses_whole_canonical_id_in_both_formats() {
    let api = Mock::new();
    api.set_peer(
        "@allowed",
        json!({"_":"inputPeerChannel","channel_id":"7","access_hash":"70"}),
    );
    let policy = AccessPolicy::parse(Some("8,@allowed,-1000000000006:5")).unwrap();
    let raw = json!({"_":"messages.chatsSlice","count":10,"chats":[
        {"_":"channel","id":"7","title":"Allowed"},
        {"_":"channel","id":"6","title":"Only one topic","username":"allowed"},
        {"_":"channel","id":"5","title":"Denied","username":"allowed"}
    ]});
    for format in ["raw", "summary"] {
        let args = json!({"user_id":8,"format":format});
        let scoped = policy
            .scoped("get_common_chats", &args, &api)
            .await
            .unwrap();
        api.reply("messages.getCommonChats", raw.clone());
        let mut result = run(&api, "get_common_chats", args).await.unwrap();
        scoped.filter_for("get_common_chats", &mut result).unwrap();
        assert_eq!(result["chats"].as_array().unwrap().len(), 1);
        if format == "raw" {
            assert_eq!(result["chats"][0]["id"], "7");
            assert_eq!(result["count"], 1);
        } else {
            assert_eq!(result["chats"][0]["chat_id"], "-1000000000007");
            assert_eq!(result["total"], Value::Null);
        }
    }
    let args = json!({"user_id":8,"format":"summary"});
    let scoped = AccessPolicy::parse(Some("8,-1000000000006:5")).unwrap();
    api.reply("messages.getCommonChats", raw);
    let mut page = run(&api, "get_common_chats", args).await.unwrap();
    scoped.filter_for("get_common_chats", &mut page).unwrap();
    assert_eq!(page["chats"], json!([]));
    assert_eq!(page["returned"], 0);
    assert_eq!(page["next_max_id"], "5");
    assert_eq!(page["has_more"], true);
}
