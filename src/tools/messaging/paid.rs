use super::helpers::*;
use super::media::downloads::{declared_size, destination_in, download_location};
use crate::{args, backend::Telegram, permalinks, state::State};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use url::Url;

fn long_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
}

fn kind(v: &Value) -> &str {
    v.get("_").and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn apply_allow_paid_stars(request: &mut Value, a: &Value) -> Result<Option<i64>> {
    let Some(raw) = a.get("allow_paid_stars").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let stars = raw
        .as_i64()
        .or_else(|| raw.as_str().and_then(|s| s.parse::<i64>().ok()))
        .context("allow_paid_stars must be an integer")?;
    ensure!(stars > 0, "allow_paid_stars must be a positive integer");
    request["allow_paid_stars"] = json!(stars.to_string());
    Ok(Some(stars))
}

pub(crate) fn format_paid_send_error(error: anyhow::Error) -> anyhow::Error {
    let text = error.to_string();
    if let Some(pos) = text.find("ALLOW_PAYMENT_REQUIRED_") {
        let rest = &text[pos + "ALLOW_PAYMENT_REQUIRED_".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(stars) = digits.parse::<i64>()
            && stars > 0
        {
            return anyhow!(
                "Sending to this chat requires {stars} Telegram Stars per message ({text}). Re-run with allow_paid_stars={stars} to request Safeguard approval."
            );
        }
    }
    error
}

pub fn parse_message_link(raw: &str) -> Result<(Value, i64)> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "message_link must not be empty");
    let normalized = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&normalized).context("message_link must be a valid Telegram URL")?;
    let host = parsed
        .host_str()
        .context("message_link must include a Telegram host")?;
    ensure!(
        permalinks::is_recognized_link_host(host, None),
        "message_link host is not a recognized Telegram link domain"
    );
    let mut segments: Vec<&str> = parsed
        .path_segments()
        .context("message_link has no path")?
        .filter(|s| !s.is_empty())
        .collect();
    if segments.first() == Some(&"c") {
        ensure!(
            segments.len() == 3 || segments.len() == 4,
            "Private channel message links must match /c/<channel_id>/<message_id>"
        );
        let chan_id: i64 = segments[1]
            .parse()
            .context("Channel id in message_link must be a positive integer")?;
        ensure!(chan_id > 0, "Channel id in message_link must be positive");
        let msg_id: i64 = segments
            .last()
            .context("Missing message id in message_link")?
            .parse()
            .context("Message id in message_link must be a positive 32-bit integer")?;
        ensure!(
            (1..=i32::MAX as i64).contains(&msg_id),
            "Message id in message_link must be a positive 32-bit integer"
        );
        let marked = format!("-100{chan_id}")
            .parse::<i64>()
            .context("Channel id in message_link is out of range")?;
        return Ok((json!(marked), msg_id));
    }
    if segments.first() == Some(&"s") {
        segments.remove(0);
    }
    ensure!(
        segments.len() == 2 || segments.len() == 3,
        "Public message links must match /<username>/<message_id>"
    );
    let username = permalinks::normalize_public_username(segments[0], None)
        .context("message_link does not contain a valid Telegram username")?;
    let msg_id: i64 = segments
        .last()
        .context("Missing message id in message_link")?
        .parse()
        .context("Message id in message_link must be a positive 32-bit integer")?;
    ensure!(
        (1..=i32::MAX as i64).contains(&msg_id),
        "Message id in message_link must be a positive 32-bit integer"
    );
    Ok((json!(format!("@{username}")), msg_id))
}

pub(crate) fn message_link_peer(raw: &str) -> Result<Value> {
    parse_message_link(raw).map(|(peer, _)| peer)
}

async fn resolve_message_target(api: &dyn Telegram, a: &Value) -> Result<(Value, i64, Value)> {
    let has_link = a
        .get("message_link")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_chat = a.get("chat_id").is_some_and(|v| !v.is_null());
    let has_mid = a.get("message_id").is_some_and(|v| !v.is_null());
    if has_link {
        ensure!(
            !has_chat && !has_mid,
            "Pass either message_link or chat_id + message_id, not both"
        );
        let link = args::text(a, "message_link")?;
        let (peer_input, mid) = parse_message_link(link)?;
        let resolved = api.resolve_peer(&peer_input).await?;
        return Ok((resolved, mid, peer_input));
    }
    ensure!(
        has_chat && has_mid,
        "Pass message_link or both chat_id and message_id"
    );
    let p = args::peer(api, a, "chat_id").await?;
    let mid = id(a, "message_id")?;
    Ok((p, mid, a["chat_id"].clone()))
}

async fn stars_balance(api: &dyn Telegram) -> Result<Value> {
    let status = api
        .invoke(
            "payments.getStarsStatus",
            json!({"peer": {"_": "inputPeerSelf"}}),
        )
        .await?;
    let amount = long_i64(&status["balance"]["amount"]).unwrap_or(0);
    let nanos = status["balance"]["nanos"].as_i64().unwrap_or(0);
    Ok(json!({"amount": amount, "nanos": nanos}))
}

pub(super) async fn paid_message_requirement(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let include_balance = args::boolean(a, "include_balance", false)?;
    let p = args::peer(api, a, "chat_id").await?;
    let mut out = match kind(&p) {
        "inputPeerSelf" => json!({
            "chat_id": a["chat_id"],
            "peer_type": "self",
            "requires_paid_stars": false,
            "stars_amount": 0,
            "entity_stars_amount": 0,
            "exempt": false,
        }),
        "inputPeerChat" => json!({
            "chat_id": a["chat_id"],
            "peer_type": "group",
            "requires_paid_stars": false,
            "stars_amount": 0,
            "entity_stars_amount": 0,
            "exempt": false,
        }),
        "inputPeerUser" => {
            let input_user = json!({
                "_": "inputUser",
                "user_id": p["user_id"],
                "access_hash": p["access_hash"],
            });
            let full = api
                .invoke("users.getFullUser", json!({"id": input_user}))
                .await?;
            let settings = api
                .invoke("messages.getPeerSettings", json!({"peer": p}))
                .await
                .ok();
            let user_row = full["users"]
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|u| long_i64(&u["id"]) == long_i64(&p["user_id"]))
                })
                .cloned()
                .unwrap_or(Value::Null);
            let entity_stars = long_i64(&user_row["send_paid_messages_stars"])
                .unwrap_or(0)
                .max(0);
            let full_stars = long_i64(&full["full_user"]["send_paid_messages_stars"]);
            let charge_stars = settings
                .as_ref()
                .and_then(|s| long_i64(&s["settings"]["charge_paid_message_stars"]));
            let effective = charge_stars.or(full_stars).unwrap_or(0).max(0);
            json!({
                "chat_id": a["chat_id"],
                "peer_type": "user",
                "requires_paid_stars": effective > 0,
                "stars_amount": effective,
                "entity_stars_amount": entity_stars,
                "exempt": entity_stars > 0 && effective == 0,
            })
        }
        "inputPeerChannel" => {
            let input_channel = json!({
                "_": "inputChannel",
                "channel_id": p["channel_id"],
                "access_hash": p["access_hash"],
            });
            let full = api
                .invoke("channels.getFullChannel", json!({"channel": input_channel}))
                .await?;
            let chat_row = full["chats"]
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|c| long_i64(&c["id"]) == long_i64(&p["channel_id"]))
                })
                .cloned()
                .unwrap_or(Value::Null);
            let entity_stars = long_i64(&chat_row["send_paid_messages_stars"])
                .unwrap_or(0)
                .max(0);
            let full_stars = long_i64(&full["full_chat"]["send_paid_messages_stars"]);
            let effective = full_stars.or(Some(entity_stars)).unwrap_or(0).max(0);
            let peer_type = if chat_row["monoforum"] == true {
                "monoforum"
            } else if chat_row["megagroup"] == true {
                "supergroup"
            } else {
                "channel"
            };
            json!({
                "chat_id": a["chat_id"],
                "peer_type": peer_type,
                "requires_paid_stars": effective > 0,
                "stars_amount": effective,
                "entity_stars_amount": entity_stars,
                "exempt": entity_stars > 0 && effective == 0,
                "paid_messages_available": full["full_chat"]["paid_messages_available"] == true,
                "broadcast_messages_allowed": chat_row["broadcast_messages_allowed"] == true,
                "linked_monoforum_id": chat_row["linked_monoforum_id"],
            })
        }
        other => bail!("Unsupported peer type for paid message check: {other}"),
    };
    if include_balance {
        out["stars_balance"] = stars_balance(api).await?;
    }
    out["untrusted_content"] = json!(true);
    Ok(out)
}

fn extended_item_summary(index: usize, entry: &Value) -> Value {
    match kind(entry) {
        "messageExtendedMediaPreview" => {
            let is_video = entry.get("video_duration").is_some_and(|v| !v.is_null());
            json!({
                "index": index,
                "state": "locked_preview",
                "media_type": if is_video { "video" } else { "photo_or_media" },
                "width": entry["w"],
                "height": entry["h"],
                "video_duration": entry["video_duration"],
                "has_thumb": entry.get("thumb").is_some_and(|v| !v.is_null()),
                "downloadable": false,
            })
        }
        "messageExtendedMedia" => {
            let inner = &entry["media"];
            let media_type = match kind(inner) {
                "messageMediaPhoto" => "photo",
                "messageMediaDocument" => "document",
                _ => "other",
            };
            json!({
                "index": index,
                "state": "unlocked",
                "media_type": media_type,
                "size": declared_size(inner),
                "mime_type": inner["document"]["mime_type"],
                "downloadable": inner.get("photo").is_some() || inner.get("document").is_some(),
            })
        }
        other => json!({
            "index": index,
            "state": "unknown",
            "constructor": other,
            "downloadable": false,
        }),
    }
}

pub(crate) fn paid_media_summary(media: &Value) -> Option<Value> {
    if kind(media) != "messageMediaPaidMedia" {
        return None;
    }
    let stars_amount = long_i64(&media["stars_amount"]).unwrap_or(0);
    let entries = media["extended_media"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let items: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| extended_item_summary(i, e))
        .collect();
    let purchased = !items.is_empty() && items.iter().all(|i| i["state"] == "unlocked");
    Some(json!({
        "is_paid_media": true,
        "stars_amount": stars_amount,
        "purchased": purchased,
        "item_count": items.len(),
        "items": items,
    }))
}

pub(crate) fn unwrap_paid_media(media: Value, mid: i64, a: &Value) -> Result<Value> {
    if kind(&media) != "messageMediaPaidMedia" {
        return Ok(media);
    }
    let stars = long_i64(&media["stars_amount"]).unwrap_or(0);
    let entries = media["extended_media"]
        .as_array()
        .context("Paid media contains no items")?;
    ensure!(
        !entries.is_empty() && entries.iter().all(|e| kind(e) == "messageExtendedMedia"),
        "This message contains paid media ({stars} Stars) that has not been purchased yet. Inspect with inspect_paid_media and purchase with buy_paid_media before downloading."
    );
    let idx = if a.get("media_index").is_some_and(|v| !v.is_null()) {
        let index = args::integer(a, "media_index", -1)?;
        ensure!(
            index >= 0 && (index as usize) < entries.len(),
            "media_index {index} is out of range ({} items)",
            entries.len()
        );
        index as usize
    } else {
        ensure!(
            entries.len() == 1,
            "Specify media_index (0..{}) to select one item from this paid media message",
            entries.len()
        );
        0
    };
    Ok(with_media_filename(&entries[idx]["media"], mid, idx))
}

pub(super) async fn inspect_paid_media(api: &dyn Telegram, a: &Value) -> Result<Value> {
    let include_balance = args::boolean(a, "include_balance", false)?;
    let (p, mid, target_label) = resolve_message_target(api, a).await?;
    let message = fetch(api, &p, mid).await?;
    let media = &message["media"];
    let mut out = if let Some(summary) = paid_media_summary(media) {
        let mut obj = summary;
        obj["chat"] = target_label;
        obj["message_id"] = json!(mid);
        obj
    } else {
        json!({
            "chat": target_label,
            "message_id": mid,
            "is_paid_media": false,
            "media_type": kind(media),
        })
    };
    if include_balance {
        out["stars_balance"] = stars_balance(api).await?;
    }
    out["untrusted_content"] = json!(true);
    Ok(out)
}

fn find_extended_in_updates(value: &Value, mid: i64) -> Option<Vec<Value>> {
    let updates = value["updates"].as_array()?;
    for u in updates {
        if kind(u) == "updateMessageExtendedMedia"
            && u["msg_id"].as_i64() == Some(mid)
            && let Some(items) = u["extended_media"].as_array()
        {
            return Some(items.clone());
        }
    }
    None
}

fn invoice_stars_total(form: &Value) -> Result<i64> {
    ensure!(
        kind(form) == "payments.paymentFormStars",
        "Payment form is not a Telegram Stars form"
    );
    if let Some(currency) = form["invoice"]["currency"].as_str() {
        ensure!(
            currency == "XTR",
            "Expected XTR currency on Stars payment form, got {currency}"
        );
    }
    let prices = form["invoice"]["prices"]
        .as_array()
        .context("Stars payment form invoice is missing prices")?;
    let mut total: i64 = 0;
    for item in prices {
        let amt = long_i64(&item["amount"]).context("Invalid Stars price amount in invoice")?;
        ensure!(amt >= 0, "Negative Stars price amount in invoice");
        total = total
            .checked_add(amt)
            .context("Stars invoice total overflowed")?;
    }
    Ok(total)
}

fn with_media_filename(media: &Value, mid: i64, index: usize) -> Value {
    if media.get("photo").is_some() {
        return media.clone();
    }
    let Some(doc) = media.get("document") else {
        return media.clone();
    };
    let has_name = doc["attributes"]
        .as_array()
        .is_some_and(|list| list.iter().any(|a| a["file_name"].as_str().is_some()));
    if has_name {
        return media.clone();
    }
    let ext = match doc["mime_type"].as_str().unwrap_or("") {
        "video/mp4" => ".mp4",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/webp" => ".webp",
        "audio/mpeg" => ".mp3",
        _ => ".bin",
    };
    let mut wrapped = media.clone();
    let mut attrs = doc["attributes"].as_array().cloned().unwrap_or_default();
    attrs.push(json!({
        "_": "documentAttributeFilename",
        "file_name": format!("paid-media-{mid}-{index}{ext}")
    }));
    wrapped["document"]["attributes"] = json!(attrs);
    wrapped
}

async fn download_unlocked_items(
    api: &dyn Telegram,
    state: &State,
    mid: i64,
    entries: &[Value],
    a: &Value,
) -> Result<Vec<Value>> {
    let cap = args::integer(a, "max_bytes", 50 * 1024 * 1024)?;
    ensure!(
        cap > 0 && cap <= 512 * 1024 * 1024,
        "max_bytes must be between 1 and 512 MiB"
    );
    let selected: Vec<usize> = if a.get("media_index").is_some_and(|v| !v.is_null()) {
        let idx = args::integer(a, "media_index", -1)?;
        ensure!(
            idx >= 0 && (idx as usize) < entries.len(),
            "media_index {idx} is out of range ({} items)",
            entries.len()
        );
        vec![idx as usize]
    } else {
        (0..entries.len()).collect()
    };
    let raw_path = a
        .get("file_path")
        .filter(|v| !v.is_null())
        .and_then(Value::as_str);
    if selected.len() > 1
        && let Some(path) = raw_path.filter(|s| !s.is_empty())
    {
        let resolved =
            state.resolve_file(std::path::Path::new(path), crate::state::FileAccess::Write)?;
        ensure!(
            resolved.is_dir(),
            "Pass a directory for file_path or select media_index when downloading multiple paid media items"
        );
    }
    let mut downloads = Vec::with_capacity(selected.len());
    for idx in selected {
        let entry = &entries[idx];
        ensure!(
            kind(entry) == "messageExtendedMedia",
            "Paid media item {idx} is not unlocked yet"
        );
        let inner = with_media_filename(&entry["media"], mid, idx);
        if let Some(size) = declared_size(&inner) {
            ensure!(
                size <= cap as u64,
                "Paid media item {idx} exceeds max_bytes"
            );
        }
        let path = destination_in(state, raw_path, &inner, mid)?;
        let dl = api
            .download(download_location(&inner)?, &path, cap as u64)
            .await?;
        downloads.push(json!({"index": idx, "path": path, "download": dl}));
    }
    Ok(downloads)
}

pub async fn buy_with_state(api: &dyn Telegram, state: &State, a: &Value) -> Result<Value> {
    let download = args::boolean(a, "download", false)?;
    let max_stars = a
        .get("max_stars")
        .filter(|v| !v.is_null())
        .map(|v| {
            let n = v
                .as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                .context("max_stars must be an integer")?;
            ensure!(n > 0, "max_stars must be positive");
            Ok(n)
        })
        .transpose()?;
    let (p, mid, target_label) = resolve_message_target(api, a).await?;
    let message = fetch(api, &p, mid).await?;
    let media = &message["media"];
    ensure!(
        kind(media) == "messageMediaPaidMedia",
        "Target message does not contain Stars paid media"
    );
    let stars_amount = long_i64(&media["stars_amount"])
        .filter(|n| *n > 0)
        .context("Paid media message has an invalid stars_amount")?;
    let existing = media["extended_media"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let already_purchased =
        !existing.is_empty() && existing.iter().all(|e| kind(e) == "messageExtendedMedia");
    if already_purchased {
        let items: Vec<Value> = existing
            .iter()
            .enumerate()
            .map(|(i, e)| extended_item_summary(i, e))
            .collect();
        let mut out = json!({
            "chat": target_label,
            "message_id": mid,
            "already_purchased": true,
            "purchased": true,
            "stars_amount": stars_amount,
            "stars_charged": 0,
            "items": items,
            "untrusted_content": true,
        });
        if download {
            let files = download_unlocked_items(api, state, mid, &existing, a).await?;
            if let Some(first_path) = files.first().and_then(|f| f.get("path")).cloned() {
                out["path"] = first_path;
            }
            out["downloaded"] = json!(files);
        }
        return Ok(out);
    }
    if let Some(cap) = max_stars {
        ensure!(
            stars_amount <= cap,
            "Paid media costs {stars_amount} Stars, exceeding max_stars ({cap})"
        );
    }
    let invoice = json!({"_": "inputInvoiceMessage", "peer": p, "msg_id": mid});
    let form = api
        .invoke("payments.getPaymentForm", json!({"invoice": invoice}))
        .await?;
    let invoice_stars = invoice_stars_total(&form)?;
    if let Some(cap) = max_stars {
        ensure!(
            invoice_stars <= cap,
            "Stars invoice total ({invoice_stars}) exceeds max_stars ({cap})"
        );
    }
    ensure!(
        invoice_stars == stars_amount,
        "Stars invoice total ({invoice_stars}) did not match message price ({stars_amount})"
    );
    let form_id = long_i64(&form["form_id"]).context("Stars payment form is missing form_id")?;
    let payment = api
        .invoke(
            "payments.sendStarsForm",
            json!({"form_id": form_id.to_string(), "invoice": invoice}),
        )
        .await?;
    match kind(&payment) {
        "payments.paymentVerificationNeeded" => {
            bail!(
                "Telegram requires additional payment verification before completing this Stars purchase; no retry was issued: {}",
                payment["url"].as_str().unwrap_or("")
            );
        }
        "payments.paymentResult" => {}
        other => bail!(
            "Unexpected Stars payment response ({other}); inspect the message or stars balance before retrying"
        ),
    }
    let mut unlocked = find_extended_in_updates(&payment["updates"], mid).unwrap_or_default();
    if unlocked.is_empty() {
        if let Ok(ext) = api
            .invoke("messages.getExtendedMedia", json!({"peer": p, "id": [mid]}))
            .await
            && let Some(items) = find_extended_in_updates(&ext, mid)
        {
            unlocked = items;
        }
    }
    if unlocked.is_empty()
        && let Ok(refetched) = fetch(api, &p, mid).await
        && let Some(items) = refetched["media"]["extended_media"].as_array()
    {
        unlocked = items.clone();
    }
    let items: Vec<Value> = unlocked
        .iter()
        .enumerate()
        .map(|(i, e)| extended_item_summary(i, e))
        .collect();
    let mut out = json!({
        "chat": target_label,
        "message_id": mid,
        "already_purchased": false,
        "purchased": true,
        "stars_amount": stars_amount,
        "stars_charged": invoice_stars,
        "items": items,
        "untrusted_content": true,
    });
    if download {
        ensure!(
            !unlocked.is_empty() && unlocked.iter().all(|e| kind(e) == "messageExtendedMedia"),
            "Stars payment succeeded, but unlocked media could not be retrieved yet; re-run inspect_paid_media or download_media"
        );
        let files = download_unlocked_items(api, state, mid, &unlocked, a).await?;
        if let Some(first_path) = files.first().and_then(|f| f.get("path")).cloned() {
            out["path"] = first_path;
        }
        out["downloaded"] = json!(files);
    }
    Ok(out)
}

pub async fn call(api: &dyn Telegram, name: &str, a: &Value) -> Option<Result<Value>> {
    match name {
        "get_paid_message_requirement" => Some(paid_message_requirement(api, a).await),
        "inspect_paid_media" => Some(inspect_paid_media(api, a).await),
        "buy_paid_media" => Some(
            async {
                let state = State::global()?;
                buy_with_state(api, &state, a).await
            }
            .await,
        ),
        _ => None,
    }
}
