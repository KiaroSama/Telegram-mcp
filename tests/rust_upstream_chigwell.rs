use anyhow::{Result, bail};
use async_trait::async_trait;
use grammers_session::{
    types::UpdatesState,
    updates::{MessageBoxes, UpdatesLike},
};
use numera_telegram_mcp::{backend::Telegram, server, tools};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex};

#[derive(Default)]
struct Fixture {
    replies: Mutex<VecDeque<(&'static str, Value)>>,
    calls: Mutex<Vec<(&'static str, Value)>>,
}

impl Fixture {
    fn with<const N: usize>(replies: [(&'static str, Value); N]) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            ..Self::default()
        }
    }
}

#[async_trait]
impl Telegram for Fixture {
    async fn resolve_peer(&self, _: &Value) -> Result<Value> {
        Ok(json!({"_":"inputPeerUser","user_id":"7","access_hash":"8"}))
    }

    async fn invoke(&self, method: &str, args: Value) -> Result<Value> {
        let Some((expected, reply)) = self.replies.lock().unwrap().pop_front() else {
            bail!("Unexpected Telegram method: {method}");
        };
        assert_eq!(method, expected);
        self.calls.lock().unwrap().push((expected, args));
        Ok(reply)
    }
}

#[tokio::test]
async fn bare_dialog_title_is_authorized_by_its_resolved_identity_not_the_title_text() {
    let api = Fixture::default();
    let args = json!({"chat_id":"Fixture title"});
    let allowed = server::access::AccessPolicy::parse(Some("7")).unwrap();
    assert!(allowed.check("get_messages", &args, &api).await.is_ok());
    let denied = server::access::AccessPolicy::parse(Some("8")).unwrap();
    assert!(denied.check("get_messages", &args, &api).await.is_err());
}

#[tokio::test]
async fn message_read_reports_distinct_kinds_without_changing_text_or_utf16_entities() {
    let text = "  سلام 🙂\nline  ";
    let entities = json!([
        {"_":"messageEntityTextUrl","offset":10,"length":4,"url":"https://example.com"},
        {"_":"messageEntityCustomEmoji","offset":7,"length":2,"document_id":"9007199254740993"},
        {"_":"messageEntityBold","offset":2,"length":4},
        {"_":"messageEntityBold","offset":10,"length":4},
        {"_":"messageEntityStrike","offset":10,"length":4}
    ]);
    let formatted = json!({"_":"message","id":1,"message":text,"entities":entities});
    let plain = json!({"_":"message","id":2,"message":"plain","entities":null});
    let api = Fixture::with([(
        "messages.getHistory",
        json!({"messages":[formatted, plain]}),
    )]);
    let result = tools::call(&api, "get_messages", &json!({"chat_id":7}))
        .await
        .unwrap();
    let rows = result["messages"].as_array().unwrap();
    assert_eq!(rows[0]["message"], text);
    assert_eq!(rows[0]["entities"], entities);
    assert_eq!(
        rows[0]["formatting"],
        json!(["bold", "custom_emoji", "strikethrough", "text_url"])
    );
    assert_eq!(rows[1], plain);
    let public = numera_telegram_mcp::sanitize::sanitize_value(result);
    assert_eq!(public["messages"][0]["message"], text.trim());
    assert_eq!(public["messages"][0]["entities"][1]["offset"], 5);
    assert_eq!(public["messages"][0]["entities"][1]["length"], 2);
}

#[tokio::test]
async fn message_read_rebases_utf16_and_links_the_message_peer() {
    let row = |peer: Value| {
        json!({"_":"message","id":9,"peer_id":peer,"message":"A\u{202e}🙂B","entities":[
        {"_":"messageEntityCustomEmoji","offset":2,"length":2,"document_id":"9007199254740993"},
        {"_":"messageEntityBold","offset":1,"length":1}],
        "reply_to":{"quote_text":"A\u{202e}B","quote_entities":[{"_":"messageEntityItalic","offset":2,"length":1}]}})
    };
    let api = Fixture::with([(
        "messages.getHistory",
        json!({"messages":[
        row(json!({"_":"peerChannel","channel_id":"7"})),
        row(json!({"_":"peerChannel","channel_id":"12345678901"})),
        row(json!({"_":"peerChat","chat_id":"7"}))],
        "chats":[{"_":"channel","id":7,"username":"publicchat"}]}),
    )]);
    let result = tools::call(&api, "get_messages", &json!({"chat_id":7}))
        .await
        .unwrap();
    let rows = result["messages"].as_array().unwrap();
    assert_eq!(rows[0]["message"], "A🙂B");
    assert_eq!(
        rows[0]["entities"],
        json!([{"_":"messageEntityCustomEmoji","offset":1,"length":2,"document_id":"9007199254740993"}])
    );
    assert_eq!(rows[0]["reply_to"]["quote_text"], "AB");
    assert_eq!(rows[0]["reply_to"]["quote_entities"][0]["offset"], 1);
    let host = numera_telegram_mcp::permalinks::link_domain();
    assert_eq!(rows[0]["permalink"], format!("https://{host}/publicchat/9"));
    assert_eq!(
        rows[1]["permalink"],
        format!("https://{host}/c/12345678901/9")
    );
    assert!(rows[2].get("permalink").is_none());
}

#[test]
fn pinned_grammers_marks_a_disconnect_for_difference_on_the_existing_update_cursor() {
    let mut boxes = MessageBoxes::load(UpdatesState {
        pts: 17,
        qts: 0,
        date: 1700000000,
        seq: 2,
        channels: vec![],
    });
    let initial = boxes.get_difference().unwrap();
    assert_eq!(initial.pts, 17);
    boxes.apply_difference(grammers_tl_types::enums::updates::Difference::Empty(
        grammers_tl_types::types::updates::DifferenceEmpty {
            date: 1700000001,
            seq: 3,
        },
    ));
    assert!(boxes.get_difference().is_none());
    assert!(
        boxes
            .process_updates(UpdatesLike::ConnectionClosed)
            .is_err()
    );
    let reconnect = boxes.get_difference().unwrap();
    assert_eq!(reconnect.pts, 17);
    assert_eq!(reconnect.date, 1700000001);
}

#[tokio::test]
async fn private_chat_leave_explains_membership_without_dispatching_a_mutation() {
    let api = Fixture::default();
    let error = tools::call(&api, "leave_chat", &json!({"chat_id":7}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Private chats have no membership to leave"));
    assert!(error.contains("delete_chat"));
    assert!(api.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn photo_id_is_exact_and_missing_or_malformed_ids_never_delete_the_current_photo() {
    let id = "9007199254740993";
    let saved = json!({"_":"photo","id":id,"access_hash":"9","file_reference":[3,4]});
    let first: Vec<_> = (1..=100)
        .map(|id| json!({"_":"photo","id":id.to_string()}))
        .collect();
    let api = Fixture::with([
        ("photos.getUserPhotos", json!({"photos":first})),
        ("photos.getUserPhotos", json!({"photos":[saved]})),
        ("photos.deletePhotos", json!([id])),
    ]);
    tools::call(&api, "delete_profile_photo", &json!({"photo_id":id}))
        .await
        .unwrap();
    {
        let calls = api.calls.lock().unwrap();
        assert_eq!(calls[0].1["limit"], 100);
        assert_eq!(calls[1].1["offset"], 100);
        assert_eq!(calls[2].1["id"][0]["id"], id);
        assert_eq!(calls[2].1["id"][0]["file_reference"], json!([3, 4]));
    }

    let defaults = Fixture::with([
        ("photos.getUserPhotos", json!({"photos":[saved]})),
        ("photos.deletePhotos", json!([id])),
    ]);
    tools::call(&defaults, "delete_profile_photo", &json!({}))
        .await
        .unwrap();
    assert_eq!(defaults.calls.lock().unwrap()[0].1["limit"], 1);

    let missing = Fixture::with([("photos.getUserPhotos", json!({"photos":[saved]}))]);
    let error = tools::call(&missing, "delete_profile_photo", &json!({"photo_id":"99"}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("No matching profile photo"));
    assert_eq!(missing.calls.lock().unwrap().len(), 1);
    for photo_id in [json!(0), json!("not-a-number")] {
        let invalid = Fixture::default();
        assert!(
            tools::call(
                &invalid,
                "delete_profile_photo",
                &json!({"photo_id":photo_id})
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("photo_id")
        );
        assert!(invalid.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn contact_export_keeps_only_allowed_rows_and_drops_excluded_phone_numbers() {
    let api = Fixture::with([(
        "contacts.getContacts",
        json!({"users":[
            {"_":"user","id":"7","first_name":"Allowed","phone":"70001"},
            {"_":"user","id":"9","first_name":"Excluded","phone":"90001"}
        ]}),
    )]);
    let mut exported = tools::call(&api, "export_contacts", &json!({}))
        .await
        .unwrap();
    assert_eq!(exported["results"].as_array().unwrap().len(), 2);
    server::access::AccessPolicy::parse(Some("7"))
        .unwrap()
        .filter_for("export_contacts", &mut exported)
        .unwrap();
    let rows = exported["results"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "7");
    assert!(!exported.to_string().contains("90001"));
}

#[test]
fn catalogue_exposes_exact_photo_ids_and_local_audio_with_no_account_selector() {
    let catalogue: Vec<Value> =
        serde_json::from_str(include_str!("../resources/tool-catalogue.json")).unwrap();
    let delete = catalogue
        .iter()
        .find(|t| t["name"] == "delete_profile_photo")
        .unwrap();
    let schema = delete["inputSchema"].as_object().unwrap();
    let mut with_id = json!({"photo_id":"9007199254740993"});
    server::validate_arguments(&mut with_id, schema).unwrap();
    assert_eq!(with_id["photo_id"], "9007199254740993");
    server::validate_arguments(&mut json!({}), schema).unwrap();

    let audio = catalogue
        .iter()
        .find(|t| t["name"] == "transcribe_audio")
        .unwrap();
    assert_eq!(audio["inputSchema"]["required"], json!(["file_path"]));
    assert!(audio["inputSchema"]["properties"].get("account").is_none());
    assert_eq!(audio["annotations"]["readOnlyHint"], true);
    assert_eq!(audio["annotations"]["openWorldHint"], false);
    assert!(tools::messaging::TOOL_NAMES.contains(&"transcribe_audio"));
}

#[tokio::test]
async fn chigwell_tools_repeat_periods_and_when_online_constraints() {
    use numera_telegram_mcp::tools::messaging::helpers::*;

    // Extended repeat intervals and aliases (#6 / Item 6).
    for (input, expected, label) in [
        ("daily", Some(86_400), Some("daily")),
        ("weekly", Some(604_800), Some("weekly")),
        ("biweekly", Some(1_209_600), Some("biweekly")),
        ("every_2_weeks", Some(1_209_600), Some("biweekly")),
        ("monthly", Some(2_592_000), Some("monthly")),
        ("every_3_months", Some(7_862_400), Some("every_3_months")),
        ("quarterly", Some(7_862_400), Some("every_3_months")),
        ("every_6_months", Some(15_724_800), Some("every_6_months")),
        ("semiannually", Some(15_724_800), Some("every_6_months")),
        ("yearly", Some(31_536_000), Some("yearly")),
        ("annually", Some(31_536_000), Some("yearly")),
        ("never", None, None),
        ("off", None, None),
    ] {
        let parsed = repeat(&json!({"repeat": input})).unwrap();
        assert_eq!(parsed, expected, "repeat({input})");
        assert_eq!(repeat_label(parsed), label);
    }

    // when_online constant & strict validation (Item 7).
    assert_eq!(SCHEDULE_WHEN_ONLINE, 0x7FFF_FFFE);
    assert_eq!(
        schedule_or_when_online(&json!({"when_online": true}), "when").unwrap(),
        (Some(SCHEDULE_WHEN_ONLINE), true)
    );
    assert_eq!(
        schedule_or_when_online(&json!({"when": "when_online"}), "when").unwrap(),
        (Some(SCHEDULE_WHEN_ONLINE), true)
    );
    assert!(
        schedule_or_when_online(&json!({"when_online": true, "when": 1900000000}), "when").is_err()
    );

    let user_peer = json!({"_":"inputPeerUser","user_id":"7","access_hash":"8"});
    let chat_peer = json!({"_":"inputPeerChat","chat_id":"10"});
    let channel_peer = json!({"_":"inputPeerChannel","channel_id":"20","access_hash":"30"});
    let self_peer = json!({"_":"inputPeerSelf"});
    assert!(validate_when_online(&user_peer, true, None).is_ok());
    assert!(validate_when_online(&user_peer, true, Some(86_400)).is_err());
    assert!(validate_when_online(&chat_peer, true, None).is_err());
    assert!(validate_when_online(&channel_peer, true, None).is_err());
    assert!(validate_when_online(&self_peer, true, None).is_err());
    assert!(
        format_schedule_error(anyhow::anyhow!("RPC 400 SCHEDULE_STATUS_PRIVATE"))
            .to_string()
            .contains("SCHEDULE_STATUS_PRIVATE")
    );

    let annotated = annotate_scheduled_history(json!({"messages":[
        {"id": 1, "date": SCHEDULE_WHEN_ONLINE},
        {"id": 2, "date": 1900000000, "schedule_repeat_period": 2592000}
    ]}));
    assert_eq!(annotated["messages"][0]["schedule_mode"], "when_online");
    assert_eq!(annotated["messages"][1]["schedule_mode"], "scheduled");
    assert_eq!(annotated["messages"][1]["repeat_label"], "monthly");

    // #629: get_messages validates page >= 1 and page_size >= 1.
    let api_empty = Fixture::default();
    assert!(
        tools::call(&api_empty, "get_messages", &json!({"chat_id":"7","page":0}))
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        tools::call(
            &api_empty,
            "get_messages",
            &json!({"chat_id":"7","page_size":0})
        )
        .await
        .unwrap()
        .is_err()
    );

    // #634: send_scheduled_messages_now + #632: list_stories/get_stories_feed + #636: get_post_comments.
    let api = Fixture::with([
        (
            "messages.sendScheduledMessages",
            json!({"_":"updates","updates":[]}),
        ),
        (
            "stories.getAllStories",
            json!({"_":"stories.allStories","has_more":false,"count":1,"state":"s1","peer_stories":[{"peer":{"_":"peerUser","user_id":"7"},"max_read_id":0,"stories":[{"_":"storyItem","id":5}]}],"chats":[],"users":[]}),
        ),
        (
            "messages.getReplies",
            json!({"messages":[{"_":"message","id":100,"peer_id":{"_":"peerChannel","channel_id":"7"},"message":"Nice"}],"chats":[],"users":[]}),
        ),
    ]);
    let now_res = tools::call(
        &api,
        "send_scheduled_messages_now",
        &json!({"chat_id":"7","message_ids":[11,12]}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(now_res["_"], "updates");
    let stories_res = tools::call(&api, "list_stories", &json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stories_res["records"].as_array().unwrap().len(), 1);
    let comments_res = tools::call(
        &api,
        "get_post_comments",
        &json!({"chat_id":"7","message_id":42}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(comments_res["post_id"], 42);
    assert_eq!(comments_res["count"], 1);
}
