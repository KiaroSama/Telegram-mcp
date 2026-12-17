use crate::{args, backend::Telegram};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};

pub fn validate_typing(a: &Value) -> Result<(f64, Option<i64>)> {
    let seconds = a
        .get("seconds")
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| anyhow!("seconds must be a number"))
        })
        .transpose()?
        .unwrap_or(5.0);
    ensure!(
        (0.5..=45.0).contains(&seconds),
        "seconds must be within 0.5..45"
    );
    let topic = a
        .get("topic_id")
        .filter(|v| !v.is_null())
        .map(|_| id(a, "topic_id"))
        .transpose()?;
    Ok((seconds, topic))
}

fn wire_integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

pub(crate) fn sent_message_id(response: &Value, random_id: &Value) -> Option<i32> {
    let nonce = wire_integer(random_id)?;
    let message_id = match response["_"].as_str()? {
        // Telegram binds a short acknowledgement directly to the single-send RPC.
        "updateShortSentMessage" => wire_integer(&response["id"]),
        "updates" | "updatesCombined" => {
            let mut matched = response["updates"].as_array()?.iter().filter(|item| {
                item["_"] == "updateMessageID" && wire_integer(&item["random_id"]) == Some(nonce)
            });
            let item = matched.next()?;
            if matched.next().is_some() {
                return None;
            }
            wire_integer(&item["id"])
        }
        _ => None,
    }?;
    i32::try_from(message_id).ok().filter(|id| *id > 0)
}

pub(crate) fn with_sent_message_id(mut response: Value, random_id: &Value) -> Value {
    if let Some(id) = sent_message_id(&response, random_id) {
        response["message_id"] = json!(id);
    }
    response
}

pub fn id(a: &Value, key: &str) -> Result<i64> {
    let value = args::integer(a, key, 0)?;
    ensure!(
        value > 0 && value <= i32::MAX as i64,
        "{key} must be a positive 32-bit message id"
    );
    Ok(value)
}
pub fn ids(a: &Value, key: &str) -> Result<Vec<i64>> {
    let raw = args::required(a, key)?;
    let raw = raw.as_array().cloned().unwrap_or_else(|| vec![raw.clone()]);
    ensure!(
        !raw.is_empty() && raw.len() <= 100,
        "{key} must contain 1 to 100 message ids"
    );
    raw.into_iter()
        .map(|value| id(&json!({key:value}), key))
        .collect()
}

pub(super) fn bulk_ids(a: &Value) -> Result<Vec<i64>> {
    let raw = a["message_ids"]
        .as_array()
        .context("message_ids must be an array")?;
    ensure!(
        (1..=1000).contains(&raw.len()),
        "message_ids must contain 1 to 1000 message ids"
    );
    raw.iter()
        .map(|value| id(&json!({"message_id":value}), "message_id"))
        .collect()
}

pub(crate) fn note_duration(message: &Value) -> Option<u32> {
    message["media"]["document"]["attributes"]
        .as_array()?
        .iter()
        .find_map(|attr| {
            let note = (attr["_"] == "documentAttributeAudio" && attr["voice"] == true)
                || (attr["_"] == "documentAttributeVideo" && attr["round_message"] == true);
            if !note {
                return None;
            }
            let duration = &attr["duration"];
            if let Some(text) = duration.as_str() {
                return text.parse().ok();
            }
            let seconds = duration.as_f64()?;
            (0.0..=f64::from(u32::MAX))
                .contains(&seconds)
                .then_some(seconds as u32)
        })
}

pub(super) async fn message_batch(
    api: &dyn Telegram,
    peer: &Value,
    batch: &[i64],
) -> Result<Value> {
    ensure!(
        (1..=100).contains(&batch.len()),
        "Invalid message batch size"
    );
    let mut request = json!({"id":batch.iter().map(|id| json!({"_":"inputMessageID","id":id})).collect::<Vec<_>>()});
    let method = if let Some(channel) = channel(peer) {
        request["channel"] = channel;
        "channels.getMessages"
    } else {
        "messages.getMessages"
    };
    api.invoke(method, request).await
}

pub fn channel(peer: &Value) -> Option<Value> {
    (peer["_"].as_str() == Some("inputPeerChannel")).then(|| json!({"_":"inputChannel","channel_id":peer["channel_id"],"access_hash":peer["access_hash"]}))
}
pub fn input_user(peer: &Value) -> Result<Value> {
    match peer["_"].as_str() {
        Some("inputPeerSelf") => Ok(json!({"_":"inputUserSelf"})),
        Some("inputPeerUser") => {
            Ok(json!({"_":"inputUser","user_id":peer["user_id"],"access_hash":peer["access_hash"]}))
        }
        _ => bail!("This operation requires a user, not a group or channel"),
    }
}
pub fn result_messages(value: &Value) -> Vec<Value> {
    value["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m["_"].as_str() != Some("messageEmpty"))
        .collect()
}
pub fn history_request(peer: Value, limit: i64, offset_id: i64, add_offset: i64) -> Value {
    json!({"peer":peer,"limit":limit,"offset_id":offset_id,"offset_date":0,"add_offset":add_offset,"max_id":0,"min_id":0,"hash":"0"})
}
pub async fn fetch(api: &dyn Telegram, peer: &Value, message_id: i64) -> Result<Value> {
    Ok(fetch_context(api, peer, message_id).await?.0)
}
pub(super) async fn fetch_context(
    api: &dyn Telegram,
    peer: &Value,
    message_id: i64,
) -> Result<(Value, Vec<String>, Option<String>)> {
    let expected = requested_peer(api, peer).await?;
    let response = message_batch(api, peer, &[message_id]).await?;
    let key = if expected.get("user_id").is_some() {
        "user_id"
    } else if expected.get("channel_id").is_some() {
        "channel_id"
    } else {
        "chat_id"
    };
    let mut names = vec![];
    let mut username = None;
    let table = if key == "user_id" { "users" } else { "chats" };
    let wanted = args::integer(&expected, key, -1)?;
    for e in response[table]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            args::integer(e, "id", 0).ok() == Some(wanted)
                && matches!(
                    (key, e["_"].as_str()),
                    ("user_id", Some("user"))
                        | ("channel_id", Some("channel"))
                        | ("chat_id", Some("chat"))
                )
        })
    {
        username = e["username"].as_str().map(str::to_owned);
        for field in ["username", "title"] {
            if let Some(s) = e[field].as_str() {
                names.push(s.to_owned());
            }
        }
        let full = ["first_name", "last_name"]
            .iter()
            .filter_map(|k| e[k].as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if !full.is_empty() {
            names.push(full);
        }
    }
    let m = result_messages(&response)
        .into_iter()
        .find(|m| m["id"].as_i64() == Some(message_id) && same_peer(&m["peer_id"], &expected))
        .ok_or_else(|| anyhow!("Message {message_id} was not found in the requested chat"))?;
    Ok((m, names, username))
}
pub async fn requested_peer(api: &dyn Telegram, peer: &Value) -> Result<Value> {
    let (constructor, key) = match peer["_"].as_str() {
        Some("inputPeerUser") => ("peerUser", "user_id"),
        Some("inputPeerChat") => ("peerChat", "chat_id"),
        Some("inputPeerChannel") => ("peerChannel", "channel_id"),
        Some("inputPeerSelf") => {
            let users = api
                .invoke("users.getUsers", json!({"id":[{"_":"inputUserSelf"}]}))
                .await?;
            let id = users[0]
                .get("id")
                .filter(|id| {
                    id.as_i64().is_some_and(|id| id > 0)
                        || id
                            .as_str()
                            .is_some_and(|id| id.parse::<i64>().is_ok_and(|id| id > 0))
                })
                .ok_or_else(|| anyhow!("Could not resolve the current account's peer"))?;
            return Ok(json!({"_":"peerUser","user_id":id}));
        }
        _ => bail!("Could not bind the message to the requested chat"),
    };
    ensure!(!peer[key].is_null(), "The requested peer has no id");
    Ok(json!({"_":constructor,key:peer[key]}))
}
pub fn same_peer(actual: &Value, expected: &Value) -> bool {
    actual["_"] == expected["_"]
        && ["user_id", "chat_id", "channel_id"].iter().any(|key| {
            actual.get(*key).filter(|v| !v.is_null()).is_some_and(|id| {
                id.to_string().trim_matches('"') == expected[*key].to_string().trim_matches('"')
            })
        })
}
pub fn copy_optional(target: &mut Value, source: &Value, pairs: &[(&str, &str)]) {
    for (from, to) in pairs {
        if let Some(value) = source.get(*from).filter(|v| !v.is_null()) {
            target[*to] = value.clone();
        }
    }
}
pub fn topic_root(a: &Value) -> Result<Option<i64>> {
    // General has no topic root; its sends and replies use the ordinary chat route.
    Ok(a.get("topic_id")
        .filter(|v| !v.is_null())
        .map(|_| id(a, "topic_id"))
        .transpose()?
        .filter(|topic| *topic != 1))
}
pub fn reply(a: &Value, fallback: Option<i64>) -> Result<Option<Value>> {
    let topic = topic_root(a)?;
    let reply = a
        .get("reply_to_message_id")
        .filter(|v| !v.is_null())
        .map(|_| id(a, "reply_to_message_id"))
        .transpose()?
        .or(fallback);
    Ok(match (reply, topic) {
        (None, None) => None,
        (Some(message), topic) => {
            let mut r = json!({"_":"inputReplyToMessage","reply_to_msg_id":message});
            if let Some(topic) = topic {
                r["top_msg_id"] = json!(topic);
            }
            Some(r)
        }
        (None, Some(topic)) => {
            Some(json!({"_":"inputReplyToMessage","reply_to_msg_id":topic,"top_msg_id":topic}))
        }
    })
}
pub fn entities(text: &str, raw: &Value) -> Result<Vec<Value>> {
    let input = raw
        .as_array()
        .ok_or_else(|| anyhow!("entities must be an array"))?;
    ensure!(input.len() <= 1000, "Too many formatting entities");
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out = Vec::with_capacity(input.len());
    let mut errors = Vec::new();
    for (index, entity) in input.iter().enumerate() {
        let checked = (|| -> Result<Value> {
            ensure!(entity.is_object(), "Entity must be an object");
            ensure!(
                !entity["offset_is_raw"].as_bool().unwrap_or(false),
                "Raw entity offsets cannot be sent against displayed text"
            );
            ensure!(
                !entity["url_altered"].as_bool().unwrap_or(false)
                    && !entity["language_altered"].as_bool().unwrap_or(false),
                "Altered entity values must be supplied explicitly before sending"
            );
            let offset = args::integer(entity, "offset", -1)?;
            let length = args::integer(entity, "length", -1)?;
            ensure!(
                offset >= 0
                    && length > 0
                    && offset
                        .checked_add(length)
                        .is_some_and(|end| end <= units.len() as i64),
                "Entity offsets must fit the message's UTF-16 text"
            );
            for boundary in [offset as usize, (offset + length) as usize] {
                ensure!(
                    boundary == 0
                        || boundary == units.len()
                        || !(0xD800..=0xDBFF).contains(&units[boundary - 1])
                        || !(0xDC00..=0xDFFF).contains(&units[boundary]),
                    "Entity boundary splits a UTF-16 surrogate pair"
                );
            }
            let mut e = entity.clone();
            if e.get("_").is_none() {
                let kind = match entity["type"].as_str().unwrap_or("") {
                    "bold" => "messageEntityBold",
                    "italic" => "messageEntityItalic",
                    "underline" => "messageEntityUnderline",
                    "strike" | "strikethrough" => "messageEntityStrike",
                    "spoiler" => "messageEntitySpoiler",
                    "code" => "messageEntityCode",
                    "pre" => "messageEntityPre",
                    "text_url" => "messageEntityTextUrl",
                    "custom_emoji" => "messageEntityCustomEmoji",
                    "blockquote" => "messageEntityBlockquote",
                    "mention" => "messageEntityMention",
                    "url" => "messageEntityUrl",
                    "email" => "messageEntityEmail",
                    "phone" => "messageEntityPhone",
                    "hashtag" => "messageEntityHashtag",
                    "bot_command" => "messageEntityBotCommand",
                    "cashtag" => "messageEntityCashtag",
                    "bank_card" => "messageEntityBankCard",
                    "formatted_date" => "messageEntityFormattedDate",
                    "diff_insert" => "messageEntityDiffInsert",
                    "diff_replace" => "messageEntityDiffReplace",
                    "diff_delete" => "messageEntityDiffDelete",
                    "ton_address" => "messageEntityTonAddress",
                    "mention_name" => "inputMessageEntityMentionName",
                    _ => bail!("Unsupported formatting entity type"),
                };
                e["_"] = json!(kind);
                e.as_object_mut()
                    .ok_or_else(|| anyhow!("Entity must be an object"))?
                    .remove("type");
                if kind == "messageEntityPre" && e.get("language").is_none() {
                    e["language"] = json!("");
                }
                if let Some(emoji) = e.get("custom_emoji_id").cloned() {
                    e["document_id"] = emoji;
                    e.as_object_mut()
                        .ok_or_else(|| anyhow!("Entity must be an object"))?
                        .remove("custom_emoji_id");
                }
            }
            for key in ["text", "offset_is_raw", "url_altered", "language_altered"] {
                e.as_object_mut()
                    .ok_or_else(|| anyhow!("Entity must be an object"))?
                    .remove(key);
            }
            if e["_"] == "messageEntityFormattedDate" {
                let raw = &e["date"];
                let timestamp = raw
                    .as_i64()
                    .or_else(|| {
                        let s = raw.as_str()?;
                        s.parse::<i64>()
                            .ok()
                            .or_else(|| {
                                crate::time::parse_rfc3339_strict(s)
                                    .ok()
                                    .map(crate::time::timestamp_floor_seconds)
                            })
                            .or_else(|| {
                                crate::time::parse_civil_utc_seconds(s, "%Y-%m-%dT%H:%M:%S").ok()
                            })
                            .or_else(|| {
                                crate::time::utc_midnight_secs(
                                    crate::time::parse_civil_date(s).ok()?,
                                )
                                .ok()
                            })
                    })
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| anyhow!("date must be a Telegram timestamp or ISO-8601 date"))?;
                e["date"] = json!(timestamp);
            }
            Ok(e)
        })();
        match checked {
            Ok(e) => out.push(e),
            Err(err) => errors.push(format!("entities[{index}]: {err}")),
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("; "));
    Ok(out)
}
pub fn unix_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub const SCHEDULE_WHEN_ONLINE: i64 = 0x7FFF_FFFE;

pub fn schedule(a: &Value, key: &str) -> Result<Option<i64>> {
    let Some(value) = a.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let seconds = if let Some(n) = value.as_i64() {
        n
    } else if let Some(s) = value.as_str() {
        if let Ok(n) = s.parse::<i64>() {
            n
        } else {
            crate::time::parse_rfc3339_strict(s)
                .map(crate::time::timestamp_floor_seconds)
                .or_else(|_| {
                    crate::time::parse_civil_utc_seconds(s, "%Y-%m-%dT%H:%M:%S")
                        .map_err(|err| err.to_string())
                })
                .map_err(|_| anyhow!("{key} must be a Unix timestamp or ISO-8601 date"))?
        }
    } else {
        bail!("{key} must be a Unix timestamp or ISO-8601 date")
    };
    ensure!(
        seconds > unix_time() && seconds <= i32::MAX as i64,
        "Scheduled time must be in the future and within Telegram's date range"
    );
    Ok(Some(seconds))
}

pub fn schedule_or_when_online(a: &Value, key: &str) -> Result<(Option<i64>, bool)> {
    let flag = crate::args::boolean(a, "when_online", false)?;
    let keyword = a
        .get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| matches!(s.as_str(), "when_online" | "online"));
    if flag || keyword {
        if let Some(raw) = a.get(key).filter(|v| !v.is_null()) {
            let is_kw = raw
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .is_some_and(|s| matches!(s.as_str(), "when_online" | "online"));
            ensure!(
                is_kw,
                "when_online cannot be combined with a scheduled timestamp"
            );
        }
        return Ok((Some(SCHEDULE_WHEN_ONLINE), true));
    }
    Ok((schedule(a, key)?, false))
}

pub fn validate_when_online(peer: &Value, when_online: bool, repeat: Option<i64>) -> Result<()> {
    if !when_online {
        return Ok(());
    }
    ensure!(
        repeat.is_none(),
        "when_online cannot be combined with repeat"
    );
    ensure!(
        peer["_"] == "inputPeerUser",
        "when_online is supported only in 1-on-1 private user chats (not groups, channels, or Saved Messages)"
    );
    Ok(())
}

pub fn format_schedule_error(error: anyhow::Error) -> anyhow::Error {
    let text = error.to_string();
    if text.contains("SCHEDULE_STATUS_PRIVATE") {
        return anyhow!(
            "Cannot schedule message for when recipient is online: their privacy settings hide their online status (SCHEDULE_STATUS_PRIVATE). Try sending directly or scheduling at a specific timestamp."
        );
    }
    error
}

pub fn repeat_label(period: Option<i64>) -> Option<&'static str> {
    match period? {
        86_400 => Some("daily"),
        604_800 => Some("weekly"),
        1_209_600 => Some("biweekly"),
        2_592_000 => Some("monthly"),
        7_862_400 => Some("every_3_months"),
        15_724_800 => Some("every_6_months"),
        31_536_000 => Some("yearly"),
        _ => None,
    }
}

pub fn repeat(a: &Value) -> Result<Option<i64>> {
    match a
        .get("repeat")
        .filter(|v| !v.is_null())
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "none" | "off" | "never" => Ok(None),
        "daily" => Ok(Some(86_400)),
        "weekly" => Ok(Some(604_800)),
        "biweekly" | "every_2_weeks" => Ok(Some(1_209_600)),
        "monthly" => Ok(Some(2_592_000)),
        "every_3_months" | "quarterly" => Ok(Some(7_862_400)),
        "every_6_months" | "semiannually" => Ok(Some(15_724_800)),
        "yearly" | "annually" => Ok(Some(31_536_000)),
        _ => bail!(
            "repeat must be daily, weekly, biweekly (every_2_weeks), monthly, every_3_months (quarterly), every_6_months (semiannually), yearly (annually), never, off, or omitted"
        ),
    }
}

pub fn annotate_scheduled_history(mut value: Value) -> Value {
    if let Some(messages) = value.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            let mode = if message.get("date").and_then(Value::as_i64) == Some(SCHEDULE_WHEN_ONLINE)
            {
                "when_online"
            } else {
                "scheduled"
            };
            message["schedule_mode"] = json!(mode);
            if let Some(label) = repeat_label(
                message
                    .get("schedule_repeat_period")
                    .and_then(Value::as_i64),
            ) {
                message["repeat_label"] = json!(label);
            }
        }
    }
    value
}
pub fn media_filter(a: &Value) -> Result<Value> {
    let kind = match a["media_type"].as_str().unwrap_or("") {
        "" => "inputMessagesFilterEmpty",
        "photos" => "inputMessagesFilterPhotos",
        "videos" => "inputMessagesFilterVideo",
        "media" => "inputMessagesFilterPhotoVideo",
        "links" => "inputMessagesFilterUrl",
        "files" => "inputMessagesFilterDocument",
        "music" => "inputMessagesFilterMusic",
        "voice" => "inputMessagesFilterVoice",
        "round_voice" => "inputMessagesFilterRoundVoice",
        "round_video" => "inputMessagesFilterRoundVideo",
        "gifs" => "inputMessagesFilterGif",
        "geo" => "inputMessagesFilterGeo",
        "contacts" => "inputMessagesFilterContacts",
        "phone_calls" => "inputMessagesFilterPhoneCalls",
        "chat_photos" => "inputMessagesFilterChatPhotos",
        "pinned" => "inputMessagesFilterPinned",
        "mentions" => "inputMessagesFilterMyMentions",
        _ => bail!("Unsupported media_type"),
    };
    Ok(json!({"_":kind}))
}
pub fn date(a: &Value, key: &str, end_of_day: bool) -> Result<i64> {
    let Some(s) = a.get(key).filter(|v| !v.is_null()).and_then(Value::as_str) else {
        return Ok(0);
    };
    if s.is_empty() {
        return Ok(0);
    }
    let d = crate::time::parse_civil_date(s).map_err(|_| anyhow!("{key} must use YYYY-MM-DD"))?;
    Ok(
        crate::time::utc_midnight_secs(d).context("Invalid calendar date")?
            + if end_of_day { 86400 } else { 0 },
    )
}

pub async fn build_entities(api: &dyn Telegram, text: &str, raw: &Value) -> Result<Vec<Value>> {
    let mut output = entities(text, raw)?;
    for entity in &mut output {
        if matches!(
            entity["_"].as_str(),
            Some("inputMessageEntityMentionName" | "messageEntityMentionName")
        ) {
            entity["_"] = json!("inputMessageEntityMentionName");
            let target = entity
                .get("user_id")
                .filter(|v| !v.is_null())
                .ok_or_else(|| anyhow!("mention_name requires user_id"))?;
            entity["user_id"] = input_user(&api.resolve_peer(target).await?)?;
        }
    }
    Ok(output)
}
