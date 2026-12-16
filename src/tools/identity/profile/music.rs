use super::super::base::*;
use crate::{
    args,
    backend::Telegram,
    state::State,
    tools::messaging::media::downloads::{declared_size, destination_in, download_location},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

const MAX_SCAN_PAGES: usize = 50;

fn long_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

fn audio_metadata(doc: &Value) -> (Option<&str>, Option<&str>, Option<i64>, Option<&str>) {
    let mut title = None;
    let mut performer = None;
    let mut duration = None;
    let mut file_name = None;
    for attr in doc["attributes"].as_array().into_iter().flatten() {
        match attr["_"].as_str() {
            Some("documentAttributeAudio") => {
                title = title.or_else(|| attr["title"].as_str().filter(|s| !s.is_empty()));
                performer =
                    performer.or_else(|| attr["performer"].as_str().filter(|s| !s.is_empty()));
                duration = duration.or_else(|| attr["duration"].as_i64());
            }
            Some("documentAttributeFilename") => {
                file_name =
                    file_name.or_else(|| attr["file_name"].as_str().filter(|s| !s.is_empty()));
            }
            _ => {}
        }
    }
    (title, performer, duration, file_name)
}

fn track_entry(index: usize, doc: &Value) -> Value {
    let (title, performer, duration, file_name) = audio_metadata(doc);
    json!({
        "index": index,
        "document_id": doc["id"],
        "title": title,
        "performer": performer,
        "duration": duration,
        "file_name": file_name,
        "mime_type": doc["mime_type"],
        "size": doc["size"],
        "date": doc["date"],
        "dc_id": doc["dc_id"],
    })
}

fn extension_for_mime(mime: Option<&str>) -> &'static str {
    match mime.unwrap_or("").to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => ".mp3",
        "audio/mp4" | "audio/x-m4a" | "audio/aac" => ".m4a",
        "audio/ogg" | "audio/opus" => ".ogg",
        "audio/flac" | "audio/x-flac" => ".flac",
        "audio/wav" | "audio/x-wav" => ".wav",
        _ => ".mp3",
    }
}

fn document_with_name(doc: &Value) -> Value {
    let (title, performer, _, existing) = audio_metadata(doc);
    if existing.is_some() {
        return json!({"document": doc});
    }
    let ext = extension_for_mime(doc["mime_type"].as_str());
    let base = match (performer, title) {
        (Some(p), Some(t)) => format!("{p} - {t}"),
        (None, Some(t)) => t.to_owned(),
        (Some(p), None) => p.to_owned(),
        (None, None) => format!(
            "profile-music-{}",
            long_i64(&doc["id"]).map_or_else(|| "track".to_owned(), |id| id.to_string())
        ),
    };
    let mut wrapped = doc.clone();
    let mut attrs = wrapped["attributes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    attrs.push(json!({"_": "documentAttributeFilename", "file_name": format!("{base}{ext}")}));
    wrapped["attributes"] = json!(attrs);
    json!({"document": wrapped})
}

async fn saved_music_page(
    api: &dyn Telegram,
    input_user: &Value,
    offset: i64,
    limit: i64,
) -> Result<(i64, Vec<Value>)> {
    let response = api
        .invoke(
            "users.getSavedMusic",
            json!({"id": input_user, "offset": offset, "limit": limit, "hash": 0}),
        )
        .await?;
    let count = response["count"].as_i64().unwrap_or(0);
    let docs = match kind(&response) {
        "users.savedMusic" => response["documents"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        "users.savedMusicNotModified" => Vec::new(),
        other => bail!("Unexpected response from users.getSavedMusic: {other}"),
    };
    Ok((count, docs))
}

pub(super) async fn get(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let offset = int(a, "offset", 0)?;
    ensure!(
        offset >= 0 && offset <= i32::MAX as i64,
        "offset must be a non-negative 32-bit integer"
    );
    let maximum = limit(a, "limit", 20, 100)?;
    let p = peer(api, a, "user_id").await?;
    let input_user = user(&p)?;
    let (count, docs) = saved_music_page(api, &input_user, offset, maximum).await?;
    let tracks: Vec<Value> = docs
        .iter()
        .enumerate()
        .map(|(i, doc)| track_entry(offset as usize + i, doc))
        .collect();
    let total = count.max(0) as usize;
    let returned = tracks.len();
    let has_music = total > 0 || returned > 0;
    let has_more = (offset as usize).saturating_add(returned) < total;
    Ok(json!({
        "user_id": a["user_id"],
        "has_music": has_music,
        "count": count,
        "offset": offset,
        "returned": returned,
        "has_more": has_more,
        "tracks": tracks,
        "untrusted_content": true,
    }))
}

async fn find_track(
    api: &dyn Telegram,
    input_user: &Value,
    wanted_id: Option<i64>,
    index: i64,
) -> Result<(usize, Value)> {
    if let Some(target_id) = wanted_id {
        let mut offset = 0usize;
        for _ in 0..MAX_SCAN_PAGES {
            let (count, docs) = saved_music_page(api, input_user, offset as i64, 100).await?;
            if let Some((pos, doc)) = docs
                .iter()
                .enumerate()
                .find(|(_, d)| long_i64(&d["id"]) == Some(target_id))
            {
                return Ok((offset + pos, doc.clone()));
            }
            if docs.len() < 100 || (offset + docs.len()) as i64 >= count {
                break;
            }
            offset += docs.len();
        }
        bail!("Saved music track {target_id} was not found on this user's profile");
    }
    let (count, mut docs) = saved_music_page(api, input_user, index, 1).await?;
    if docs.is_empty() {
        if count <= 0 {
            bail!("This user has no saved music on their profile");
        }
        bail!("Profile music index {index} is out of range (total tracks: {count})");
    }
    Ok((index as usize, docs.remove(0)))
}

pub async fn run_with_state(api: &dyn Telegram, state: &State, a: &Value) -> Result<Value> {
    let cap = args::integer(a, "max_bytes", 50 * 1024 * 1024)?;
    ensure!(
        cap > 0 && cap <= 512 * 1024 * 1024,
        "max_bytes must be between 1 and 512 MiB"
    );
    let wanted_id = a
        .get("document_id")
        .filter(|v| !v.is_null())
        .map(|v| int_value(v, "document_id"))
        .transpose()?;
    if let Some(did) = wanted_id {
        ensure!(did > 0, "document_id must be positive");
    }
    let index = int(a, "index", 0)?;
    ensure!(
        index >= 0 && index <= i32::MAX as i64,
        "index must be a non-negative 32-bit integer"
    );
    let p = peer(api, a, "user_id").await?;
    let input_user = user(&p)?;
    let (resolved_index, doc) = find_track(api, &input_user, wanted_id, index).await?;
    let media = document_with_name(&doc);
    if let Some(size) = declared_size(&media) {
        ensure!(
            size <= cap as u64,
            "The saved music track's declared size exceeds max_bytes"
        );
    }
    let doc_id = long_i64(&doc["id"]).context("Saved music document is missing an id")?;
    let path = destination_in(
        state,
        a.get("file_path")
            .filter(|v| !v.is_null())
            .and_then(Value::as_str),
        &media,
        doc_id,
    )?;
    let download = api
        .download(download_location(&media)?, &path, cap as u64)
        .await?;
    let (title, performer, duration, file_name) = audio_metadata(&doc);
    Ok(json!({
        "path": path,
        "user_id": a["user_id"],
        "index": resolved_index,
        "document_id": doc["id"],
        "title": title,
        "performer": performer,
        "duration": duration,
        "file_name": file_name,
        "mime_type": doc["mime_type"],
        "size": download["size"],
        "download": download,
        "untrusted_content": true,
    }))
}

pub async fn run_download(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let state = State::global()?;
    run_with_state(api, &state, a).await
}
