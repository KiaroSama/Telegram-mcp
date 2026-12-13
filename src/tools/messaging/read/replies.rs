use super::{id, message_batch, projection, requested_peer, result_messages, same_peer};
use crate::{
    backend::Telegram,
    tools::local::upstream_events::{message_reply_id, message_topic_id},
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn parent_id(row: &Value, expected: &Value) -> Option<i64> {
    let header = &row["reply_to"];
    let peer = &header["reply_to_peer_id"];
    if (!peer.is_null() && !same_peer(peer, expected)) || header["reply_to_scheduled"] == true {
        return None;
    }
    message_reply_id(row).filter(|mid| (1..=i64::from(i32::MAX)).contains(mid))
}

pub(super) async fn expand(
    api: &dyn Telegram,
    peer: &Value,
    response: &mut Value,
    topic: Option<i64>,
) -> Result<()> {
    let expected = requested_peer(api, peer).await?;
    let forum = topic.is_some()
        || response["chats"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|chat| {
                chat["forum"] == true
                    && same_peer(
                        &json!({"_":"peerChannel","channel_id":chat["id"]}),
                        &expected,
                    )
            })
        || response["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|m| m["reply_to"]["forum_topic"] == true);
    let Some(rows) = response.get_mut("messages").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    rows.retain(|row| {
        matches!(row["_"].as_str(), Some("message" | "messageService"))
            && same_peer(&row["peer_id"], &expected)
            && topic.is_none_or(|id| message_topic_id(row, true) == Some(id))
    });
    let wanted: BTreeSet<_> = rows
        .iter()
        .filter_map(|row| parent_id(row, &expected))
        .collect();
    // Snapshot before attaching any parents, so a reply chain never expands recursively.
    let mut parents = BTreeMap::new();
    for row in rows.iter_mut() {
        if let Some(topic) = message_topic_id(row, forum) {
            row["topic"] = json!(topic);
        }
        if let Ok(mid) = id(row, "id")
            && wanted.contains(&mid)
        {
            parents.insert(mid, row.clone());
        }
    }
    let missing: Vec<_> = wanted
        .into_iter()
        .filter(|mid| !parents.contains_key(mid))
        .collect();
    for batch in missing.chunks(100) {
        let page = projection::link_page(message_batch(api, peer, batch).await?);
        for mut parent in result_messages(&page) {
            if matches!(parent["_"].as_str(), Some("message" | "messageService"))
                && same_peer(&parent["peer_id"], &expected)
                && let Ok(mid) = id(&parent, "id")
                && batch.contains(&mid)
            {
                if let Some(topic) = message_topic_id(&parent, forum) {
                    parent["topic"] = json!(topic);
                }
                parents.insert(mid, parent);
            }
        }
    }
    for row in rows {
        if let Some(mid) = parent_id(row, &expected)
            && let Some(parent) = parents.get(&mid)
            && let Some(thread) = message_topic_id(row, true)
            && message_topic_id(parent, true) == Some(thread)
        {
            row["replied_message"] = parent.clone();
        }
    }
    Ok(())
}
