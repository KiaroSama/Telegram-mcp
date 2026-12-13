use super::super::helpers::{id, requested_peer};
use crate::{
    args,
    backend::Telegram,
    sanitize::{full_name, sanitize_user_content},
    server::access::{marked_peer, row_identity},
    text_fidelity::READ_MESSAGE_MAX_CHARS,
    tools::identity::public_username,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;

fn entities_by_peer(page: &Value) -> HashMap<String, &Value> {
    ["chats", "users"]
        .into_iter()
        .flat_map(|key| page[key].as_array().into_iter().flatten())
        .filter_map(|row| Some((row_identity(row)?, row)))
        .collect()
}

fn reply_topic(draft: &Value) -> Option<i64> {
    draft["reply_to"]["top_msg_id"]
        .as_i64()
        .filter(|id| *id > 0)
}

fn project(
    row: &Value,
    peer: &Value,
    chat_id: Option<&str>,
    entity: &Value,
    topic: Option<i64>,
) -> Value {
    let draft = &row["draft"];
    let raw = draft["message"].as_str().unwrap_or_default();
    let message = if raw.is_empty() {
        String::new()
    } else {
        sanitize_user_content(Some(raw), READ_MESSAGE_MAX_CHARS)
    };
    let name = entity["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| full_name(entity["first_name"].as_str(), entity["last_name"].as_str()));
    let kind = match peer["_"].as_str() {
        Some("peerChat" | "inputPeerChat") => "group",
        Some("peerChannel" | "inputPeerChannel") => {
            if entity["megagroup"] == true || entity["forum"] == true {
                "supergroup"
            } else {
                "channel"
            }
        }
        _ => "private",
    };
    json!({
        "chat_id":chat_id,"chat_name":(!name.is_empty()).then_some(name),
        "username":public_username(entity),"chat_type":kind,
        "topic_id":topic.or_else(|| reply_topic(draft)),"saved_peer_id":marked_peer(&row["saved_peer_id"]),
        "message":message,"text_fidelity":raw,"entities":draft["entities"].as_array().map(Vec::as_slice).unwrap_or_default(),
        "date":draft["date"],"no_webpage":draft["no_webpage"] == true,"invert_media":draft["invert_media"] == true,
        "reply_to_msg_id":draft["reply_to"]["reply_to_msg_id"],"has_media":!draft["media"].is_null(),"effect":draft["effect"]
    })
}

async fn all(api: &dyn Telegram) -> Result<Value> {
    let mut page = api.invoke("messages.getAllDrafts", json!({})).await?;
    ensure!(page.is_object(), "Invalid Telegram draft response");
    let entities = entities_by_peer(&page);
    let drafts: Vec<_> = page["updates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| u["_"] == "updateDraftMessage" && u["draft"]["_"] == "draftMessage")
        .map(|u| {
            let chat_id = marked_peer(&u["peer"]);
            let entity = chat_id
                .as_ref()
                .and_then(|id| entities.get(id))
                .copied()
                .unwrap_or(&Value::Null);
            let topic = u["top_msg_id"].as_i64().filter(|id| *id > 0);
            project(u, &u["peer"], chat_id.as_deref(), entity, topic)
        })
        .collect();
    page["count"] = json!(drafts.len());
    page["drafts"] = Value::Array(drafts);
    page["untrusted_content"] = json!(true);
    Ok(page)
}

pub(super) async fn read(api: &dyn Telegram, args: &Value) -> Result<Value> {
    if args["chat_id"].is_null() {
        ensure!(
            args["topic_id"].is_null(),
            "topic_id requires chat_id when reading drafts"
        );
        return all(api).await;
    }
    let topic = if args["topic_id"].is_null() {
        None
    } else {
        ensure!(args["topic_id"].is_i64(), "topic_id must be an integer");
        Some(id(args, "topic_id")?)
    };
    let peer = args::peer(api, args, "chat_id").await?;
    let specific = topic.is_some_and(|id| id > 1);
    let page = if specific {
        api.invoke(
            "messages.getForumTopicsByID",
            json!({"peer":peer,"topics":[topic]}),
        )
        .await?
    } else {
        api.invoke(
            "messages.getPeerDialogs",
            json!({"peers":[{"_":"inputDialogPeer","peer":peer}]}),
        )
        .await?
    };
    let mut chat_id = marked_peer(&peer).or_else(|| api.pinned_identity(&peer));
    if chat_id.is_none() && peer["_"] == "inputPeerSelf" {
        chat_id = page["users"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|user| user["_"] == "user" && user["self"] == true)
            .and_then(row_identity);
        if chat_id.is_none() {
            chat_id = marked_peer(&requested_peer(api, &peer).await?);
        }
    }
    let chat_id = chat_id.context("Could not identify the requested draft peer")?;
    let entities = entities_by_peer(&page);
    let entity = entities.get(&chat_id).copied().unwrap_or(&Value::Null);
    let key = if specific { "topics" } else { "dialogs" };
    let draft = page[key]
        .as_array()
        .context("Invalid Telegram draft response")?
        .iter()
        .find(|row| {
            marked_peer(&row["peer"]).as_deref() == Some(chat_id.as_str())
                && if specific {
                    row["_"] == "forumTopic" && row["id"].as_i64() == topic
                } else {
                    row["_"] == "dialog"
                }
        })
        .filter(|row| {
            row["draft"]["_"] == "draftMessage"
                && topic
                    .zip(reply_topic(&row["draft"]))
                    .is_none_or(|(a, b)| a == b)
        })
        .map(|row| project(row, &peer, Some(&chat_id), entity, topic));
    Ok(
        json!({"chat_id":chat_id,"topic_id":topic,"has_draft":draft.is_some(),
        "draft":draft,"drafts":draft.as_slice(),"count":draft.as_slice().len(),"untrusted_content":true}),
    )
}
