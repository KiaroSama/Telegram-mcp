use super::support::{Api, run, updates};
use anyhow::Result;
use async_trait::async_trait;
use numera_telegram_mcp::{
    backend::Telegram,
    state::State,
    tools::{advanced, identity, messaging::media::uploads},
};
use serde_json::{Value, json};
use std::{path::Path, sync::Mutex};

struct AckApi {
    mode: &'static str,
    calls: Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl Telegram for AckApi {
    async fn resolve_peer(&self, _: &Value) -> Result<Value> {
        Ok(json!({"_":"inputPeerUser","user_id":"7","access_hash":"70"}))
    }

    async fn invoke(&self, method: &str, args: Value) -> Result<Value> {
        numera_telegram_mcp::tl::Schema::global().encode_call(method, &args)?;
        if method == "help.getAppConfig" {
            return Ok(json!({"_":"help.appConfigNotModified"}));
        }
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), args.clone()));
        let nonce = &args["random_id"];
        Ok(match self.mode {
            "short" => json!({"_":"updateShortSentMessage","id":17,"out":true}),
            "wrong" => {
                json!({"_":"updates","updates":[{"_":"updateMessageID","random_id":null,"id":31},{"_":"updateNewMessage","message":{"id":33}}]})
            }
            "duplicate" => {
                json!({"_":"updatesCombined","updates":[{"_":"updateMessageID","random_id":nonce,"id":30},{"_":"updateMessageID","random_id":nonce,"id":31}]})
            }
            _ => {
                json!({"_":"updates","updates":[{"_":"updateMessageID","random_id":null,"id":33},{"_":"updateMessageID","random_id":nonce,"id":17}]})
            }
        })
    }

    async fn upload(&self, path: &Path) -> Result<Value> {
        Ok(
            json!({"_":"inputFile","id":"1","parts":1,"name":path.file_name().unwrap().to_string_lossy(),"md5_checksum":""}),
        )
    }
}

#[tokio::test]
async fn poll_contact_and_gif_return_only_request_bound_message_ids() {
    let handle = format!(
        "gif:default:{}:123:fixture",
        numera_telegram_mcp::time::now_unix_seconds() + 3600
    );
    for (mode, expected) in [
        ("exact", json!(17)),
        ("short", json!(17)),
        ("wrong", Value::Null),
        ("duplicate", Value::Null),
    ] {
        let api = AckApi {
            mode,
            calls: Mutex::new(Vec::new()),
        };
        let poll = advanced::call(&api,"create_poll",&json!({"chat_id":7,"question":"Question?","options":["A","B"],"topic_id":"55","silent":true})).await.unwrap().unwrap();
        let contact = identity::call(&api,"send_contact",&json!({"chat_id":7,"phone_number":"+12025550125","first_name":"Fixture","topic_id":55,"silent":true})).await.unwrap().unwrap();
        let gif = advanced::call(&api, "send_gif", &json!({"chat_id":7,"gif_id":handle}))
            .await
            .unwrap()
            .unwrap();
        for response in [poll, contact, gif] {
            assert_eq!(response["message_id"], expected);
            assert_eq!(response.get("message_id").is_some(), !expected.is_null());
            assert!(response["_"].is_string());
        }
        let calls = api.calls.lock().unwrap();
        for (method, params) in &calls[..2] {
            assert_eq!(method, "messages.sendMedia");
            assert_eq!(params["silent"], true);
            assert_eq!(params["reply_to"]["top_msg_id"], 55);
            assert_eq!(params["reply_to"]["reply_to_msg_id"], 55);
        }
        assert_eq!(calls[2].0, "messages.sendInlineBotResult");
    }
}

#[tokio::test]
async fn voice_send_exposes_only_a_correlated_message_id() {
    let fixture = tempfile::tempdir().unwrap();
    let files = fixture.path().join("files");
    std::fs::create_dir(&files).unwrap();
    let state = State::at(fixture.path().join("state"), vec![files.clone()]).unwrap();
    let wav = files.join("voice.wav");
    let opus = files.join("voice.ogg");
    std::fs::write(&wav, crate::media_support::wav()).unwrap();
    crate::media_support::ffmpeg(&[
        "-i".as_ref(),
        wav.as_os_str(),
        "-c:a".as_ref(),
        "libopus".as_ref(),
        opus.as_os_str(),
    ]);
    for (mode, expected) in [("exact", json!(17)), ("wrong", Value::Null)] {
        let api = AckApi {
            mode,
            calls: Mutex::new(Vec::new()),
        };
        let response = uploads::run_with_state(
            &api,
            &state,
            "send_voice",
            &json!({"chat_id":7,"file_path":opus}),
        )
        .await
        .unwrap();
        assert_eq!(response["message_id"], expected);
        assert_eq!(response.get("message_id").is_some(), !expected.is_null());
        let calls = api.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["media"]["attributes"][1]["voice"], true);
    }
}

#[tokio::test]
async fn schedule_and_forward_wire_requests_use_the_published_topic_and_sender() {
    let api = Api::new(vec![
        ("messages.sendMessage", updates()),
        ("messages.forwardMessages", updates()),
    ])
    .identity(
        json!(8),
        json!({"_":"inputPeerChannel","channel_id":"8","access_hash":"80"}),
    )
    .identity(
        json!("sender"),
        json!({"_":"inputPeerChannel","channel_id":"9","access_hash":"90"}),
    );
    let when = numera_telegram_mcp::time::now_unix_seconds() + 3600;
    run(
        &api,
        "send_scheduled_message",
        json!({"chat_id":7,"message":"Scheduled","schedule_date":when,"topic_id":"55"}),
    )
    .await
    .unwrap();
    run(&api,"forward_messages",json!({"from_chat_id":7,"to_chat_id":8,"message_ids":[9],"topic_id":"55","send_as":"sender"})).await.unwrap();
    let calls = api.calls();
    assert_eq!(calls[0].1["reply_to"]["top_msg_id"], 55);
    assert_eq!(calls[0].1["schedule_date"], when);
    assert_eq!(calls[1].1["to_peer"]["channel_id"], "8");
    assert_eq!(calls[1].1["top_msg_id"], 55);
    assert_eq!(calls[1].1["send_as"]["channel_id"], "9");
    assert!(
        run(
            &api,
            "forward_messages",
            json!({"from_chat_id":7,"to_chat_id":8,"message_ids":[9],"topic_id":-1})
        )
        .await
        .is_err()
    );
    assert_eq!(api.calls().len(), 2);
}

#[tokio::test]
async fn displayed_upload_basename_does_not_change_the_file_opened() {
    let fixture = tempfile::tempdir().unwrap();
    let files = fixture.path().join("files");
    std::fs::create_dir(&files).unwrap();
    let state = State::at(fixture.path().join("state"), vec![files.clone()]).unwrap();
    let original = files.join("real source.bin");
    std::fs::write(&original, b"fixture payload").unwrap();
    let api = Api::new(vec![("messages.sendMedia", updates())]);
    let send =
        |filename| json!({"chat_id":7,"file_path":original,"kind":"document","file_name":filename});
    uploads::run_with_state(&api, &state, "send_file", &send("display.png"))
        .await
        .unwrap();
    let request = &api.calls()[0].1;
    assert_eq!(
        request["media"]["attributes"][0]["file_name"],
        "display.png"
    );
    assert_eq!(request["media"]["file"]["name"], "display.png");
    assert_eq!(request["media"]["mime_type"], "application/octet-stream");
    assert!(request["media"]["force_file"].as_bool().unwrap());
    for filename in [
        "",
        "  ",
        ".",
        "..",
        "a/other",
        "a\\other",
        "bad\0name",
        "bad\nname",
        "C:other",
    ] {
        assert!(
            uploads::run_with_state(&api, &state, "send_file", &send(filename))
                .await
                .is_err()
        );
    }
    let uploaded = api.uploaded.lock().unwrap();
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0].file_name(), original.file_name());
    assert_eq!(std::fs::read(&uploaded[0]).unwrap(), b"fixture payload");
}
