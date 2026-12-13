use crate::{
    args,
    permalinks::{MessagePermalinkTarget, message_permalink},
    sanitize::project_entity_fields,
    text_fidelity::{ProjectionOptions, READ_MESSAGE_MAX_CHARS},
};
use serde_json::Value;
use std::collections::HashMap;

pub(super) fn text(value: &mut Value) {
    if let Some(duration) = super::note_duration(value) {
        value["duration"] = duration.into();
    }
    match value {
        Value::Object(fields) => {
            let options = ProjectionOptions {
                max_chars: Some(READ_MESSAGE_MAX_CHARS),
                ..ProjectionOptions::fidelity()
            };
            let primary = if fields.get("message").is_some_and(Value::is_string) {
                "message"
            } else {
                "text"
            };
            project_entity_fields(fields, primary, "entities", options, None);
            project_entity_fields(fields, "quote_text", "quote_entities", options, None);
            if primary == "message"
                && let Some(Value::String(text)) = fields.get_mut("text")
            {
                *text = crate::text_fidelity::project_text(Some(text), &[], options).text;
            }
            crate::sanitize::project_media_fields(fields);
            for child in fields
                .values_mut()
                .filter(|v| v.is_object() || v.is_array())
            {
                self::text(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(self::text),
        _ => (),
    }
}

fn peer_key(peer: &Value) -> Option<(&'static str, i64)> {
    let (kind, key) = match peer["_"].as_str()? {
        "peerChannel" => ("channel", "channel_id"),
        "peerUser" => ("user", "user_id"),
        "peerChat" => ("chat", "chat_id"),
        _ => return None,
    };
    Some((kind, args::integer(peer, key, 0).ok().filter(|v| *v != 0)?))
}

pub(super) fn link(message: &mut Value, username: Option<&str>) {
    let Some((kind, id)) = peer_key(&message["peer_id"]) else {
        return;
    };
    if let Some(link) = message_permalink(
        MessagePermalinkTarget {
            message_id: args::integer(message, "id", 0).unwrap_or(0),
            username,
            chat_id: Some(id),
            is_channel_or_supergroup: kind == "channel",
        },
        None,
    ) {
        message["permalink"] = Value::String(link);
    }
}

// Use each RPC page's own peer table before a paging or filtering wrapper discards it.
pub(super) fn link_page(mut response: Value) -> Value {
    let mut names = HashMap::new();
    for (table, kind) in [("users", "user"), ("chats", "chat"), ("chats", "channel")] {
        for e in response[table]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["_"] == kind)
        {
            if let (Ok(id), Some(name)) = (args::integer(e, "id", 0), e["username"].as_str()) {
                names.insert((kind, id), name.to_owned());
            }
        }
    }
    for key in ["messages", "fetched_messages"] {
        if let Some(rows) = response.get_mut(key).and_then(Value::as_array_mut) {
            for row in rows {
                let username = peer_key(&row["peer_id"]).and_then(|key| names.get(&key));
                if row["_"] != "messageEmpty" {
                    link(row, username.map(String::as_str));
                }
            }
        }
    }
    response
}
