#[path = "common/messaging.rs"]
mod support;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use numera_telegram_mcp::{
    backend::Telegram,
    state::State,
    tl::Schema,
    tools::messaging::{self, paid::buy_with_state},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
};

struct PaidWire {
    peer: Value,
    replies: Mutex<VecDeque<Result<Value>>>,
    calls: Mutex<Vec<(String, Value)>>,
    resolved_inputs: Mutex<Vec<Value>>,
    download_bytes: Vec<u8>,
}

impl PaidWire {
    fn channel(replies: Vec<Result<Value>>) -> Self {
        Self {
            peer: json!({"_": "inputPeerChannel", "channel_id": "777", "access_hash": "888"}),
            replies: Mutex::new(replies.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
            resolved_inputs: Mutex::new(Vec::new()),
            download_bytes: b"PNG-BYTES".to_vec(),
        }
    }
    fn user(replies: Vec<Result<Value>>) -> Self {
        Self {
            peer: json!({"_": "inputPeerUser", "user_id": "555", "access_hash": "666"}),
            replies: Mutex::new(replies.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
            resolved_inputs: Mutex::new(Vec::new()),
            download_bytes: Vec::new(),
        }
    }
    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Telegram for PaidWire {
    async fn invoke(&self, method: &str, params: Value) -> Result<Value> {
        Schema::global().encode_call(method, &params)?;
        self.calls.lock().unwrap().push((method.to_owned(), params));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(json!({"_": "updates", "updates": []})))
    }
    async fn resolve_peer(&self, input: &Value) -> Result<Value> {
        self.resolved_inputs.lock().unwrap().push(input.clone());
        Ok(self.peer.clone())
    }
    async fn download(&self, location: Value, destination: &Path, max_bytes: u64) -> Result<Value> {
        assert!(self.download_bytes.len() as u64 <= max_bytes);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(destination, &self.download_bytes)?;
        Ok(json!({"location": location, "path": destination, "size": self.download_bytes.len()}))
    }
}

fn unlocked_photo_media() -> Value {
    json!({
        "_": "messageExtendedMedia",
        "media": {
            "_": "messageMediaPhoto",
            "photo": {
                "_": "photo",
                "id": "9001",
                "access_hash": "123",
                "file_reference": [1, 2],
                "date": 1700000000,
                "dc_id": 2,
                "sizes": [{"_": "photoSize", "type": "x", "w": 800, "h": 600, "size": 9}]
            }
        }
    })
}

fn paid_message(mid: i64, stars: &str, extended: Vec<Value>) -> Value {
    json!({
        "_": "messages.channelMessages",
        "pts": 1,
        "count": 1,
        "messages": [{
            "_": "message",
            "id": mid,
            "peer_id": {"_": "peerChannel", "channel_id": "777"},
            "date": 1700000000,
            "message": "Paid drop",
            "media": {
                "_": "messageMediaPaidMedia",
                "stars_amount": stars,
                "extended_media": extended
            }
        }],
        "chats": [],
        "users": []
    })
}

#[tokio::test]
async fn get_paid_message_requirement_detects_channel_and_user_stars() {
    let ch = PaidWire::channel(vec![
        Ok(json!({
            "_": "messages.chatFull",
            "full_chat": {
                "_": "channelFull",
                "id": "777",
                "about": "",
                "read_inbox_max_id": 0,
                "read_outbox_max_id": 0,
                "unread_count": 0,
                "chat_photo": {"_": "photoEmpty"},
                "notify_settings": {"_": "peerNotifySettings"},
                "pts": 1,
                "paid_messages_available": true,
                "send_paid_messages_stars": "25"
            },
            "chats": [{
                "_": "channel",
                "id": "777",
                "title": "Paid Group",
                "photo": {"_": "chatPhotoEmpty"},
                "date": 1,
                "megagroup": true,
                "send_paid_messages_stars": "25"
            }],
            "users": []
        })),
        Ok(json!({
            "_": "payments.starsStatus",
            "balance": {"_": "starsAmount", "amount": "120", "nanos": 0},
            "chats": [],
            "users": []
        })),
    ]);
    let res = messaging::call(
        &ch,
        "get_paid_message_requirement",
        &json!({"chat_id": "@paidgroup", "include_balance": true}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res["requires_paid_stars"], true);
    assert_eq!(res["stars_amount"], 25);
    assert_eq!(res["peer_type"], "supergroup");
    assert_eq!(res["stars_balance"]["amount"], 120);

    let usr = PaidWire::user(vec![
        Ok(json!({
            "_": "users.userFull",
            "full_user": {
                "_": "userFull",
                "id": "555",
                "settings": {"_": "peerSettings"},
                "notify_settings": {"_": "peerNotifySettings"},
                "common_chats_count": 0,
                "send_paid_messages_stars": "0"
            },
            "chats": [],
            "users": [{"_": "user", "id": "555", "send_paid_messages_stars": "15"}]
        })),
        Ok(json!({
            "_": "messages.peerSettings",
            "settings": {"_": "peerSettings", "charge_paid_message_stars": "0"},
            "chats": [],
            "users": []
        })),
    ]);
    let ures = messaging::call(
        &usr,
        "get_paid_message_requirement",
        &json!({"chat_id": 555}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(ures["requires_paid_stars"], false);
    assert_eq!(ures["entity_stars_amount"], 15);
    assert_eq!(ures["exempt"], true);
}

#[tokio::test]
async fn send_message_forwards_allow_paid_stars_and_formats_required_payment_error() {
    let w = support::Wire::channel(vec![]);
    support::run(
        &w,
        "send_message",
        json!({"chat_id": 7, "message": "hi", "allow_paid_stars": 30}),
    )
    .await
    .unwrap();
    let calls = w.calls();
    assert_eq!(calls[0].0, "messages.sendMessage");
    assert_eq!(calls[0].1["allow_paid_stars"], "30");

    let fail = PaidWire::channel(vec![Err(anyhow!(
        "Telegram RPC 400 ALLOW_PAYMENT_REQUIRED_50"
    ))]);
    let err = messaging::call(
        &fail,
        "send_message",
        &json!({"chat_id": 777, "message": "hi"}),
    )
    .await
    .unwrap()
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("50 Telegram Stars"));
    assert!(msg.contains("allow_paid_stars=50"));
}

#[tokio::test]
async fn inspect_and_buy_paid_media_handle_links_ceilings_and_downloads() {
    let locked_msg = paid_message(
        721,
        "50",
        vec![json!({"_": "messageExtendedMediaPreview", "w": 1024, "h": 1024})],
    );
    let insp = PaidWire::channel(vec![Ok(locked_msg.clone())]);
    let info = messaging::call(
        &insp,
        "inspect_paid_media",
        &json!({"message_link": "https://t.me/femboysity/721"}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        insp.resolved_inputs.lock().unwrap()[0],
        json!("@femboysity")
    );
    assert_eq!(info["message_id"], 721);
    assert_eq!(info["is_paid_media"], true);
    assert_eq!(info["stars_amount"], 50);
    assert_eq!(info["purchased"], false);
    assert_eq!(info["items"][0]["state"], "locked_preview");

    let temp = tempfile::tempdir().unwrap();
    let files = temp.path().join("files");
    std::fs::create_dir(&files).unwrap();
    let state = Arc::new(State::at(temp.path().join("state"), vec![files]).unwrap());

    // 1. max_stars refusal does not call getPaymentForm
    let capped = PaidWire::channel(vec![Ok(locked_msg.clone())]);
    let cap_err = buy_with_state(
        &capped,
        &state,
        &json!({"message_link": "https://t.me/femboysity/721", "max_stars": 25}),
    )
    .await
    .unwrap_err();
    assert!(cap_err.to_string().contains("exceeding max_stars"));
    assert_eq!(capped.calls().len(), 1);

    // 2. Full purchase -> unlock -> download
    let buyer = PaidWire::channel(vec![
        Ok(locked_msg),
        Ok(json!({
            "_": "payments.paymentFormStars",
            "form_id": "999999",
            "bot_id": "1",
            "title": "Paid Media",
            "description": "Unlock media",
            "invoice": {
                "_": "invoice",
                "currency": "XTR",
                "prices": [{"_": "labeledPrice", "label": "Stars", "amount": "50"}]
            },
            "users": []
        })),
        Ok(json!({
            "_": "payments.paymentResult",
            "updates": {
                "_": "updates",
                "updates": [{
                    "_": "updateMessageExtendedMedia",
                    "peer": {"_": "peerChannel", "channel_id": "777"},
                    "msg_id": 721,
                    "extended_media": [unlocked_photo_media()]
                }],
                "users": [],
                "chats": [],
                "date": 1700000001,
                "seq": 1
            }
        })),
    ]);
    let bought = buy_with_state(
        &buyer,
        &state,
        &json!({"message_link": "https://t.me/femboysity/721", "max_stars": 50, "download": true}),
    )
    .await
    .unwrap();
    assert_eq!(bought["purchased"], true);
    assert_eq!(bought["stars_charged"], 50);
    assert_eq!(bought["already_purchased"], false);
    let dl_path = Path::new(bought["path"].as_str().unwrap());
    assert!(dl_path.exists());
    assert_eq!(std::fs::read(dl_path).unwrap(), b"PNG-BYTES");
    let methods: Vec<_> = buyer.calls().into_iter().map(|(m, _)| m).collect();
    assert_eq!(
        methods,
        vec![
            "channels.getMessages",
            "payments.getPaymentForm",
            "payments.sendStarsForm"
        ]
    );

    // 3. Already purchased skips payment completely
    let already_msg = paid_message(721, "50", vec![unlocked_photo_media()]);
    let repeat = PaidWire::channel(vec![Ok(already_msg)]);
    let repeat_res = buy_with_state(
        &repeat,
        &state,
        &json!({"message_link": "https://t.me/femboysity/721"}),
    )
    .await
    .unwrap();
    assert_eq!(repeat_res["already_purchased"], true);
    assert_eq!(repeat_res["stars_charged"], 0);
    assert_eq!(repeat.calls().len(), 1);
}
