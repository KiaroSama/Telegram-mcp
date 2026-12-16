use super::support::*;
use anyhow::Result;
use async_trait::async_trait;
use numera_telegram_mcp::{
    backend::Telegram, safeguard::Safeguard, state::State, tools::messaging,
};
use serde_json::{Value, json};
use std::sync::Arc;

const CHECK: &str = "channels.checkSearchPostsFlood";
const SEARCH: &str = "channels.searchPosts";
const POSTS: &str = "search_public_posts";

fn quota(free: bool, remains: i32) -> Value {
    json!({"query_is_free":free,"remains":remains,"total_daily":10,"wait_till":123,"stars_amount":"5"})
}

#[tokio::test]
async fn public_posts_checks_quota_and_refuses_paid_or_premium_searches() {
    let api = Api::new(vec![(CHECK, quota(false, 1)), (CHECK, quota(false, 0))]);
    for bad in [json!({"query":" "}), json!({"query":"news","limit":101})] {
        assert!(run(&api, POSTS, bad).await.is_err());
    }
    assert!(api.calls().is_empty());
    let checked = run(&api, POSTS, json!({"query":"news","check_only":true}))
        .await
        .unwrap();
    assert_eq!(checked["quota"], quota(false, 1));
    assert_eq!(api.calls(), [(CHECK.to_owned(), json!({"query":"news"}))]);
    let refused = run(&api, POSTS, json!({"query":"news"})).await.unwrap();
    assert_eq!(refused["reason"], "no_free_search_slots");
    assert_eq!(api.calls().len(), 2);
    api.push(CHECK, quota(false, 3));
    api.error(SEARCH, "Telegram RPC 403 PREMIUM_ACCOUNT_REQUIRED");
    let premium = run(&api, POSTS, json!({"query":"news"})).await.unwrap();
    assert_eq!(premium["reason"], "telegram_premium_required");
    assert_eq!(premium["quota"]["remains"], 3);
    assert!(api.calls()[3].1.get("allow_paid_stars").is_none());
    api.error(CHECK, "Telegram RPC 420 FLOOD_WAIT (9)");
    assert!(run(&api, POSTS, json!({"query":"news"})).await.is_err());
}

fn post(id: i64) -> Value {
    json!({"_":"message","id":id,"peer_id":{"_":"peerChannel","channel_id":"7"},"date":432,"message":"post","views":8,"forwards":2})
}

#[tokio::test]
async fn public_posts_pages_are_bound_to_query_and_account_without_leaking_hashes() {
    let first = json!({"_":"messages.messagesSlice","messages":[post(12), {"_":"messageEmpty","id":11}],
        "chats":[{"_":"channel","id":"7","username":"news_channel","access_hash":"77","title":"News"}],
        "search_flood":quota(true, 0)});
    let api = Api::new(vec![
        (CHECK, quota(false, 1)),
        (SEARCH, first),
        (CHECK, quota(true, 0)),
        (SEARCH, messages(vec![post(8)])),
    ]);
    let page = run(&api, POSTS, json!({"query":"news","limit":1}))
        .await
        .unwrap();
    assert_eq!(page["quota"], quota(true, 0));
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    let row = &page["messages"][0];
    assert_eq!(row["channel_username"], "news_channel");
    assert_eq!(row["views"], 8);
    assert_eq!(row["forwards"], 2);
    assert_eq!(
        row["link"],
        format!(
            "https://{}/news_channel/12",
            numera_telegram_mcp::permalinks::link_domain()
        )
    );
    assert!(!page.to_string().contains("access_hash"));
    let cursor = page["next_cursor"].as_str().unwrap();
    for args in [
        json!({"query":"other","cursor":cursor}),
        json!({"query":"news","account":"other","cursor":cursor}),
    ] {
        assert!(run(&api, POSTS, args).await.is_err());
    }
    assert_eq!(api.calls().len(), 2);
    let last = run(&api, POSTS, json!({"query":"news","cursor":cursor}))
        .await
        .unwrap();
    let request = &api.calls()[3].1;
    assert_eq!(request["offset_rate"], 432);
    assert_eq!(request["offset_peer"]["access_hash"], "77");
    assert_eq!(request["offset_id"], 12);
    assert!(request.get("allow_paid_stars").is_none());
    assert_eq!(last["exhausted"], true);
    assert!(last["next_cursor"].is_null());
}

#[tokio::test]
async fn read_bodies_keep_long_entities_but_generic_and_send_limits_stay_small() {
    let body = "a".repeat(16_385);
    let mut row = message(42, &body);
    row["entities"] = json!([{"_":"messageEntityBold","offset":5000,"length":12}]);
    row["reply_to"] = json!({"quote_text":body,"quote_entities":[{"_":"messageEntityItalic","offset":5000,"length":12}]});
    row["poll"] = json!({"text":body});
    row["description"] = json!(body);
    let api = Api::new(vec![("messages.getHistory", messages(vec![row]))]);
    let result = run(&api, "get_history", json!({"chat_id":7}))
        .await
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let guard = Safeguard::new(Arc::new(
        State::at(temp.path().join("state"), vec![]).unwrap(),
    ));
    let clean =
        numera_telegram_mcp::server::results::project_tool_result(&guard, "default", false, result);
    let msg = &clean["messages"][0];
    for text in [
        &msg["message"],
        &msg["reply_to"]["quote_text"],
        &msg["poll"]["text"],
    ] {
        assert_eq!(text.as_str().unwrap().chars().count(), 16_384);
    }
    assert_eq!(msg["entities"][0]["offset"], 5000);
    assert_eq!(msg["reply_to"]["quote_entities"][0]["offset"], 5000);
    assert_eq!(msg["description"].as_str().unwrap().chars().count(), 4096);
    assert!(
        run(
            &api,
            "send_message",
            json!({"chat_id":7,"message":"a".repeat(4097)})
        )
        .await
        .is_err()
    );
    assert_eq!(api.calls().len(), 1);
}

#[test]
fn result_labels_collapse_controls_without_rewriting_transport_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let guard = Safeguard::new(Arc::new(
        State::at(temp.path().join("state"), vec![]).unwrap(),
    ));
    let mut value = json!({"mimeType":"image/png","mime_type":"application/pdf","url":"https://example.test/a%20b","next_cursor":"  raw\n  "});
    value["media"] = json!({"document":{"_":"document","mime_type":"application/pdf\u{202e}"}});
    value["rich_text"] = json!({"_":"textUrl","url":"https://exam\u{200b}ple.test"});
    let names = [
        "sender",
        "file_name",
        "filename",
        "alt",
        "emoticon",
        "link_label",
    ];
    for key in names {
        value[key] = json!("A \t\n\u{200b}B");
    }
    let clean =
        numera_telegram_mcp::server::results::project_tool_result(&guard, "default", false, value);
    for key in names {
        assert_eq!(clean[key], "A B", "{key}");
    }
    assert_eq!(clean["mimeType"], "image/png");
    assert_eq!(clean["mime_type"], "application/pdf");
    assert_eq!(clean["media"]["document"]["mime_type"], "application/pdf");
    assert_eq!(clean["rich_text"]["url"], "https://example.test");
    assert_eq!(clean["url"], "https://example.test/a%20b");
    assert_eq!(clean["next_cursor"], "  raw\n  ");
}

#[tokio::test]
async fn only_voice_and_round_video_notes_promote_valid_duration_without_transcription() {
    let mut rows = vec![];
    for (i, attribute) in [
        json!({"_":"documentAttributeAudio","voice":true,"duration":"12"}),
        json!({"_":"documentAttributeVideo","round_message":true,"duration":3.9}),
        json!({"_":"documentAttributeAudio","voice":true,"duration":0}),
        json!({"_":"documentAttributeAudio","voice":true,"duration":"abc"}),
        json!({"_":"documentAttributeAudio","duration":99}),
        json!({"_":"documentAttributeVideo","duration":99}),
        json!({"_":"documentAttributeVideo","round_message":true,"duration":-2}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = message(i as i64 + 1, if i == 2 { "" } else { "caption" });
        row["media"] = json!({"_":"messageMediaDocument","document":{"_":"document","attributes":[attribute]}});
        rows.push(row);
    }
    let api = Api::new(vec![("messages.getHistory", messages(rows))]);
    let result = run(&api, "get_messages", json!({"chat_id":7}))
        .await
        .unwrap();
    let rows = result["messages"].as_array().unwrap();
    assert_eq!(rows[0]["duration"], 12);
    assert_eq!(rows[1]["duration"], 3);
    assert_eq!(rows[1]["message"], "caption");
    assert_eq!(rows[2]["duration"], 0);
    assert!(rows[3..].iter().all(|row| row.get("duration").is_none()));
    assert_eq!(api.calls().len(), 1);
}

fn channel_api(steps: Vec<(&'static str, Value)>) -> Api {
    Api::new(steps).identity(
        json!(7),
        json!({"_":"inputPeerChannel","channel_id":"7","access_hash":"70"}),
    )
}

#[tokio::test]
async fn context_preserves_forum_replies_and_omits_foreign_peers_and_other_topics() {
    let mut target = post(20);
    target["reply_to"] = json!({"forum_topic":true,"reply_to_top_id":5,"reply_to_msg_id":12});
    let mut external = post(21);
    external["reply_to"] = json!({"reply_to_peer_id":{"_":"peerChannel","channel_id":"8"},"reply_to_msg_id":12,"quote_text":"foreign quote"});
    let mut other = post(22);
    other["reply_to"] = json!({"forum_topic":true,"reply_to_top_id":5,"reply_to_msg_id":13});
    let mut parent = post(12);
    parent["reply_to"] = json!({"forum_topic":true,"reply_to_msg_id":5});
    let mut unrelated = post(13);
    unrelated["reply_to"] = json!({"forum_topic":true,"reply_to_msg_id":6});
    let api = channel_api(vec![
        (
            "messages.getHistory",
            messages(vec![target, external, other]),
        ),
        ("channels.getMessages", messages(vec![unrelated, parent])),
    ]);
    let result = run(
        &api,
        "get_message_context",
        json!({"chat_id":7,"message_id":20}),
    )
    .await
    .unwrap();
    let rows = &result["messages"];
    assert_eq!(rows[0]["topic"], 5);
    assert_eq!(rows[0]["replied_message"]["id"], 12);
    assert_eq!(rows[0]["replied_message"]["topic"], 5);
    assert_eq!(rows[1]["reply_to"]["quote_text"], "foreign quote");
    assert!(rows[1].get("replied_message").is_none());
    assert!(rows[2].get("replied_message").is_none());
    assert_eq!(api.calls()[1].1["id"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn context_skips_external_lookups_and_reuses_local_rows_without_recursion() {
    let mut external = message(1, "quoted");
    external["reply_to"] = json!({"reply_to_peer_id":{"_":"peerUser","user_id":"8"},"reply_to_msg_id":9,"quote_text":"kept"});
    let mut local = message(2, "reply");
    local["reply_to"] =
        json!({"reply_to_peer_id":{"_":"peerUser","user_id":"7"},"reply_to_msg_id":1});
    let api = Api::new(vec![(
        "messages.getHistory",
        messages(vec![external, local]),
    )]);
    let result = run(
        &api,
        "get_message_context",
        json!({"chat_id":7,"message_id":2}),
    )
    .await
    .unwrap();
    assert!(result["messages"][0].get("replied_message").is_none());
    assert_eq!(
        result["messages"][1]["replied_message"]["message"],
        "quoted"
    );
    assert_eq!(api.calls().len(), 1);

    // General posts can lack the forum flag even when the parent is in a named topic.
    let mut general = post(12);
    general["reply_to"] = json!({"reply_to_msg_id":10});
    let mut parent = post(10);
    parent["reply_to"] = json!({"forum_topic":true,"reply_to_msg_id":5});
    let api = channel_api(vec![
        ("messages.getHistory", messages(vec![general])),
        ("channels.getMessages", messages(vec![parent])),
    ]);
    let result = run(
        &api,
        "get_message_context",
        json!({"chat_id":7,"message_id":12}),
    )
    .await
    .unwrap();
    assert!(result["messages"][0].get("replied_message").is_none());
}

#[tokio::test]
async fn rich_document_blocks_exclude_inline_images_and_custom_emoji() {
    let mut row = message(7, "");
    row["rich_message"] = json!({"blocks":[
        {"_":"pageBlockDocument","document_id":"23"},
        {"_":"pageBlockParagraph","text":{"_":"textImage","document_id":"24"}},
        {"_":"pageBlockParagraph","text":{"_":"textCustomEmoji","document_id":"25","alt":"ok"}},
        {"_":"pageBlockParagraph","text":{"_":"textUrl","url":"https://exam\u{200b}ple.test","text":{"_":"textPlain","text":"url"}}}
    ],"documents":[{"id":"23"}]});
    let api = Api::new(vec![("messages.getRichMessage", messages(vec![row]))]);
    let result = run(
        &api,
        "read_rich_message",
        json!({"chat_id":7,"message_id":7}),
    )
    .await
    .unwrap();
    assert_eq!(
        result["media"],
        json!([{"kind":"document","id":"23","available":true}])
    );
    assert_eq!(result["links"], json!(["https://example.test"]));
}

#[tokio::test]
async fn exact_reads_batch_at_one_hundred_preserving_order_and_missing_ids() {
    for channel in [true, false] {
        let mut ids: Vec<i64> = (1..=102).rev().collect();
        ids.push(102);
        let mut first = (3..=102)
            .map(|id| {
                if channel {
                    post(id)
                } else {
                    message(id, "row")
                }
            })
            .collect::<Vec<_>>();
        first[4]["peer_id"] = json!({"_":"peerUser","user_id":"8"});
        let second = if channel { post(1) } else { message(1, "row") };
        let method = if channel {
            "channels.getMessages"
        } else {
            "messages.getMessages"
        };
        let steps = vec![(method, messages(first)), (method, messages(vec![second]))];
        let api = if channel {
            channel_api(steps)
        } else {
            Api::new(steps)
        };
        let result = run(&api, "get_messages", json!({"chat_id":7,"message_ids":ids}))
            .await
            .unwrap();
        assert_eq!(api.calls()[0].1["id"].as_array().unwrap().len(), 100);
        assert_eq!(api.calls()[1].1["id"].as_array().unwrap().len(), 2);
        assert_eq!(result["returned"], 100);
        assert_eq!(result["messages"][0]["id"], 102);
        assert_eq!(result["messages"][99]["id"], 1);
        assert_eq!(result["missing_ids"], json!([7, 2]));
    }
}

fn bulk(n: i64) -> Value {
    json!({"chat_id":7,"from_chat_id":7,"to_chat_id":8,"message_ids":(1..=n).collect::<Vec<_>>()})
}

fn page(first: i64, last: i64) -> Value {
    messages((first..=last).map(|id| message(id, "row")).collect())
}

#[tokio::test]
async fn bulk_writes_validate_all_source_ids_before_the_first_mutation() {
    for tool in ["delete_messages_bulk", "forward_messages"] {
        let api = Api::new(vec![
            ("messages.getMessages", page(1, 100)),
            ("messages.getMessages", page(101, 102)),
        ]);
        assert!(run(&api, tool, bulk(1001)).await.is_err());
        assert!(api.calls().is_empty());
        let error = run(&api, tool, bulk(103)).await.unwrap_err();
        assert!(error.to_string().contains("103"));
        assert_eq!(api.calls().len(), 2);
        assert_eq!(api.calls()[0].1["id"].as_array().unwrap().len(), 100);
        assert_eq!(api.calls()[1].1["id"].as_array().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn bulk_delete_batches_private_preflight_and_reports_unconfirmed_channel_progress() {
    let api = Api::new(vec![
        ("messages.getMessages", page(1, 100)),
        ("messages.getMessages", page(101, 103)),
        ("messages.deleteMessages", json!({"pts_count":99})),
        ("messages.deleteMessages", json!({"pts_count":3})),
    ]);
    let result = run(&api, "delete_messages_bulk", bulk(103)).await.unwrap();
    assert_eq!(result["pts_count"], 102);
    assert_eq!(result["acknowledged_ids"], 103);
    assert_eq!(api.calls()[2].1["id"].as_array().unwrap().len(), 100);
    assert_eq!(api.calls()[3].1["id"], json!([101, 102, 103]));
    assert_eq!(api.calls()[3].1["revoke"], true);
    let api = channel_api(vec![("channels.deleteMessages", json!({"pts_count":100}))]);
    api.error("channels.deleteMessages", "CHAT_ADMIN_REQUIRED");
    let error = run(&api, "delete_messages_bulk", bulk(250))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("100 acknowledged") && error.contains("200 submitted"));
    assert!(error.contains("CHAT_ADMIN_REQUIRED"));
    assert_eq!(api.calls().len(), 2);
}

struct ForwardApi(Api);

#[async_trait]
impl Telegram for ForwardApi {
    async fn invoke(&self, method: &str, params: Value) -> Result<Value> {
        let mut result = self.0.invoke(method, params.clone()).await?;
        if method == "messages.forwardMessages" {
            let mut updates = vec![json!({"_":"updateMessageID","random_id":"unrelated","id":999})];
            for (i, nonce) in params["random_id"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .rev()
            {
                updates.push(json!({"_":"updateMessageID","random_id":nonce,"id":1000 + params["id"][i].as_i64().unwrap()}));
            }
            result["updates"] = json!(updates);
        }
        Ok(result)
    }
    async fn resolve_peer(&self, input: &Value) -> Result<Value> {
        self.0.resolve_peer(input).await
    }
}

#[tokio::test]
async fn large_forward_keeps_album_siblings_and_matches_only_request_nonces() {
    let mut first = page(1, 100);
    first["messages"][99]["grouped_id"] = json!("32");
    let mut second = page(101, 103);
    second["messages"][1]["grouped_id"] = json!("32");
    let api = ForwardApi(Api::new(vec![
        ("messages.getMessages", first),
        ("messages.getMessages", second),
        ("messages.forwardMessages", updates()),
        ("messages.forwardMessages", updates()),
    ]));
    let mut args = bulk(103);
    args["topic_id"] = json!(89);
    args["drop_author"] = json!(true);
    let result = messaging::call(&api, "forward_messages", &args)
        .await
        .unwrap()
        .unwrap();
    let calls = api.0.calls();
    assert_eq!(calls[2].1["id"].as_array().unwrap().len(), 99);
    assert_eq!(calls[3].1["id"], json!([100, 102, 101, 103]));
    assert_eq!(calls[3].1["top_msg_id"], 89);
    assert_eq!(calls[3].1["drop_author"], true);
    let sent = result["sent_message_ids"].as_array().unwrap();
    assert_eq!(sent.len(), 103);
    assert_eq!(sent[0], 1001);
    assert_eq!(sent[100], 1102);
    assert_eq!(sent[102], 1103);
}

#[tokio::test]
async fn later_forward_failure_reports_prior_destinations_without_retrying() {
    let api = ForwardApi(Api::new(vec![
        ("messages.getMessages", page(1, 100)),
        ("messages.getMessages", page(101, 103)),
        ("messages.forwardMessages", updates()),
    ]));
    api.0.error("messages.forwardMessages", "FLOOD_WAIT (37)");
    let error = messaging::call(&api, "forward_messages", &bulk(103))
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(error.contains("100 acknowledged") && error.contains("103 submitted"));
    assert!(error.contains("1001") && error.contains("1100") && error.contains("FLOOD_WAIT"));
    assert_eq!(api.0.calls().len(), 4);

    let api = Api::new(vec![
        ("messages.getMessages", page(1, 100)),
        ("messages.getMessages", page(101, 101)),
        ("messages.forwardMessages", updates()),
        ("messages.forwardMessages", updates()),
    ]);
    let result = run(&api, "forward_messages", bulk(101)).await.unwrap();
    assert_eq!(
        result["acknowledged_source_ids"].as_array().unwrap().len(),
        101
    );
    assert_eq!(result["unconfirmed_source_ids"], bulk(101)["message_ids"]);
    assert_eq!(result["sent_message_ids"], json!([]));
}

#[tokio::test]
async fn get_drafts_projects_account_wide_drafts_with_fidelity_and_skips_empty() {
    let text = " \u{202e}\u{1f680}\r\nNext  ";
    let entities = json!([{"_":"messageEntityCustomEmoji","offset":2,"length":2,"document_id":"9223372036854775807"}]);
    let peer = json!({"_":"peerChannel","channel_id":"7"});
    let response = json!({"_":"updates","date":123,"seq":2,"updates":[
        {"_":"updateDraftMessage","peer":peer,"top_msg_id":5,"saved_peer_id":{"_":"peerChat","chat_id":9},
         "draft":{"_":"draftMessage","message":text,"entities":entities,"date":120,"no_webpage":true,
         "invert_media":true,"media":{},"effect":"123","reply_to":{"reply_to_msg_id":8,"top_msg_id":6}}},
        {"_":"updateDraftMessage","peer":peer,"draft":{"_":"draftMessageEmpty"}},
        {"_":"updateDraftMessage","peer":{"_":"peerUser","user_id":7},
         "draft":{"_":"draftMessage","message":"","date":121,"reply_to":{"reply_to_msg_id":11,"top_msg_id":4}}},
        {"_":"updateOther","peer":peer,"draft":{"_":"draftMessage","message":"ignored"}}
    ],"chats":[{"_":"channel","id":7,"title":"Forum","megagroup":true,
        "usernames":[{"active":false,"username":"old"},{"active":true,"username":"current"}]}],
       "users":[{"_":"user","id":"7","first_name":"Test","last_name":"User"}]});
    let api = Api::new(vec![("messages.getAllDrafts", response.clone())]);
    let value = run(&api, "get_drafts", json!({})).await.unwrap();
    assert_eq!(api.calls()[0].1, json!({}));
    for field in ["_", "updates", "chats", "users", "date", "seq"] {
        assert_eq!(value[field], response[field]);
    }
    let temp = tempfile::tempdir().unwrap();
    let guard = Safeguard::new(Arc::new(
        State::at(temp.path().join("state"), vec![]).unwrap(),
    ));
    let clean =
        numera_telegram_mcp::server::results::project_tool_result(&guard, "default", false, value);
    assert_eq!(clean["count"], 2);
    assert_eq!(clean["untrusted_content"], true);
    assert_eq!(
        clean["drafts"][0],
        json!({
            "chat_id":"-1000000000007","chat_name":"Forum","username":"current","chat_type":"supergroup",
            "topic_id":5,"saved_peer_id":"-9","message":"\u{1f680}\nNext","text_fidelity":text,
            "entities":entities,"date":120,"no_webpage":true,"invert_media":true,"has_media":true,
            "reply_to_msg_id":8,"effect":"123"
        })
    );
    assert_eq!(
        clean["drafts"][1],
        json!({
            "chat_id":"7","chat_name":"Test User","username":null,"chat_type":"private",
            "topic_id":4,"saved_peer_id":null,"message":"","text_fidelity":"","entities":[],"date":121,
            "no_webpage":false,"invert_media":false,"has_media":false,"reply_to_msg_id":11,"effect":null
        })
    );
}

#[tokio::test]
async fn get_drafts_reads_single_chat_and_forum_topic_drafts_and_rejects_orphan_topic() {
    let channel = json!({"_":"inputPeerChannel","channel_id":"7","access_hash":"13"});
    let peer = json!({"_":"peerChannel","channel_id":"7"});
    let saved = json!({"_":"inputPeerSelf"});
    let text = "  saved\u{202e}  ";
    let draft = json!({"_":"draftMessage","message":text,"date":100,
        "entities":[{"_":"messageEntityBold","offset":2,"length":5}]});
    let dialogs = "messages.getPeerDialogs";
    let topics = "messages.getForumTopicsByID";
    let api = Api::new(vec![
        (dialogs,json!({"dialogs":[
            {"_":"dialog","peer":peer,"draft":{"_":"draftMessage","message":"other"}},
            {"_":"dialog","peer":{"_":"peerUser","user_id":7},"draft":draft}],
            "users":[{"_":"user","id":"7","self":true,"first_name":"Test"}]})),
        (topics,json!({"topics":[
            {"_":"forumTopic","id":5,"peer":{"_":"peerChannel","channel_id":8},"draft":{"_":"draftMessage","message":"wrong chat"}},
            {"_":"forumTopic","id":9,"peer":peer,"draft":{"_":"draftMessage","message":"wrong topic"}},
            {"_":"forumTopic","id":5,"peer":peer,"draft":draft}]})),
        (dialogs,json!({"dialogs":[{"_":"dialog","peer":peer,"draft":{"_":"draftMessageEmpty"}}]})),
        (topics,json!({"topics":[]})),
    ]).identity(json!("me"),saved.clone()).identity(json!("@forum"),channel.clone());
    assert!(
        run(&api, "get_drafts", json!({"topic_id":5}))
            .await
            .unwrap_err()
            .to_string()
            .contains("chat_id")
    );
    for topic in [json!(0), json!(2147483648_i64), json!("5")] {
        assert!(
            run(
                &api,
                "get_drafts",
                json!({"chat_id":"@forum","topic_id":topic})
            )
            .await
            .is_err()
        );
    }
    assert!(api.calls().is_empty());
    let temp = tempfile::tempdir().unwrap();
    let guard = Safeguard::new(Arc::new(
        State::at(temp.path().join("state"), vec![]).unwrap(),
    ));
    for (args, id) in [
        (json!({"chat_id":"me"}), "7"),
        (json!({"chat_id":"@forum","topic_id":5}), "-1000000000007"),
    ] {
        let value = run(&api, "get_drafts", args.clone()).await.unwrap();
        let clean = numera_telegram_mcp::server::results::project_tool_result(
            &guard, "default", false, value,
        );
        assert_eq!(clean["chat_id"], id);
        assert_eq!(clean["topic_id"], args["topic_id"]);
        assert_eq!(clean["count"], 1);
        assert_eq!(clean["has_draft"], true);
        assert_eq!(clean["untrusted_content"], true);
        assert_eq!(clean["drafts"], json!([clean["draft"]]));
        assert_eq!(clean["draft"]["message"], "saved");
        assert_eq!(clean["draft"]["text_fidelity"], text);
        assert_eq!(clean["draft"]["entities"], draft["entities"]);
    }
    assert_eq!(
        api.calls()[0].1,
        json!({"peers":[{"_":"inputDialogPeer","peer":saved}]})
    );
    assert_eq!(api.calls()[1].1, json!({"peer":channel,"topics":[5]}));
    for topic in [1, 5] {
        let result = run(
            &api,
            "get_drafts",
            json!({"chat_id":"@forum","topic_id":topic}),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            json!({"chat_id":"-1000000000007","topic_id":topic,"has_draft":false,
            "draft":null,"drafts":[],"count":0,"untrusted_content":true})
        );
    }
}

#[tokio::test]
async fn spam_reports_require_explicit_peer_eligibility_and_confirmation() {
    assert!(numera_telegram_mcp::safeguard::tables::FREE_WRITES.contains(&"report_spam"));
    for flag in [Value::Null, json!(false), json!("true")] {
        let api = Api::new(vec![(
            "messages.getPeerSettings",
            json!({"settings":{"report_spam":flag}}),
        )]);
        assert!(
            run(&api, "report_spam", json!({"chat_id":7}))
                .await
                .is_err()
        );
        assert_eq!(api.calls().len(), 1);
    }
    for accepted in [false, true] {
        let api = Api::new(vec![
            (
                "messages.getPeerSettings",
                json!({"settings":{"report_spam":true}}),
            ),
            ("messages.reportSpam", json!(accepted)),
        ]);
        let result = run(&api, "report_spam", json!({"chat_id":7})).await;
        if accepted {
            assert_eq!(result.unwrap(), json!({"reported":true,"chat_id":7}));
        } else {
            assert!(result.unwrap_err().to_string().contains("confirm"));
        }
        assert_eq!(api.calls()[0].1, api.calls()[1].1);
    }
}
