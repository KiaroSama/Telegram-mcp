use super::base::{kind, limit, peer, string, user};
use crate::{backend::Telegram, server::access::row_identity};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn bare_id(row: &Value) -> Option<i64> {
    row["id"]
        .as_i64()
        .or_else(|| row["id"].as_str()?.parse().ok())
        .filter(|id| *id > 0)
}

pub(super) fn chat_type(row: &Value) -> Option<&'static str> {
    match kind(row) {
        "chat" | "chatForbidden" => Some("group"),
        "community" | "communityForbidden" => Some("supergroup"),
        "channel" | "channelForbidden" if row["megagroup"] == true || row["gigagroup"] == true => {
            Some("supergroup")
        }
        "channel" | "channelForbidden" => Some("channel"),
        _ => None,
    }
}

pub(super) async fn run(api: &dyn Telegram, args: &Value) -> Result<Value> {
    let format = string(args, "format", "raw")?;
    ensure!(
        matches!(format.as_str(), "raw" | "summary"),
        "format must be raw or summary"
    );
    let limit = limit(args, "limit", 100, 100)?;
    let max_id = match args.get("max_id") {
        None => 0,
        Some(value) => value
            .as_i64()
            .or_else(|| {
                let text = value.as_str()?;
                if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                text.parse().ok()
            })
            .filter(|id| *id >= 0)
            .context("max_id must be a nonnegative 64-bit integer or decimal string")?,
    };
    let peer = peer(api, args, "user_id").await?;
    let raw = api
        .invoke(
            "messages.getCommonChats",
            json!({"user_id":user(&peer)?,"limit":limit,"max_id":max_id}),
        )
        .await?;
    if format == "raw" {
        return Ok(raw);
    }
    let chats = raw["chats"]
        .as_array()
        .context("Telegram returned no common chat list")?;
    let total = raw["count"].as_i64().filter(|n| *n >= 0);
    // Advance using the wire page even when projection or access policy drops every row.
    let next = chats.last().and_then(bare_id).filter(|id| *id != max_id);
    let mut seen = BTreeSet::new();
    let rows: Vec<_> = chats
        .iter()
        .filter_map(|row| {
            if kind(row) == "chat" && !row["migrated_to"].is_null() {
                return None;
            }
            let id = row_identity(row)?;
            let chat_type = chat_type(row)?;
            seen.insert(id.clone()).then(|| json!({
            "chat_id":id,"name":row["title"].as_str().unwrap_or_default(),"type":chat_type,
            "username":row["username"].as_str(),"member_count":row["participants_count"].as_i64()
        }))
        })
        .collect();
    Ok(
        json!({"format":"summary","returned":rows.len(),"chats":rows,"total":total,
        "next_max_id":next.map(|id| id.to_string()),"has_more":next.is_some(),"untrusted_content":true}),
    )
}
