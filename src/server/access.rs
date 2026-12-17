//! Chat and forum-topic restrictions ported from the latest upstream policy.
mod filter;
mod folders;

pub(crate) use super::recipient::peer_selector;
use super::recipient::{
    SECRET_CHAT_PREFIX, secret_chat_fields, secret_cloud_field, wire_secret_chat_id,
};
use crate::backend::Telegram;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
#[path = "../../tests/unit/access.rs"]
mod tests;

#[derive(Default, Clone)]
pub struct AccessPolicy {
    pub(super) enabled: bool,
    pub(super) has_allowlist: bool,
    pub(super) chats: BTreeMap<String, Option<BTreeSet<i64>>>,
    pub(super) blocked: BTreeSet<String>,
    pub(super) allowed_folders: Vec<String>,
    pub(super) secret_chats: BTreeSet<i32>,
    pub(super) read_status: Option<BTreeSet<i64>>,
    id_read_peer: Option<String>,
    id_read_general_verified: bool,
}
fn key(text: &str) -> String {
    text.trim().trim_start_matches('@').to_ascii_lowercase()
}
pub fn marked_peer(peer: &Value) -> Option<String> {
    let integer = |k: &str| {
        peer[k]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| peer[k].as_i64())
            .filter(|id| *id > 0)
    };
    match peer["_"].as_str()? {
        "inputPeerUser" | "peerUser" => Some(integer("user_id")?.to_string()),
        "inputPeerChat" | "peerChat" => Some((-integer("chat_id")?).to_string()),
        "inputPeerChannel" | "peerChannel" => (-1_000_000_000_000i64)
            .checked_sub(integer("channel_id")?)
            .map(|id| id.to_string()),
        _ => None,
    }
}
pub(crate) fn row_identity(row: &Value) -> Option<String> {
    let id = || {
        row["id"]
            .as_i64()
            .or_else(|| row["id"].as_str().and_then(|id| id.parse().ok()))
            .filter(|id| *id > 0)
    };
    match row["_"].as_str().unwrap_or_default() {
        "user" | "userEmpty" => Some(id()?.to_string()),
        "chat" | "chatForbidden" | "chatEmpty" => Some((-id()?).to_string()),
        "channel" | "channelForbidden" | "community" | "communityForbidden" => {
            (-1_000_000_000_000i64)
                .checked_sub(id()?)
                .map(|id| id.to_string())
        }
        "dialog" => marked_peer(&row["peer"]),
        "message" | "messageService" => marked_peer(&row["peer_id"]),
        _ => None,
    }
}
async fn verify_forum(api: &dyn Telegram, peer: &Value, marked: Option<&str>) -> Result<()> {
    let channel = crate::tools::messaging::helpers::channel(peer)
        .context("Topic-scoped access requires a Telegram forum")?;
    let details = api
        .invoke("channels.getChannels", json!({"id":[channel]}))
        .await?;
    ensure!(
        details["chats"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| {
                row["_"] == "channel"
                    && row["forum"] == true
                    && row_identity(row).as_deref() == marked
            }),
        "Topic-scoped access requires a Telegram forum"
    );
    Ok(())
}

impl AccessPolicy {
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn allows_listed_id(&self, candidate: &str) -> bool {
        if !self.enabled {
            return true;
        }
        if folders::matches_blocked(&self.blocked, candidate) {
            return false;
        }
        !self.has_allowlist || self.chats.contains_key(&key(candidate))
    }
    pub fn allows_event(&self, chat: &str) -> bool {
        if !self.enabled {
            return true;
        }
        if folders::matches_blocked(&self.blocked, chat) {
            return false;
        }
        !self.has_allowlist || self.chats.get(&key(chat)).is_some_and(Option::is_none)
    }
    pub fn allows_event_peer(&self, chat: &str, username: Option<&str>) -> bool {
        if !self.enabled {
            return true;
        }
        if folders::matches_blocked(&self.blocked, chat)
            || username.is_some_and(|u| folders::matches_blocked(&self.blocked, u))
        {
            return false;
        }
        !self.has_allowlist
            || self.chats.get(&key(chat)).is_some_and(Option::is_none)
            || username
                .is_some_and(|username| self.chats.get(&key(username)).is_some_and(Option::is_none))
    }
    pub fn allows_message_event(
        &self,
        chat: &str,
        username: Option<&str>,
        topic: Option<i64>,
    ) -> bool {
        if !self.enabled {
            return true;
        }
        if folders::matches_blocked(&self.blocked, chat)
            || username.is_some_and(|u| folders::matches_blocked(&self.blocked, u))
        {
            return false;
        }
        if !self.has_allowlist {
            return true;
        }
        [Some(chat), username].into_iter().flatten().any(|name| {
            self.chats.get(&key(name)).is_some_and(|scope| {
                scope
                    .as_ref()
                    .is_none_or(|topics| topic.is_some_and(|id| topics.contains(&id)))
            })
        })
    }
    pub async fn check(&self, name: &str, args: &Value, api: &dyn Telegram) -> Result<()> {
        self.scoped(name, args, api).await.map(|_| ())
    }
    /// Numeric aliases exist only in this operation's clone, and only after a
    /// trusted resolver proved an originally permitted target. Response fields
    /// and bindings from another account/request cannot widen this scope.
    pub async fn scoped(&self, name: &str, args: &Value, api: &dyn Telegram) -> Result<Self> {
        let receipt_field = match name {
            "mark_as_read" | "mark_topic_as_read" | "mark_poll_votes_read" => Some("chat_id"),
            "mark_chat_unread" => Some("chat"),
            _ => None,
        };
        let receipt = self.read_status.as_ref().zip(receipt_field);
        if let Some((allowed, field)) = receipt {
            ensure!(
                !allowed.is_empty(),
                "TELEGRAM_READ_STATUS_CHAT_IDS must contain marked numeric chat IDs"
            );
            crate::args::required(args, field)?;
        }
        if !self.enabled && receipt.is_none() {
            return Ok(self.clone());
        }
        // These handlers authorize each resolved checkpoint or joined community.
        if matches!(
            name,
            "get_messages_after_batch"
                | "get_community_chats"
                | "list_communities"
                | "list_my_communities"
        ) {
            return Ok(self.clone());
        }
        if name == "report_spam" {
            crate::args::required(args, "chat_id")?;
        }
        if name == "get_drafts" && args["chat_id"].is_null() {
            bail!("Provide chat_id when reading drafts while a chat allowlist is active");
        }
        if crate::tools::secret::TOOL_NAMES.contains(&name) {
            return self.scoped_secret(name, args, api).await;
        }
        let mut scoped = self.clone();
        if !self.allowed_folders.is_empty() {
            for peer_id in folders::resolve_folder_peers(api, &self.allowed_folders).await? {
                scoped.bind(Some(peer_id), &None);
            }
            scoped.has_allowlist = true;
        }
        if !self.blocked.is_empty() {
            for entry in &self.blocked {
                if entry.parse::<i64>().is_ok() {
                    continue;
                }
                if let Ok(peer) = api.resolve_peer(&json!(format!("@{entry}"))).await
                    && let Some(id) = marked_peer(&peer).or_else(|| api.pinned_identity(&peer))
                {
                    scoped.blocked.insert(id);
                }
            }
        }
        let whole_chat_lookup = matches!(
            name,
            "get_common_chats" | "get_contact_chats" | "list_peer_gifts"
        );
        if whole_chat_lookup {
            for (alias, entry) in &self.chats {
                if entry.is_none()
                    && alias.parse::<i64>().is_err()
                    && let Ok(peer) = api.resolve_peer(&json!(format!("@{alias}"))).await
                {
                    scoped.bind(marked_peer(&peer), entry);
                }
            }
        }
        if name == "add_contact" && args.get("username").is_none_or(|value| value.is_null()) {
            bail!(
                "Phone-only contact import cannot prove a permitted identity while a chat allowlist is active"
            );
        }
        let has_primary = [
            "chat",
            "chat_id",
            "from_chat_id",
            "to_chat_id",
            "channel",
            "channel_id",
            "group_id",
            "community",
            "first_chat",
            "source_chat_id",
            "destination_chat_id",
        ]
        .iter()
        .any(|field| args.get(*field).is_some_and(|value| !value.is_null()));
        for field in [
            "chat",
            "chat_id",
            "from_chat_id",
            "to_chat_id",
            "channel",
            "channel_id",
            "group_id",
            "community",
            "first_chat",
            "source_chat_id",
            "destination_chat_id",
            "contact_id",
            "user_id",
            "user",
            "bot",
            "bot_username",
            "from_user",
            "peer_id",
        ] {
            if has_primary && matches!(field, "contact_id" | "user_id" | "user" | "from_user") {
                continue;
            }
            let Some(value) = args.get(field).filter(|v| !v.is_null()) else {
                continue;
            };
            let value = &peer_selector(value)?;
            let literal = value.as_str().map(key).unwrap_or_else(|| value.to_string());
            let resolved = api.resolve_peer(value).await?;
            let marked = marked_peer(&resolved).or_else(|| api.pinned_identity(&resolved));
            if let Some((allowed, target)) = receipt
                && field == target
            {
                ensure!(
                    marked
                        .as_deref()
                        .and_then(|s| s.parse::<i64>().ok())
                        .is_some_and(|id| allowed.contains(&id)
                            && literal.parse::<i64>().ok().is_none_or(|raw| raw == id)),
                    "Read status is restricted by TELEGRAM_READ_STATUS_CHAT_IDS"
                );
            }
            if !self.enabled {
                continue;
            }
            let lookup_policy = if whole_chat_lookup || !scoped.allowed_folders.is_empty() {
                &scoped
            } else {
                self
            };
            let entry = lookup_policy
                .resolved_scope(value, &literal, marked.as_deref(), api)
                .await
                .context("Chat is outside TELEGRAM_ALLOWED_CHAT_IDS")?;
            let whole_peer_required = whole_chat_lookup
                || (matches!(
                    name,
                    "forward_message" | "forward_messages" | "copy_message"
                ) && field != "to_chat_id");
            ensure!(
                !whole_peer_required || entry.is_none(),
                "This operation requires whole-chat access"
            );
            let id_read = name == "get_messages" && args.get("message_ids").is_some();
            if id_read {
                scoped.id_read_peer = marked.clone();
            }
            if let Some(topics) = &entry {
                if name == "get_drafts" {
                    crate::args::required(args, "topic_id")?;
                }
                let topic = args
                    .get("topic_id")
                    .or_else(|| args.get("top_msg_id"))
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    });
                if id_read && topic.is_none() {
                    verify_forum(api, &resolved, marked.as_deref()).await?;
                    scoped.id_read_general_verified = true;
                    scoped.bind(marked, &entry);
                    continue;
                }
                let topic = topic.filter(|id| (1..=i64::from(i32::MAX)).contains(id) && topics.contains(id))
                    .context("This chat is restricted to specific forum topics; an allowed topic_id is required")?;
                if matches!(
                    name,
                    "get_messages_after" | "get_drafts" | "transcribe_voice" | "mark_as_read"
                ) || (topic != 1
                    && matches!(
                        name,
                        "get_history" | "get_messages" | "list_messages" | "search_messages"
                    ))
                {
                    verify_forum(api, &resolved, marked.as_deref()).await?;
                }
                let scoped_send = matches!(
                    name,
                    "create_poll"
                        | "send_contact"
                        | "send_scheduled_message"
                        | "schedule_message"
                        | "forward_message"
                        | "forward_messages"
                        | "copy_message"
                );
                if scoped_send {
                    ensure!(
                        args.get("topic_id").is_some_and(|id| !id.is_null())
                            && resolved["_"] == "inputPeerChannel",
                        "A topic-scoped send requires a channel and an explicit topic_id"
                    );
                    if topic == 1 {
                        verify_forum(api, &resolved, marked.as_deref()).await?;
                    } else {
                        let details = api
                            .invoke(
                                "messages.getForumTopicsByID",
                                json!({"peer":resolved,"topics":[topic]}),
                            )
                            .await?;
                        ensure!(
                            details["topics"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|row| {
                                    row["_"] == "forumTopic"
                                        && row["id"].as_i64() == Some(topic)
                                        && marked_peer(&row["peer"]).as_deref() == marked.as_deref()
                                }),
                            "The destination topic could not be verified"
                        );
                    }
                }
                if id_read && topic == 1 {
                    // The ID reader validates General before invoking the message lookup.
                    scoped.id_read_general_verified = true;
                }
                if !matches!(
                    name,
                    "get_topic_messages"
                        | "get_drafts"
                        | "get_history"
                        | "get_messages"
                        | "list_messages"
                        | "search_messages"
                        | "send_message"
                        | "create_poll"
                        | "send_contact"
                        | "send_scheduled_message"
                        | "schedule_message"
                        | "forward_message"
                        | "forward_messages"
                        | "copy_message"
                        | "send_file"
                        | "send_photo"
                        | "send_video"
                        | "send_voice"
                        | "send_audio"
                        | "reply_to_message"
                        | "get_messages_after"
                        | "inspect_document"
                        | "transcribe_voice"
                        | "view_video"
                        | "mark_as_read"
                        | "mark_topic_as_read"
                ) {
                    bail!("This operation cannot enforce a topic restriction safely");
                }
                let reply_field = if name == "reply_to_message" {
                    Some("message_id")
                } else if name == "send_message"
                    && args
                        .get("reply_to_message_id")
                        .is_some_and(|id| !id.is_null())
                {
                    Some("reply_to_message_id")
                } else {
                    None
                };
                if let Some(field) = reply_field {
                    let message_id = crate::tools::messaging::helpers::id(args, field)?;
                    let message =
                        crate::tools::messaging::helpers::fetch(api, &resolved, message_id).await?;
                    crate::documents::check_message_topic(api, &resolved, &message, topic).await?;
                }
            }
            scoped.bind(marked, &entry);
        }
        if self.enabled
            && matches!(name, "inspect_paid_media" | "buy_paid_media")
            && let Some(link) = args
                .get("message_link")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        {
            let value = crate::tools::messaging::paid::message_link_peer(link)?;
            let literal = value.as_str().map(key).unwrap_or_else(|| value.to_string());
            let resolved = api.resolve_peer(&value).await?;
            let marked = marked_peer(&resolved).or_else(|| api.pinned_identity(&resolved));
            let entry = self
                .resolved_scope(&value, &literal, marked.as_deref(), api)
                .await
                .filter(Option::is_none)
                .context(
                    "Message link chat is outside whole-chat TELEGRAM_ALLOWED_CHAT_IDS scope",
                )?;
            scoped.bind(marked, &entry);
        }
        for field in ["chat_ids", "peers", "user_ids"] {
            if has_primary && field == "user_ids" {
                continue;
            }
            if let Some(values) = args.get(field).and_then(Value::as_array) {
                for value in values {
                    let value = &peer_selector(value)?;
                    let resolved = api.resolve_peer(value).await?;
                    let literal = value.as_str().map(key).unwrap_or_else(|| value.to_string());
                    let marked = marked_peer(&resolved).or_else(|| api.pinned_identity(&resolved));
                    let entry = self
                        .resolved_scope(value, &literal, marked.as_deref(), api)
                        .await
                        .filter(Option::is_none)
                        .context(
                            "A peer list contains a chat outside its permitted whole-chat scope",
                        )?;
                    scoped.bind(marked, &entry);
                }
            }
        }
        if matches!(
            name,
            "resolve_username"
                | "lookup_username"
                | "lookup_peer"
                | "get_full_user"
                | "add_contact"
        ) && let Some(value) = args
            .get("username")
            .or_else(|| args.get("query"))
            .filter(|value| !value.is_null())
        {
            let value = &peer_selector(value)?;
            let literal = value.as_str().map(key).unwrap_or_else(|| value.to_string());
            let resolved = api.resolve_peer(value).await?;
            let marked = marked_peer(&resolved).or_else(|| api.pinned_identity(&resolved));
            let entry = self
                .resolved_scope(value, &literal, marked.as_deref(), api)
                .await
                .context("Peer lookup is outside the configured chat scope")?;
            scoped.bind(marked, &entry);
        }
        if scoped.has_allowlist
            && (matches!(
                name,
                "search_global"
                    | "search_posts"
                    | "search_public_posts"
                    | "search_all_messages"
                    | "list_calls"
                    | "get_recent_actions"
                    | "export_recent_actions"
                    | "get_folder_snapshot"
                    | "list_folders"
                    | "get_folder"
                    | "update_folder"
                    | "get_contact_ids"
                    | "get_blocked_users"
                    | "import_contacts"
                    | "resolve_phone"
                    | "enable_incoming_feed"
                    | "incoming_feed_status"
                    | "get_stories_feed"
            ) || (name == "list_stories" && args.get("chat_id").is_none_or(Value::is_null)))
        {
            bail!("This account-wide operation is unavailable while a chat allowlist is active");
        }
        if name == "ban_community_member" && args["also_from_chats"] == true {
            bail!("Linked-chat community mutations cannot enforce the configured chat allowlist");
        }
        // Listing has no primary target. Resolve configured username scopes
        // using the backend, rather than trusting a username in arbitrary rows.
        if matches!(
            name,
            "list_contacts"
                | "export_contacts"
                | "search_contacts"
                | "list_chats"
                | "get_chats"
                | "search_chats"
                | "get_direct_chat_by_contact"
        ) {
            for (alias, entry) in &self.chats {
                if alias.parse::<i64>().is_ok() {
                    continue;
                }
                if let Ok(peer) = api.resolve_peer(&json!(format!("@{alias}"))).await {
                    scoped.bind(marked_peer(&peer), entry);
                }
            }
        }
        Ok(scoped)
    }
    async fn scoped_secret(&self, name: &str, args: &Value, api: &dyn Telegram) -> Result<Self> {
        let fields = secret_chat_fields(name);
        if fields.is_empty() && name != "create_secret_chat" {
            bail!(
                "This account-wide secret-chat operation is unavailable while a chat allowlist is active"
            );
        }
        let mut scoped = self.clone();
        if !self.allowed_folders.is_empty() {
            for peer_id in folders::resolve_folder_peers(api, &self.allowed_folders).await? {
                scoped.bind(Some(peer_id), &None);
            }
            scoped.has_allowlist = true;
        }
        if !self.blocked.is_empty() {
            for entry in &self.blocked {
                if entry.parse::<i64>().is_ok() {
                    continue;
                }
                if let Ok(peer) = api.resolve_peer(&json!(format!("@{entry}"))).await
                    && let Some(id) = marked_peer(&peer).or_else(|| api.pinned_identity(&peer))
                {
                    scoped.blocked.insert(id);
                }
            }
        }
        scoped.secret_chats.clear();
        for &field in fields {
            let id = args
                .get(field)
                .and_then(wire_secret_chat_id)
                .with_context(|| {
                    format!("A valid {field} is required while a chat allowlist is active")
                })?;
            ensure!(
                self.secret_chats.contains(&id),
                "Secret chat is outside TELEGRAM_ALLOWED_CHAT_IDS"
            );
            scoped.secret_chats.insert(id);
        }
        if let Some(field) = secret_cloud_field(name)
            && (name != "export_secret_chat" || !args[field].is_null())
        {
            let value = &peer_selector(crate::args::required(args, field)?)?;
            let resolved = api.resolve_peer(value).await?;
            if matches!(name, "create_secret_chat" | "export_secret_chat") {
                ensure!(
                    resolved["_"] == "inputPeerUser",
                    "{field} must resolve to a Telegram user"
                );
            }
            let literal = value.as_str().map(key).unwrap_or_else(|| value.to_string());
            let marked = marked_peer(&resolved).or_else(|| api.pinned_identity(&resolved));
            ensure!(
                self.resolved_scope(value, &literal, marked.as_deref(), api)
                    .await
                    .is_some_and(|scope| scope.is_none()),
                "Cloud peer is outside the permitted whole-chat scope in TELEGRAM_ALLOWED_CHAT_IDS"
            );
        }
        Ok(scoped)
    }
    async fn resolved_scope(
        &self,
        selector: &Value,
        literal: &str,
        marked: Option<&str>,
        api: &dyn Telegram,
    ) -> Option<Option<BTreeSet<i64>>> {
        let marked = marked?;
        if folders::matches_blocked(&self.blocked, marked)
            || folders::matches_blocked(&self.blocked, literal)
        {
            return None;
        }
        if !self.has_allowlist {
            return Some(None);
        }
        if let Ok(requested) = literal.parse::<i64>() {
            // Some callers supply a bare group ID. Only the resolved marked ID
            // can grant access, and it must refer to the same numeric peer.
            let id = marked.parse::<i64>().ok()?;
            let bare_match = requested > 0
                && (id == -requested || id.checked_add(1_000_000_000_000) == Some(-requested));
            if requested != id && !bare_match {
                return None;
            }
            return self.chats.get(marked).cloned();
        }
        let peer_scope = self.chats.get(marked).cloned();
        if peer_scope == Some(None) {
            return peer_scope;
        }
        if let Some(text) = selector.as_str() {
            let explicit_username = text.trim().starts_with('@');
            let self_selector = matches!(literal, "me" | "self" | "saved" | "saved messages");
            if explicit_username || self_selector {
                return self.scope_for(literal, Some(marked));
            }
            // A bare title or local alias is not proof of ownership of the same username.
            if self.chats.contains_key(literal)
                && let Ok(peer) = api.resolve_peer(&json!(format!("@{literal}"))).await
                && marked_peer(&peer).as_deref() == Some(marked)
            {
                return self.scope_for(literal, Some(marked));
            }
        }
        peer_scope
    }

    fn scope_for(&self, literal: &str, marked: Option<&str>) -> Option<Option<BTreeSet<i64>>> {
        match (
            self.chats.get(literal),
            marked.and_then(|id| self.chats.get(id)),
        ) {
            (None, None) => None,
            (Some(None), _) | (_, Some(None)) => Some(None),
            (Some(Some(left)), Some(Some(right))) => {
                Some(Some(left.union(right).copied().collect()))
            }
            (Some(scope), None) | (None, Some(scope)) => Some(scope.clone()),
        }
    }
    fn bind(&mut self, id: Option<String>, scope: &Option<BTreeSet<i64>>) {
        let Some(id) = id else {
            return;
        };
        match self.chats.entry(id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(scope.clone());
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                match (entry.get_mut(), scope) {
                    (current, None) => *current = None,
                    (Some(current), Some(extra)) => current.extend(extra),
                    (None, Some(_)) => {}
                }
            }
        }
    }
}
