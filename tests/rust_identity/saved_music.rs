use anyhow::{Result, bail};
use async_trait::async_trait;
use numera_telegram_mcp::{
    backend::Telegram,
    state::State,
    tl::Schema,
    tools::identity::{self, download_saved_music_with_state},
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
};

struct MusicMock {
    replies: Mutex<VecDeque<Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    download_bytes: Vec<u8>,
}

impl MusicMock {
    fn new(replies: Vec<Value>, download_bytes: Vec<u8>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
            download_bytes,
        }
    }
    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Telegram for MusicMock {
    async fn invoke(&self, method: &str, params: Value) -> Result<Value> {
        Schema::global().encode_call(method, &params)?;
        self.calls.lock().unwrap().push((method.to_owned(), params));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("No mock reply for {method}"))
    }
    async fn resolve_peer(&self, input: &Value) -> Result<Value> {
        if input == "me" {
            return Ok(json!({"_": "inputPeerSelf"}));
        }
        Ok(json!({"_": "inputPeerUser", "user_id": "42", "access_hash": "99"}))
    }
    async fn download(&self, location: Value, destination: &Path, max_bytes: u64) -> Result<Value> {
        if self.download_bytes.len() as u64 > max_bytes {
            bail!("Exceeds max_bytes");
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(destination, &self.download_bytes)?;
        Ok(json!({
            "location": location,
            "path": destination,
            "size": self.download_bytes.len(),
        }))
    }
}

fn sample_doc(id: &str, title: &str, performer: &str, size: &str, with_filename: bool) -> Value {
    let mut attrs = vec![json!({
        "_": "documentAttributeAudio",
        "duration": 185,
        "title": title,
        "performer": performer
    })];
    if with_filename {
        attrs.push(json!({"_": "documentAttributeFilename", "file_name": "custom-track.mp3"}));
    }
    json!({
        "_": "document",
        "id": id,
        "access_hash": "777",
        "file_reference": [1, 2, 3],
        "date": 1700000000,
        "mime_type": "audio/mpeg",
        "size": size,
        "dc_id": 2,
        "attributes": attrs
    })
}

#[tokio::test]
async fn get_user_saved_music_detects_tracks_and_empty_profiles() {
    let doc = sample_doc("9007199254740995", "Midnight City", "M83", "1024", true);
    let mock = MusicMock::new(
        vec![
            json!({"_": "users.savedMusic", "count": 2, "documents": [doc]}),
            json!({"_": "users.savedMusic", "count": 0, "documents": []}),
        ],
        vec![],
    );
    let res = identity::call(
        &mock,
        "get_user_saved_music",
        &json!({"user_id": "@alice", "offset": 0, "limit": 1}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res["has_music"], true);
    assert_eq!(res["count"], 2);
    assert_eq!(res["returned"], 1);
    assert_eq!(res["has_more"], true);
    assert_eq!(res["tracks"][0]["title"], "Midnight City");
    assert_eq!(res["tracks"][0]["performer"], "M83");
    assert_eq!(res["tracks"][0]["file_name"], "custom-track.mp3");
    assert_eq!(mock.calls()[0].0, "users.getSavedMusic");

    let empty = identity::call(
        &mock,
        "get_user_saved_music",
        &json!({"user_id": "me", "offset": 0, "limit": 20}),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(empty["has_music"], false);
    assert_eq!(empty["count"], 0);
    assert_eq!(empty["has_more"], false);
}

#[tokio::test]
async fn download_user_saved_music_downloads_with_fallback_name_and_enforces_caps() {
    let temp = tempfile::tempdir().unwrap();
    let files = temp.path().join("files");
    std::fs::create_dir(&files).unwrap();
    let state = Arc::new(State::at(temp.path().join("state"), vec![files.clone()]).unwrap());

    let doc1 = sample_doc("111", "First Song", "Artist A", "16", false);
    let doc2 = sample_doc("222", "Second Song", "Artist B", "16", false);
    let mock = MusicMock::new(
        vec![
            json!({"_": "users.savedMusic", "count": 2, "documents": [doc1.clone(), doc2.clone()]}),
            json!({"_": "users.savedMusic", "count": 1, "documents": [doc1.clone()]}),
            json!({"_": "users.savedMusic", "count": 1, "documents": [doc1]}),
        ],
        b"ID3-audio-bytes!".to_vec(),
    );

    let out = download_saved_music_with_state(
        &mock,
        &state,
        &json!({"user_id": "@alice", "document_id": "222"}),
    )
    .await
    .unwrap();
    let saved_path = std::path::PathBuf::from(out["path"].as_str().unwrap());
    assert!(saved_path.exists());
    assert_eq!(
        saved_path.file_name().unwrap().to_str().unwrap(),
        "Artist B - Second Song.mp3"
    );
    assert_eq!(out["document_id"], "222");
    assert_eq!(std::fs::read(&saved_path).unwrap(), b"ID3-audio-bytes!");

    // Refuses declared size exceeding max_bytes
    let err = download_saved_music_with_state(
        &mock,
        &state,
        &json!({"user_id": "@alice", "index": 0, "max_bytes": 8}),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("max_bytes"));

    // Refuses tilde path
    let tilde_err = download_saved_music_with_state(
        &mock,
        &state,
        &json!({"user_id": "@alice", "file_path": "~/evil.mp3"}),
    )
    .await
    .unwrap_err();
    assert!(tilde_err.to_string().contains("Tilde"));
}
