//! Resumable message streams and unread exports from current upstream.
use crate::server::access::{AccessPolicy, marked_peer, peer_selector};
use crate::{
    args,
    backend::Telegram,
    state::{EventQuery, State},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};

pub const TOOL_NAMES: &[&str] = &[
    "wait_for_events",
    "get_messages_after",
    "get_messages_after_batch",
    "export_unread_messages",
];

pub async fn call(api: &dyn Telegram, name: &str, input: &Value) -> Option<Result<Value>> {
    match name {
        "wait_for_events" => Some(wait_for_events(api, input).await),
        "get_messages_after" => Some(get_messages_after(api, input).await),
        "get_messages_after_batch" => Some(get_messages_after_batch(api, input).await),
        "export_unread_messages" => Some(
            async {
                let state = State::global()?;
                super::unread::export_unread_with_state(api, &state, input).await
            }
            .await,
        ),
        _ => None,
    }
}

async fn wait_for_events(api: &dyn Telegram, input: &Value) -> Result<Value> {
    let state = State::global()?;
    let policy = AccessPolicy::from_environment()?;
    wait_for_events_with_state(api, &state, input, &policy).await
}

/// The server supplies its owned state and immutable policy snapshot before
/// projecting private username metadata from the selected event records.
pub async fn wait_for_events_with_state(
    api: &dyn Telegram,
    state: &State,
    input: &Value,
    policy: &AccessPolicy,
) -> Result<Value> {
    let timeout = input
        .get("timeout")
        .filter(|v| !v.is_null())
        .map(|value| value.as_f64().context("timeout must be a finite number"))
        .transpose()?
        .unwrap_or(50.);
    if !timeout.is_finite() || timeout < 0. {
        bail!("timeout must be a finite nonnegative number");
    }
    let after_seq = args::integer(input, "after_seq", 0)?;
    if after_seq < -1 {
        bail!("after_seq must be -1 or nonnegative");
    }
    let limit = args::limit(input, "limit", 100, 500)? as usize;
    let chat = if let Some(value) = input.get("chat_id").filter(|v| !v.is_null()) {
        let integer = value
            .as_i64()
            .or_else(|| value.as_str().and_then(|value| value.parse::<i64>().ok()));
        if let Some(id) = integer {
            Some(id.to_string())
        } else {
            Some(
                marked_peer(&api.resolve_peer(value).await?)
                    .context("The selected chat has no marked identity")?,
            )
        }
    } else {
        None
    };
    let query = EventQuery {
        after_seq,
        boot: input["boot"].as_str().map(str::to_owned),
        account: input["account"].as_str().map(str::to_lowercase),
        chat_id: chat,
        timeout: Duration::from_secs_f64(timeout.min(50.)),
        limit,
    };
    state
        .wait_message_events(&query, &move |record| {
            let chat = crate::state::normalize_key(&record["chat_id"]);
            let topic = record["topic"]
                .as_i64()
                .or_else(|| record["topic"].as_str().and_then(|text| text.parse().ok()));
            policy.allows_message_event(&chat, record["_chat_username"].as_str(), topic)
        })
        .await
}

pub(crate) fn integer_id(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        .context("Telegram message id must be an integer")
}

fn history_ids(input: &Value) -> Result<(Option<i64>, Option<i64>)> {
    let after = input
        .get("after_id")
        .filter(|value| !value.is_null())
        .map(integer_id)
        .transpose()?;
    if after.is_some_and(|id| id < 0 || id > i32::MAX as i64) {
        bail!("after_id must fit a nonnegative Telegram message id");
    }
    let topic = input
        .get("topic_id")
        .filter(|value| !value.is_null())
        .map(integer_id)
        .transpose()?;
    if topic.is_some_and(|id| id < 1 || id > i32::MAX as i64) {
        bail!("topic_id must be a positive Telegram message id");
    }
    Ok((after, topic))
}

pub async fn get_messages_after(api: &dyn Telegram, input: &Value) -> Result<Value> {
    AccessPolicy::from_environment()?
        .check("get_messages_after", input, api)
        .await?;
    get_messages_after_scoped(api, input).await
}

pub(crate) async fn get_messages_after_scoped(api: &dyn Telegram, input: &Value) -> Result<Value> {
    let limit = args::limit(input, "limit", 50, 100)?;
    let (after, topic) = history_ids(input)?;
    let selector = peer_selector(args::required(input, "chat_id")?)?;
    let peer = api.resolve_peer(&selector).await?;
    history_page(api, &peer, after, topic, limit, true).await
}

async fn history_page(
    api: &dyn Telegram,
    peer: &Value,
    after: Option<i64>,
    topic: Option<i64>,
    limit: i64,
    include_titles: bool,
) -> Result<Value> {
    let chat_id = marked_peer(peer).context("The selected chat has no marked identity")?;
    if after == Some(i32::MAX as i64) {
        return Ok(
            json!({"chat_id":chat_id,"messages":[],"has_more":false,"next_after_id":after,"untrusted_content":true}),
        );
    }
    let offset = after.map(|id| id + 1).unwrap_or(0);
    let add_offset = if after.is_some() { -limit } else { 0 };
    let mut request = json!({"peer":peer,"offset_id":offset,"offset_date":0,"add_offset":add_offset,"limit":limit,"max_id":0,"min_id":after.unwrap_or(0),"hash":"0"});
    let method = if let Some(topic) = topic {
        request["msg_id"] = json!(topic);
        "messages.getReplies"
    } else {
        "messages.getHistory"
    };
    let result = api.invoke(method, request).await?;
    let fetched = result["messages"]
        .as_array()
        .context("Telegram did not return a message page")?;
    // Advance past filtered topics but never borrow another peer's cursor.
    let scanned = fetched.iter().filter_map(|message| {
        let id = integer_id(&message["id"]).ok()?;
        let matches_peer = marked_peer(&message["peer_id"]).as_ref() == Some(&chat_id)
            || (message["_"] == "messageEmpty" && message["peer_id"].is_null());
        (matches_peer && id > after.unwrap_or(0) && id <= i64::from(i32::MAX))
            .then_some((id, message))
    });
    let next = scanned.clone().map(|(id, _)| id).chain(after).max();
    let mut messages = scanned
        .map(|(_, message)| message)
        .filter(|message| message["_"] != "messageEmpty")
        .filter(|message| topic.is_none_or(|topic| message_topic_id(message, true) == Some(topic)))
        .map(|message| {
            let mut record = message_record(message, &result, peer, true);
            if let Some(topic) = topic {
                record["topic"] = json!(topic);
            }
            record
        })
        .collect::<Vec<_>>();
    messages.sort_by_key(|message| integer_id(&message["id"]).unwrap_or(0));
    let mut payload = json!({"chat_id":chat_id,"chat_type":chat_kind(peer,&result),"messages":messages,"has_more":fetched.len() as i64>=limit,"next_after_id":next,"topic_id":topic,"untrusted_content":true});
    if include_titles && is_forum(peer, &result) {
        let topics = messages
            .iter()
            .filter_map(|record| record["topic"].as_i64())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if !topics.is_empty() {
            match tokio::time::timeout(
                Duration::from_secs(5),
                api.invoke(
                    "messages.getForumTopicsByID",
                    json!({"peer":peer,"topics":topics}),
                ),
            )
            .await
            {
                Ok(Ok(response)) => {
                    let mut names = serde_json::Map::new();
                    for topic in response["topics"].as_array().into_iter().flatten() {
                        if let (Ok(id), Some(title)) =
                            (integer_id(&topic["id"]), topic["title"].as_str())
                            && topics.contains(&id)
                        {
                            names.insert(
                                id.to_string(),
                                json!(title.chars().take(256).collect::<String>()),
                            );
                        }
                    }
                    if !names.is_empty() {
                        payload["topics"] = Value::Object(names);
                    }
                }
                _ => {
                    payload["topic_titles_unavailable"] = json!(true);
                }
            }
        }
    }
    Ok(payload)
}

pub async fn get_messages_after_batch(api: &dyn Telegram, input: &Value) -> Result<Value> {
    get_messages_after_batch_with_policy(api, input, &AccessPolicy::from_environment()?).await
}

struct Checkpoint<'a> {
    input: &'a Value,
    selector: Value,
    after: Option<i64>,
    topic: Option<i64>,
}

fn checkpoints(input: &Value) -> Result<Vec<Checkpoint<'_>>> {
    let items = args::required(input, "checkpoints")?
        .as_array()
        .context("checkpoints must be an array")?;
    ensure!(
        (1..=20).contains(&items.len()),
        "Supply 1 to 20 checkpoints"
    );
    let mut seen = HashSet::new();
    let mut checkpoints = Vec::with_capacity(items.len());
    for item in items {
        let fields = item
            .as_object()
            .context("Each checkpoint must be an object")?;
        ensure!(
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "chat_id" | "after_id" | "topic_id")),
            "Unknown checkpoint field"
        );
        let chat = args::required(item, "chat_id")?;
        ensure!(
            chat.is_i64() || chat.is_string(),
            "chat_id must be an integer or string"
        );
        let selector = peer_selector(chat)?;
        let key = crate::state::normalize_key(&selector);
        ensure!(!key.is_empty(), "chat_id cannot be blank");
        let key = key.parse::<i64>().map_or(key, |id| id.to_string());
        ensure!(seen.insert(key), "Checkpoints must have unique chats");
        for field in ["after_id", "topic_id"] {
            ensure!(
                item.get(field).is_none_or(Value::is_i64),
                "{field} must be an integer"
            );
        }
        let (after, topic) = history_ids(item)?;
        checkpoints.push(Checkpoint {
            input: item,
            selector,
            after,
            topic,
        });
    }
    Ok(checkpoints)
}

pub async fn get_messages_after_batch_with_policy(
    api: &dyn Telegram,
    input: &Value,
    policy: &AccessPolicy,
) -> Result<Value> {
    let limit = input
        .get("limit_per_chat")
        .or_else(|| input.get("limit"))
        .map(|value| {
            value
                .as_i64()
                .filter(|n| *n > 0)
                .context("limit_per_chat must be a positive integer")
        })
        .transpose()?
        .unwrap_or(50)
        .min(100);
    let checkpoints = checkpoints(input)?;
    let mut results = Vec::with_capacity(checkpoints.len());
    let mut stopped = false;
    for Checkpoint {
        input,
        selector,
        after,
        topic,
    } in checkpoints
    {
        let mut row = json!({"chat_id":input["chat_id"],"messages":[],"next_after_id":after});
        if let Some(topic) = topic {
            row["topic_id"] = json!(topic);
        }
        if stopped {
            row["status"] = json!("deferred");
            row["error"] = json!("Not attempted because an earlier peer was rate limited.");
            row["retryable"] = json!(true);
            results.push(row);
            continue;
        }
        let scoped = policy.scoped("get_messages_after", input, api).await;
        let mut retryable = scoped.is_ok();
        let result = async {
            let scoped = scoped?;
            let peer = api.resolve_peer(&selector).await?;
            let marked = marked_peer(&peer).context("The selected chat has no marked identity")?;
            if !scoped.allows_message_event(&marked, None, topic) {
                retryable = false;
                bail!("Chat is outside the permitted scope");
            }
            // Batch rows need no topic titles. Keep each read to one history page.
            let mut page = history_page(api, &peer, after, topic, limit, false).await?;
            scoped.filter(&mut page)?;
            Ok(page)
        }
        .await;
        match result {
            Ok(mut page) => {
                row["status"] = json!("ok");
                row["messages"] = page["messages"].take();
                row["next_after_id"] = page["next_after_id"].take();
                row["has_more"] = page["has_more"].take();
            }
            Err(error) => {
                let wait = crate::backend::floodgate::retry_after_seconds(&error);
                let deferred = crate::backend::floodgate::is_deferred(&error);
                stopped = wait.is_some() || deferred;
                row["status"] = json!(if deferred { "deferred" } else { "failed" });
                row["retryable"] = json!(retryable || stopped);
                row["error"] = json!(if stopped {
                    "History reads are rate limited. Retry later."
                } else if retryable {
                    "Could not read this chat's history."
                } else {
                    "Chat or topic access could not be verified."
                });
                if let Some(seconds) = wait.filter(|seconds| *seconds > 0) {
                    row["retry_after_seconds"] = json!(seconds);
                }
            }
        }
        results.push(row);
    }
    Ok(json!({"results":results,"untrusted_content":true}))
}

fn is_forum(peer: &Value, result: &Value) -> bool {
    result["chats"].as_array().is_some_and(|chats| {
        chats.iter().any(|chat| {
            crate::state::normalize_key(&chat["id"])
                == crate::state::normalize_key(&peer["channel_id"])
                && chat["forum"] == json!(true)
        })
    })
}

pub fn message_topic_id(message: &Value, forum: bool) -> Option<i64> {
    if !forum {
        return None;
    }
    if message["action"]["_"] == "messageActionTopicCreate" {
        return integer_id(&message["id"]).ok();
    }
    if message["reply_to"]["forum_topic"] == json!(true) {
        integer_id(&message["reply_to"]["reply_to_top_id"])
            .ok()
            .or_else(|| integer_id(&message["reply_to"]["reply_to_msg_id"]).ok())
    } else {
        Some(1)
    }
}

pub fn message_reply_id(message: &Value) -> Option<i64> {
    let reply = integer_id(&message["reply_to"]["reply_to_msg_id"]).ok()?;
    if message["reply_to"]["forum_topic"] == json!(true) {
        let top = integer_id(&message["reply_to"]["reply_to_top_id"]).ok();
        if top.is_none() || top == Some(reply) {
            return None;
        }
    }
    Some(reply)
}

fn chat_kind(peer: &Value, result: &Value) -> &'static str {
    match peer["_"].as_str().unwrap_or("") {
        "inputPeerChat" => "group",
        "inputPeerChannel" => {
            if result["chats"].as_array().is_some_and(|chats| {
                chats.iter().any(|chat| {
                    crate::state::normalize_key(&chat["id"])
                        == crate::state::normalize_key(&peer["channel_id"])
                        && chat["megagroup"] == json!(true)
                })
            }) {
                "supergroup"
            } else {
                "channel"
            }
        }
        _ => "private",
    }
}

pub(crate) fn message_record(message: &Value, result: &Value, peer: &Value, media: bool) -> Value {
    let sender_id = marked_peer(&message["from_id"]);
    let sender = result["users"]
        .as_array()
        .and_then(|users| {
            users.iter().find(|user| {
                sender_id
                    .as_ref()
                    .is_some_and(|id| crate::state::normalize_key(&user["id"]) == *id)
            })
        })
        .map(|user| {
            let name = [user["first_name"].as_str(), user["last_name"].as_str()]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if name.is_empty() {
                "Deleted Account".to_owned()
            } else {
                name
            }
        });
    let mut record = message.clone();
    if !record.is_object() {
        return json!({"error":"invalid_message_record"});
    }
    record["text"] = message.get("message").cloned().unwrap_or(json!(""));
    record["chat_id"] = json!(marked_peer(peer));
    record["sender_id"] = json!(sender_id);
    record["sender"] = json!(sender);
    if let Some(timestamp) = message["date"]
        .as_i64()
        .or_else(|| message["date"].as_str().and_then(|date| date.parse().ok()))
        && let Some(date) = crate::time::format_utc_z_secs(timestamp)
    {
        record["date"] = json!(date);
    }
    if let Some(header) = message.get("reply_to").filter(|header| !header.is_null()) {
        record["reply_to_header"] = header.clone();
    }
    record["reply_to"] = json!(message_reply_id(message));
    if let Some(topic) = message_topic_id(message, is_forum(peer, result)) {
        record["topic"] = json!(topic);
    }
    let out = message["out"].as_bool().unwrap_or(false);
    record["out"] = json!(out);
    record["addressed"] = json!(
        !out && (chat_kind(peer, result) == "private"
            || message["mentioned"].as_bool().unwrap_or(false))
    );
    if let Some(duration) = crate::tools::messaging::helpers::note_duration(message) {
        record["duration"] = json!(duration);
    }
    if !media && let Some(fields) = record.as_object_mut() {
        fields.remove("media");
    }
    record
}
