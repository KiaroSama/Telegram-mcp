use super::base::{boolean, display_name, kind, limit, peer, string};
use crate::{
    backend::Telegram,
    server::access::{marked_peer, row_identity},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const FLAGS: &[&str] = &[
    "sort_by_value",
    "exclude_unsaved",
    "exclude_saved",
    "exclude_unlimited",
    "exclude_unique",
    "exclude_upgradable",
    "exclude_unupgradable",
    "exclude_hosted",
];

fn decimal(value: &Value) -> Option<String> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse::<i64>().ok())
        .map(|id| id.to_string())
}

fn sticker(document: &Value) -> Value {
    if kind(document) != "document" {
        return Value::Null;
    }
    let emoji = document["attributes"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|attr| {
            matches!(
                kind(attr),
                "documentAttributeSticker" | "documentAttributeCustomEmoji"
            )
            .then(|| attr["alt"].as_str())
            .flatten()
        });
    json!({"document_id":decimal(&document["id"]),"mime_type":document["mime_type"].as_str(),"emoji":emoji})
}

fn project_gift(saved: &Value, page: &Value) -> Option<Value> {
    let gift = &saved["gift"];
    let (gift_kind, gift_id, model) = match kind(gift) {
        "starGift" => ("regular", decimal(&gift["id"])?, &gift["sticker"]),
        "starGiftUnique" => (
            "collectible",
            decimal(&gift["gift_id"])?,
            gift["attributes"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|attr| kind(attr) == "starGiftAttributeModel")
                .map_or(&Value::Null, |attr| &attr["document"]),
        ),
        _ => return None,
    };
    let sender = if saved["name_hidden"] == true {
        None
    } else {
        marked_peer(&saved["from_id"]).map(|id| {
            let row = [&page["users"], &page["chats"]].into_iter().filter_map(Value::as_array).flatten()
                .find(|row| row_identity(row).as_deref() == Some(id.as_str()));
            json!({"peer_id":id,"name":row.map(display_name),"username":row.and_then(|r| r["username"].as_str())})
        })
    };
    let date = saved["date"].as_i64();
    let pinned = saved["pinned_to_top"] == true;
    let mut out = json!({
        "kind":gift_kind,"gift_id":gift_id,"title":gift["title"].as_str(),
        "date":date,"sticker":sticker(model),"stars":decimal(&gift["stars"]),
        "convert_stars":decimal(&saved["convert_stars"]).or_else(|| decimal(&gift["convert_stars"])),
        "sender":sender,"message":saved["message"]["text"].as_str(),"pinned_to_top":pinned,
        "unsaved":saved["unsaved"] == true,"can_upgrade":saved["can_upgrade"] == true,
        "refunded":saved["refunded"] == true,
        "collection_ids":saved["collection_id"].as_array().map(Vec::as_slice).unwrap_or_default()
    });
    if gift_kind == "collectible" {
        out["collectible_id"] = json!(decimal(&gift["id"]));
        out["slug"] = json!(gift["slug"].as_str());
        out["number"] = json!(gift["num"].as_i64());
        if let (Some(amount), Some(currency)) = (
            decimal(&gift["value_amount"]),
            gift["value_currency"].as_str(),
        ) {
            out["estimated_value"] = json!({"amount":amount,"currency":currency,"usd_amount":decimal(&gift["value_usd_amount"])});
        }
    }
    Some(out)
}

pub(super) async fn run(api: &dyn Telegram, args: &Value) -> Result<Value> {
    let limit = limit(args, "limit", 50, 100)?;
    let offset = string(args, "offset", "")?;
    let include_collections = boolean(args, "include_collections", false)?;
    let mut params = json!({"limit":limit,"offset":offset});
    for &flag in FLAGS {
        params[flag] = json!(boolean(args, flag, false)?);
    }
    if let Some(value) = args.get("collection_id").filter(|v| !v.is_null()) {
        let id = value
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| *n > 0)
            .context("collection_id must be a positive 32-bit integer")?;
        params["collection_id"] = json!(id);
    }
    let peer = peer(api, args, "peer_id").await?;
    ensure!(
        matches!(
            kind(&peer),
            "inputPeerUser" | "inputPeerSelf" | "inputPeerChannel"
        ),
        "Peer gifts require a user or channel; basic chats are not supported"
    );
    let peer_id = if let Some(id) = marked_peer(&peer).or_else(|| api.pinned_identity(&peer)) {
        id
    } else {
        let resolved = crate::tools::messaging::helpers::requested_peer(api, &peer).await?;
        marked_peer(&resolved).context("Telegram returned a peer without an identity")?
    };
    params["peer"] = peer.clone();
    let page = api.invoke("payments.getSavedStarGifts", params).await?;
    let gifts: Vec<_> = page["gifts"]
        .as_array()
        .context("Telegram returned no peer gift list")?
        .iter()
        .filter_map(|gift| project_gift(gift, &page))
        .collect();
    let mut result = json!({"peer_id":peer_id,"count":page["count"].as_i64().unwrap_or(0).max(0),
        "gifts":gifts,"next_offset":page["next_offset"].as_str(),"collections":null,
        "collections_error":null,"untrusted_content":true});
    if include_collections {
        let collections = api
            .invoke(
                "payments.getStarGiftCollections",
                json!({"peer":peer,"hash":0}),
            )
            .await;
        if let Ok(response) = collections
            && let Some(rows) = response["collections"].as_array()
        {
            result["collections"] = json!(
                rows.iter()
                    .map(|row| json!({
                        "id":row["collection_id"].as_i64(),"title":row["title"].as_str(),
                        "gift_count":row["gifts_count"].as_i64(),"icon":sticker(&row["icon"])
                    }))
                    .collect::<Vec<_>>()
            );
        } else {
            // The page succeeded. Do not surface RPC details in the independent collection error.
            result["collections_error"] = json!("Telegram gift collections are unavailable");
        }
    }
    Ok(result)
}
