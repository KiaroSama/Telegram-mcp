use super::base::*;
use crate::backend::Telegram;
use crate::server::access::{AccessPolicy, row_identity};
use anyhow::bail;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;

pub const NAMES: &[&str] = &[
    "list_communities",
    "list_my_communities",
    "get_community_chats",
    "create_community",
    "rename_community",
    "set_community_photo",
    "delete_community_photo",
    "set_community_who_can_add",
    "delete_community",
    "add_chat_to_community",
    "remove_chat_from_community",
    "get_community_link_requests",
    "approve_community_link_request",
    "reject_community_link_request",
    "ban_community_member",
    "unban_community_member",
];

pub(super) async fn resolve(api: &dyn Telegram, value: &Value) -> Result<(Value, Value)> {
    let raw = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("-100").unwrap_or(trimmed);
    let id: i64 = bare
        .parse()
        .context("Not a community id; list_my_communities shows joined communities")?;
    ensure!(id > 0, "Community id must be positive");
    let joined = joined(api).await?;
    let community = array(&joined, "chats")?
        .iter()
        .find(|c| kind(c) == "community" && int_value(&c["id"], "community id").ok() == Some(id))
        .context("This community is not among the account's communities; no change was sent")?;
    Ok((community.clone(), input_channel(community)?))
}

async fn joined(api: &dyn Telegram) -> Result<Value> {
    api.invoke("communities.getJoinedCommunities", json!({}))
        .await
}

fn input_channel(community: &Value) -> Result<Value> {
    Ok(
        json!({"_":"inputChannel","channel_id":community["id"],"access_hash":req(community,"access_hash")?}),
    )
}

pub(crate) fn public_username(entity: &Value) -> Option<&str> {
    entity["username"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            entity["usernames"]
                .as_array()?
                .iter()
                .filter(|entry| entry["active"] == true)
                .find_map(|entry| entry["username"].as_str().filter(|s| !s.is_empty()))
        })
}

fn permitted_community_id(entity: &Value, policy: &AccessPolicy) -> Result<Option<String>> {
    let marked = row_identity(entity).context("Invalid community ID")?;
    let bare = int_value(&entity["id"], "community id")?;
    let id = format!("-100{bare:010}");
    Ok((policy.allows_event(&marked) || policy.allows_event(&id)).then_some(id))
}

fn summary(entity: &Value, id: &str) -> Value {
    let creator = entity["creator"] == true;
    let admin = creator || entity["admin_rights"].is_object();
    let photo = kind(&entity["photo"]);
    let mut row = json!({
        "id":id,"title":crate::sanitize::sanitize_name(entity["title"].as_str(),256),
        "creator":creator,"admin":admin,"participants_count":entity["participants_count"],
        "role":if creator { "creator" } else if admin { "admin" } else { "member" },
        "has_photo":!matches!(photo, "" | "chatPhotoEmpty"),
    });
    if let Some(username) = public_username(entity) {
        row["username"] = json!(username);
    }
    if kind(entity) == "community" {
        row["created"] = json!(
            int_value(&entity["date"], "date")
                .ok()
                .and_then(crate::time::format_utc_z_secs)
        );
        row["collapsed_in_dialogs"] = json!(entity["collapsed_in_dialogs"] == true);
    }
    row
}

// Title matching is read-only. Mutations still require an explicit community ID.
fn select_community<'a>(chats: &'a [Value], selector: &str) -> Result<&'a Value> {
    let numeric = selector.parse::<i64>().ok();
    let title = selector.to_lowercase();
    let mut matches = chats.iter().filter(|c| {
        if kind(c) != "community" {
            return false;
        }
        if let Some(number) = numeric {
            let Ok(id) = int_value(&c["id"], "community id") else {
                return false;
            };
            return number == id
                || row_identity(c).as_deref() == Some(selector)
                || selector
                    .strip_prefix("-100")
                    .and_then(|s| s.parse::<i64>().ok())
                    == Some(id);
        }
        c["title"]
            .as_str()
            .is_some_and(|s| s.to_lowercase().contains(&title))
    });
    let target = matches
        .next()
        .context("Community not found among joined communities")?;
    ensure!(
        matches.next().is_none(),
        "More than one community matches; specify its ID"
    );
    Ok(target)
}

pub async fn community_read_with_policy(
    api: &dyn Telegram,
    name: &str,
    args: &Value,
    policy: &AccessPolicy,
) -> Result<Value> {
    let mut skipped = 0;
    if name == "list_communities" {
        let joined = joined(api).await?;
        let mut rows = Vec::new();
        for community in array(&joined, "chats")?
            .iter()
            .filter(|c| kind(c) == "community")
        {
            if let Some(id) = permitted_community_id(community, policy)? {
                rows.push(summary(community, &id));
            } else {
                skipped += 1;
            }
        }
        return Ok(
            json!({"count":rows.len(),"privacy_skipped":skipped,"communities":rows,"untrusted_content":true}),
        );
    }
    ensure!(name == "get_community_chats", "Unknown community read");
    let input = req(args, "community")?;
    ensure!(
        input.is_i64() || input.is_string(),
        "Expected a community ID or title"
    );
    let raw = input
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string());
    let selector = raw.trim();
    ensure!(!selector.is_empty(), "Expected a community ID or title");
    let participants = boolean(args, "include_participant_chats", false)?;
    let joined = joined(api).await?;
    let target = select_community(array(&joined, "chats")?, selector)?;
    let id = permitted_community_id(target, policy)?
        .context("Community access is restricted by privacy policy")?;
    let channel = input_channel(target)?;
    if !participants {
        return api
            .invoke("channels.getFullChannel", json!({"channel":channel}))
            .await;
    }
    let participant = api
        .invoke(
            "communities.getParticipantJoinedChats",
            json!({
                "community":channel,"participant":{"_":"inputPeerSelf"}
            }),
        )
        .await?;
    let ids = |field: &str| {
        participant[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| int_value(id, "chat id").ok())
            .collect::<std::collections::HashSet<_>>()
    };
    let creators = ids("creator_chat_ids");
    let members = ids("joined_chat_ids");
    let umbrella = int_value(&target["id"], "community id")?;
    let mut chats = Vec::new();
    for chat in array(&participant, "chats")? {
        if !matches!(kind(chat), "channel" | "chat") {
            continue;
        }
        let bare = int_value(&chat["id"], "chat id")?;
        if bare == umbrella {
            continue;
        }
        let marked = row_identity(chat).context("Invalid member chat ID")?;
        if !policy.allows_event(&marked) {
            skipped += 1;
            continue;
        }
        let mut row = summary(chat, &marked);
        row["raw_id"] = chat["id"].clone();
        row["type"] = json!(if chat["broadcast"] == true && chat["megagroup"] != true {
            "channel"
        } else {
            "group"
        });
        row["role_in_community"] = json!(if creators.contains(&bare) {
            "creator"
        } else if members.contains(&bare) {
            "member"
        } else {
            "unknown"
        });
        row["linked_community_id"] = chat["linked_community_id"].clone();
        chats.push(row);
    }
    let mut result = summary(target, &id);
    result["chats"] = Value::Array(chats);
    result["privacy_skipped"] = json!(skipped);
    result["untrusted_content"] = json!(true);
    Ok(result)
}

pub async fn run(api: &dyn Telegram, name: &str, a: &Value) -> Result<Value> {
    if matches!(name, "list_communities" | "get_community_chats") {
        return community_read_with_policy(api, name, a, &AccessPolicy::from_environment()?).await;
    }
    if name == "list_my_communities" {
        return joined(api).await;
    }
    if name == "create_community" {
        let title = text(a, "title")?.trim();
        ensure!(!title.is_empty(), "title must not be empty");
        let p = peer(api, a, "first_chat").await?;
        let mut request = json!({"title":title,"peer":p,"hidden":boolean(a,"hidden",false)?});
        copy_present(a, &mut request, &["about"]);
        return api.invoke("communities.create", request).await;
    }
    if name == "add_chat_to_community" {
        ensure!(
            ["visible", "hidden"].contains(&text(a, "visibility")?),
            "visibility must be visible or hidden; this choice is permanent"
        );
    }
    if name == "set_community_who_can_add" {
        ensure!(
            ["admins", "all", "only admins", "all members"].contains(&text(a, "who")?),
            "who must be admins or all"
        );
    }
    if name == "approve_community_link_request" || name == "reject_community_link_request" {
        let one = a.get("chat").is_some_and(|v| !v.is_null());
        let all = boolean(a, "all", false)?;
        ensure!(
            one != all,
            "Name exactly one target: a chat, or all=true for every pending request"
        );
    }
    let (info, c) = resolve(api, req(a, "community")?).await?;
    match name {
        "rename_community" => {
            let title = text(a, "title")?.trim();
            ensure!(!title.is_empty(), "title must not be empty");
            api.invoke("channels.editTitle", json!({"channel":c,"title":title}))
                .await
        }
        "set_community_photo" | "delete_community_photo" => {
            let photo = if name == "delete_community_photo" {
                json!({"_":"inputChatPhotoEmpty"})
            } else {
                json!({"_":"inputChatUploadedPhoto","file":api.upload(Path::new(text(a,"file_path")?)).await?})
            };
            api.invoke("channels.editPhoto", json!({"channel":c,"photo":photo}))
                .await
        }
        "set_community_who_can_add" => {
            let who = text(a, "who")?;
            let mut rights = info
                .get("default_banned_rights")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({"_":"chatBannedRights","until_date":0}));
            rights["manage_linked_peers"] = json!(who == "admins" || who == "only admins");
            api.invoke("messages.editChatDefaultBannedRights",json!({"peer":{"_":"inputPeerChannel","channel_id":c["channel_id"],"access_hash":c["access_hash"]},"banned_rights":rights})).await
        }
        "delete_community" => {
            api.invoke("channels.deleteChannel", json!({"channel":c}))
                .await
        }
        "add_chat_to_community" | "remove_chat_from_community" => {
            let p = peer(api, a, "chat").await?;
            let mut request = json!({"community":c,"peer":p});
            request[if name == "remove_chat_from_community" {
                "deleted"
            } else {
                text(a, "visibility")?
            }] = true.into();
            api.invoke("communities.togglePeerLink", request).await
        }
        "get_community_link_requests" => {
            api.invoke(
                "communities.getPeerLinkRequests",
                json!({"community":c,"offset":"","limit":limit(a,"limit",50,100)?}),
            )
            .await
        }
        "approve_community_link_request" | "reject_community_link_request" => {
            let reject = name == "reject_community_link_request";
            if boolean(a, "all", false)? {
                api.invoke(
                    "communities.toggleAllPeerLinkRequestApproval",
                    json!({"community":c,"reject":reject}),
                )
                .await
            } else {
                let p = peer(api, a, "chat").await?;
                api.invoke(
                    "communities.togglePeerLinkRequestApproval",
                    json!({"community":c,"peer":p,"reject":reject}),
                )
                .await
            }
        }
        "unban_community_member" => {
            let p = peer(api, a, "user").await?;
            user(&p)?;
            api.invoke(
                "communities.toggleParticipantBanned",
                json!({"community":c,"participant":p,"unban":true}),
            )
            .await
        }
        "ban_community_member" => {
            let p = peer(api, a, "user").await?;
            user(&p)?;
            let also = boolean(a, "also_from_chats", false)?;
            let joined = if also {
                api.invoke(
                    "communities.getParticipantJoinedChats",
                    json!({"community":c,"participant":p}),
                )
                .await?
            } else {
                json!({})
            };
            let banned = api
                .invoke(
                    "communities.toggleParticipantBanned",
                    json!({"community":c,"participant":p}),
                )
                .await?;
            let ids = joined
                .get("joined_chat_ids")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut removals = Vec::new();
            for chat in joined
                .get("chats")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|chat| ids.contains(&chat["id"]))
            {
                let request = (|| -> Result<(&str, Value)> {
                    match kind(chat) {
                        "channel" => Ok((
                            "channels.editBanned",
                            json!({"channel":{"_":"inputChannel","channel_id":req(chat,"id")?,"access_hash":req(chat,"access_hash")?},"participant":p,"banned_rights":{"_":"chatBannedRights","until_date":0,"view_messages":true}}),
                        )),
                        "chat" => Ok((
                            "messages.deleteChatUser",
                            json!({"chat_id":req(chat,"id")?,"user_id":user(&p)?}),
                        )),
                        _ => bail!("Unknown joined chat type"),
                    }
                })();
                let (removed, reason) = match request {
                    Err(_) => (
                        json!(false),
                        Some(
                            "Chat metadata is incomplete or unsupported; no removal was attempted",
                        ),
                    ),
                    Ok((method, params)) => match api.invoke(method, params).await {
                        Ok(_) => (json!(true), None),
                        Err(error)
                            if error
                                .chain()
                                .any(|cause| cause.to_string().starts_with("Telegram RPC ")) =>
                        {
                            (json!(false), Some("Telegram rejected this chat removal"))
                        }
                        Err(_) => (
                            Value::Null,
                            Some("Chat removal outcome is unknown; it was not retried"),
                        ),
                    },
                };
                removals.push(json!({"chat_id":chat["id"],"removed":removed,"reason":reason}));
            }
            Ok(
                json!({"banned":if banned==true {json!(true)} else {Value::Null},"ban_changed":banned,"reason":if banned==true {None} else {Some("Telegram did not confirm a ban change; current ban status is unverified")},"removed_from_chats":removals,"also_from_chats":also}),
            )
        }
        _ => unreachable!(),
    }
}
