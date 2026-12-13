use super::{global, id, projection, result_messages};
use crate::{args, backend::Telegram, server::access::marked_peer};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

fn quota(flood: &Value) -> Value {
    json!({
        "query_is_free":flood["query_is_free"] == true,
        "total_daily":flood["total_daily"], "remains":flood["remains"],
        "wait_till":flood["wait_till"], "stars_amount":flood["stars_amount"]
    })
}

fn premium_required(error: &anyhow::Error) -> bool {
    error
        .to_string()
        .split_ascii_whitespace()
        .any(|word| matches!(word, "PREMIUM_ACCOUNT_REQUIRED" | "PREMIUM_REQUIRED"))
}

pub(super) async fn search(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let query = args::text(a, "query")?;
    ensure!(!query.trim().is_empty(), "query cannot be empty");
    let limit = args::integer(a, "limit", 20)?;
    ensure!(
        (1..=100).contains(&limit),
        "limit must be between 1 and 100"
    );
    let check_only = args::boolean(a, "check_only", false)?;
    let scope = json!({"tool":"search_public_posts","session":api.cache_key(),"account":a["account"],"query":query});
    let offset = if a["cursor"].is_null() {
        json!({"offset_peer":{"_":"inputPeerEmpty"},"offset_rate":0,"offset_id":0})
    } else {
        global::load(&a["cursor"], &scope)?
    };
    let mut allowance = match api
        .invoke("channels.checkSearchPostsFlood", json!({"query":query}))
        .await
    {
        Ok(flood) => quota(&flood),
        Err(error) if premium_required(&error) => {
            return Ok(json!({"reason":"telegram_premium_required","quota":null,"messages":[]}));
        }
        Err(error) => return Err(error),
    };
    if check_only {
        return Ok(json!({"quota":allowance,"messages":[]}));
    }
    if allowance["query_is_free"] != true && allowance["remains"].as_i64().is_none_or(|n| n <= 0) {
        return Ok(json!({"reason":"no_free_search_slots","quota":allowance,"messages":[]}));
    }
    // Build from the server-held offset only. Never forward payment flags from callers.
    let mut request = offset.clone();
    request["query"] = json!(query);
    request["limit"] = json!(limit);
    let response = match api.invoke("channels.searchPosts", request).await {
        Ok(page) => projection::link_page(page),
        Err(error) if premium_required(&error) => {
            return Ok(
                json!({"reason":"telegram_premium_required","quota":allowance,"messages":[]}),
            );
        }
        Err(error) => return Err(error),
    };
    if response["search_flood"].is_object() {
        allowance = quota(&response["search_flood"]);
    }
    let mut posts = result_messages(&response);
    posts.retain(|post| post["peer_id"]["_"] == "peerChannel");
    let channels: std::collections::HashMap<_, _> = response["chats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|chat| chat["_"] == "channel")
        .filter_map(|chat| Some((args::integer(chat, "id", 0).ok()?, chat)))
        .collect();
    for post in &mut posts {
        let channel = args::integer(&post["peer_id"], "channel_id", 0)?;
        let chat = channels.get(&channel).copied();
        post["chat_id"] = json!(marked_peer(&post["peer_id"]));
        post["channel_username"] = json!(
            chat.and_then(|c| c["username"].as_str())
                .filter(|s| !s.is_empty())
        );
        post["chat_name"] = chat
            .and_then(|c| c.get("title"))
            .filter(|v| v.is_string())
            .unwrap_or(&post["chat_id"])
            .clone();
        post["link"] = if post["channel_username"].is_string() {
            post["permalink"].clone()
        } else {
            Value::Null
        };
    }
    let mut cursor = None;
    if (response["_"] == "messages.messagesSlice" || !response["next_rate"].is_null())
        && let Some(last) = posts.last()
    {
        let rate = response["next_rate"]
            .as_i64()
            .filter(|n| *n != 0)
            .or_else(|| last["date"].as_i64())
            .and_then(|n| i32::try_from(n).ok())
            .context("Telegram returned an invalid public post offset")?;
        let peer = global::next_peer(api, &response, &last["peer_id"]).await?;
        let next = json!({"offset_peer":peer,"offset_rate":rate,"offset_id":id(last,"id")?});
        if next != offset {
            cursor = Some(global::save(&scope, &next)?);
        }
    }
    let mut result = json!({"messages":posts,"quota":allowance,"next_cursor":cursor,"exhausted":cursor.is_none(),"has_more":cursor.is_some()});
    global::public(&mut result);
    Ok(result)
}
