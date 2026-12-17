use super::super::helpers::*;
use crate::{args, backend::Telegram};
use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn report_spam(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let peer = args::peer(api, a, "chat_id").await?;
    let settings = api
        .invoke("messages.getPeerSettings", json!({"peer":peer}))
        .await?;
    ensure!(
        settings["settings"]["report_spam"] == true,
        "Telegram does not allow a spam report for this chat"
    );
    let accepted = api
        .invoke("messages.reportSpam", json!({"peer":peer}))
        .await?;
    ensure!(
        accepted == true,
        "Telegram did not confirm the spam report. Check the chat before retrying"
    );
    Ok(json!({"reported":true,"chat_id":a["chat_id"]}))
}

// Non-channel message IDs are account-global. Verify the whole selection before any write.
async fn preflight(
    api: &dyn Telegram,
    peer: &Value,
    ids: &[i64],
) -> Result<BTreeMap<i64, Option<i64>>> {
    let expected = requested_peer(api, peer).await?;
    let mut found = BTreeMap::new();
    for batch in ids.chunks(100) {
        let page = message_batch(api, peer, batch).await?;
        for row in result_messages(&page) {
            let mid = id(&row, "id")?;
            ensure!(
                matches!(row["_"].as_str(), Some("message" | "messageService"))
                    && batch.contains(&mid)
                    && same_peer(&row["peer_id"], &expected),
                "Refusing to proceed: message id {mid} could not be verified in the requested conversation"
            );
            let album = if row["grouped_id"].is_null() {
                None
            } else {
                Some(args::integer(&row, "grouped_id", 0)?)
            };
            found.insert(mid, album);
        }
    }
    Ok(found)
}

fn require_all(ids: &[i64], found: &BTreeMap<i64, Option<i64>>) -> Result<()> {
    let missing: Vec<_> = ids.iter().filter(|id| !found.contains_key(*id)).collect();
    ensure!(
        missing.is_empty(),
        "Message IDs not found in the requested chat: {missing:?}. No changes were made"
    );
    Ok(())
}

#[derive(Default)]
struct Progress {
    submitted: usize,
    acknowledged: usize,
    pts_count: i64,
}

impl Drop for Progress {
    fn drop(&mut self) {
        // A dropped future cannot return an error to its caller.
        if self.submitted != self.acknowledged {
            tracing::warn!("Telegram batch stopped with an unconfirmed request");
        }
    }
}

pub(super) async fn delete(api: &dyn Telegram, name: &str, a: &Value) -> Result<Value> {
    let bulk = name == "delete_messages_bulk";
    let revoke = args::boolean(a, "revoke", bulk)?;
    let ids = if bulk {
        bulk_ids(a)?
    } else {
        vec![id(a, "message_id")?]
    };
    let peer = args::peer(api, a, "chat_id").await?;
    let channel = channel(&peer);
    ensure!(
        channel.is_none() || revoke,
        "A channel or supergroup has no private copy: revoke=false cannot delete messages there"
    );
    if channel.is_none() {
        let found = preflight(api, &peer, &ids).await?;
        if !bulk && found.is_empty() {
            return Ok(json!({"deleted":[],"already_missing":true}));
        }
        require_all(&ids, &found)?;
    }
    let mut progress = Progress::default();
    for batch in ids.chunks(100) {
        let (method, request) = match &channel {
            Some(channel) => (
                "channels.deleteMessages",
                json!({"channel":channel,"id":batch}),
            ),
            None => (
                "messages.deleteMessages",
                json!({"id":batch,"revoke":revoke}),
            ),
        };
        if !bulk {
            return api.invoke(method, request).await;
        }
        progress.submitted += batch.len();
        let response = api.invoke(method, request).await.map_err(|error| anyhow::anyhow!(
            "Bulk delete stopped: {error}. {} acknowledged, {} submitted, {} requested, pts_count {}. Check the chat before retrying the unconfirmed batch.",
            progress.acknowledged, progress.submitted, ids.len(), progress.pts_count
        ))?;
        progress.acknowledged += batch.len();
        progress.pts_count += response["pts_count"].as_i64().unwrap_or(0);
    }
    Ok(
        json!({"acknowledged_ids":progress.acknowledged,"submitted_ids":progress.submitted,"pts_count":progress.pts_count}),
    )
}

async fn forward_batches(
    api: &dyn Telegram,
    source: &Value,
    ids: Vec<i64>,
) -> Result<Vec<Vec<i64>>> {
    let found = preflight(api, source, &ids).await?;
    require_all(&ids, &found)?;
    let mut albums = BTreeMap::new();
    let mut groups: Vec<Vec<i64>> = Vec::new();
    for mid in ids {
        if let Some(&Some(album)) = found.get(&mid) {
            let index = *albums.entry(album).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[index].push(mid);
        } else {
            groups.push(vec![mid]);
        }
    }
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    for group in groups {
        ensure!(
            group.len() <= 100,
            "An album selection exceeds Telegram's 100-ID limit. Nothing was forwarded"
        );
        if batch.len() + group.len() > 100 {
            batches.push(std::mem::take(&mut batch));
        }
        batch.extend(group);
    }
    batches.push(batch);
    Ok(batches)
}

pub(super) async fn forward(api: &dyn Telegram, name: &str, a: &Value) -> Result<Value> {
    let bulk = name == "forward_messages";
    let mut message_ids = if bulk {
        bulk_ids(a)?
    } else {
        ids(a, "message_id")?
    };
    let drop_author = name == "copy_message" || args::boolean(a, "drop_author", false)?;
    let drop_captions = args::boolean(a, "drop_captions", false)?;
    ensure!(
        !drop_captions || drop_author,
        "drop_captions requires drop_author=true or copy_message"
    );
    let (when, when_online) = schedule_or_when_online(a, "when")?;
    let repeat = repeat(a)?;
    let source = args::peer(api, a, "from_chat_id").await?;
    let destination = args::peer(api, a, "to_chat_id").await?;
    validate_when_online(&destination, when_online, repeat)?;
    if !bulk && !a["message_id"].is_array() && args::boolean(a, "expand_album", true)? {
        let original = fetch(api, &source, message_ids[0]).await?;
        if original.get("grouped_id").is_some_and(|v| !v.is_null()) {
            let around = api
                .invoke(
                    "messages.getHistory",
                    history_request(source.clone(), 30, message_ids[0], -15),
                )
                .await?;
            let mut expanded: BTreeSet<i64> = message_ids.into_iter().collect();
            for message in result_messages(&around) {
                if message["grouped_id"] == original["grouped_id"]
                    && same_peer(&message["peer_id"], &original["peer_id"])
                    && let Ok(mid) = id(&message, "id")
                {
                    expanded.insert(mid);
                }
            }
            message_ids = expanded.into_iter().collect();
        }
    }
    let mut req = json!({"from_peer":source,"to_peer":destination,"drop_author":drop_author,"drop_media_captions":drop_captions,"silent":args::boolean(a,"silent",false)?});
    if let Some(topic) = topic_root(a)? {
        req["top_msg_id"] = json!(topic);
    }
    if let Some(identity) = a.get("send_as").filter(|v| !v.is_null()) {
        req["send_as"] = api.resolve_peer(identity).await?;
    }
    if let Some(when) = when {
        req["schedule_date"] = json!(when);
    }
    if let Some(repeat) = repeat {
        req["schedule_repeat_period"] = json!(repeat);
    }
    crate::tools::messaging::paid::apply_allow_paid_stars(&mut req, a)?;
    if message_ids.len() <= 100 {
        req["id"] = json!(message_ids);
        req["random_id"] = Value::Array(message_ids.iter().map(|_| args::random_id()).collect());
        return api
            .invoke("messages.forwardMessages", req)
            .await
            .map(super::sent_ids)
            .map_err(crate::tools::messaging::paid::format_paid_send_error)
            .map_err(format_schedule_error);
    }
    let batches = forward_batches(api, &source, message_ids).await?;
    let mut progress = Progress::default();
    let mut acknowledged = Vec::new();
    let mut destinations = Vec::new();
    let mut unconfirmed = Vec::new();
    for batch in batches {
        let nonces: Vec<_> = batch.iter().map(|_| args::random_id()).collect();
        req["id"] = json!(batch);
        req["random_id"] = json!(nonces);
        progress.submitted += batch.len();
        let response = match api.invoke("messages.forwardMessages", req.clone()).await {
            Ok(response) => response,
            Err(error) => {
                let error = crate::tools::messaging::paid::format_paid_send_error(error);
                bail!(
                    "Forward stopped: {error}. {} acknowledged, {} submitted. Acknowledged source IDs: {acknowledged:?}. Destination IDs: {destinations:?}. Check the destination before retrying the unconfirmed batch: {batch:?}.",
                    progress.acknowledged,
                    progress.submitted
                );
            }
        };
        progress.acknowledged += batch.len();
        for (mid, nonce) in batch.into_iter().zip(&nonces) {
            acknowledged.push(mid);
            if matches!(response["_"].as_str(), Some("updates" | "updatesCombined"))
                && let Some(destination) = sent_message_id(&response, nonce)
            {
                destinations.push(destination);
            } else {
                unconfirmed.push(mid);
            }
        }
    }
    Ok(json!({
        "acknowledged_source_ids":acknowledged, "submitted_ids":progress.submitted,
        "sent_message_ids":destinations, "unconfirmed_source_ids":unconfirmed
    }))
}
