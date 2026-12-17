//! Folder-based allowlists, explicit chat blocklists, and `AccessPolicy` construction.
use super::{AccessPolicy, SECRET_CHAT_PREFIX, key, marked_peer};
use crate::backend::Telegram;
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::collections::BTreeSet;

#[cfg(test)]
#[path = "../../../tests/unit/access_folders.rs"]
mod tests;

impl AccessPolicy {
    pub fn from_environment() -> Result<Self> {
        let allowed = std::env::var_os("TELEGRAM_ALLOWED_CHAT_IDS");
        let allowed = allowed
            .as_ref()
            .map(|s| {
                s.to_str()
                    .context("Invalid TELEGRAM_ALLOWED_CHAT_IDS encoding")
            })
            .transpose()?;
        let allowed_folders = std::env::var_os("TELEGRAM_ALLOWED_FOLDERS");
        let allowed_folders = allowed_folders
            .as_ref()
            .map(|s| {
                s.to_str()
                    .context("Invalid TELEGRAM_ALLOWED_FOLDERS encoding")
            })
            .transpose()?;
        let blocked = std::env::var_os("TELEGRAM_BLOCKED_CHAT_IDS");
        let blocked = blocked
            .as_ref()
            .map(|s| {
                s.to_str()
                    .context("Invalid TELEGRAM_BLOCKED_CHAT_IDS encoding")
            })
            .transpose()?;
        let receipts = std::env::var_os("TELEGRAM_READ_STATUS_CHAT_IDS");
        Self::from_parts(
            allowed,
            allowed_folders,
            blocked,
            receipts.as_ref().map(|s| s.to_str().unwrap_or_default()),
        )
    }

    pub fn from_parts(
        allowed: Option<&str>,
        allowed_folders: Option<&str>,
        blocked_chats: Option<&str>,
        read_status: Option<&str>,
    ) -> Result<Self> {
        let mut policy = Self::parse(allowed)?;
        policy.blocked = parse_blocked(blocked_chats)?;
        policy.allowed_folders = parse_folders(allowed_folders);
        policy.has_allowlist = !policy.chats.is_empty()
            || !policy.secret_chats.is_empty()
            || !policy.allowed_folders.is_empty()
            || policy.enabled;
        policy.enabled =
            policy.enabled || !policy.blocked.is_empty() || !policy.allowed_folders.is_empty();
        Ok(policy.with_read_status(read_status))
    }

    pub(super) fn with_read_status(mut self, raw: Option<&str>) -> Self {
        // Invalid lists disable receipts as a group, never unrelated reads.
        self.read_status = raw.map(|raw| {
            raw.split(',')
                .map(|token| {
                    let token = token.trim();
                    let digits = token.strip_prefix('-').unwrap_or(token);
                    if digits.len() > 19 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    token.parse::<i64>().ok().filter(|id| *id != 0)
                })
                .collect::<Option<BTreeSet<_>>>()
                .unwrap_or_default()
        });
        self
    }

    pub fn parse(raw: Option<&str>) -> Result<Self> {
        let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
            return Ok(Self::default());
        };
        let mut policy = Self {
            enabled: true,
            has_allowlist: true,
            ..Self::default()
        };
        for item in raw.split(',') {
            let item = item.trim();
            if item.is_empty() {
                bail!("Empty chat allowlist entry");
            }
            if let Some(id) = item.strip_prefix(SECRET_CHAT_PREFIX) {
                let id = id.parse::<i32>().ok().filter(|id| *id != 0).context(
                    "Secret-chat allowlist entries must use secret/<non-zero signed 32-bit wire ID>",
                )?;
                policy.secret_chats.insert(id);
                continue;
            }
            let (chat, topic) = if let Some((chat, topic)) = item.split_once(':') {
                ensure!(
                    !topic.starts_with('0') && topic.bytes().all(|c| c.is_ascii_digit()),
                    "Expected chat:topic with a positive decimal topic ID"
                );
                let topic = topic
                    .parse::<i32>()
                    .context("Topic ID must fit a positive 32-bit integer")?;
                (chat, Some(i64::from(topic)))
            } else {
                (item, None)
            };
            let chat = key(chat);
            if chat.is_empty() {
                bail!("Chat allowlist entry has no chat");
            }
            let entry = policy
                .chats
                .entry(chat)
                .or_insert_with(|| Some(BTreeSet::new()));
            match topic {
                None => *entry = None,
                Some(id) => {
                    if let Some(ids) = entry {
                        ids.insert(id);
                    }
                }
            }
        }
        Ok(policy)
    }
}

/// Parses comma-separated `TELEGRAM_BLOCKED_CHAT_IDS` tokens into canonical lowercase keys.
pub(super) fn parse_blocked(raw: Option<&str>) -> Result<BTreeSet<String>> {
    let mut blocked = BTreeSet::new();
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        return Ok(blocked);
    };
    for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if token.contains(':') {
            bail!("Blocked chat entry cannot contain a topic suffix");
        }
        let normalized = key(token);
        if normalized.is_empty() {
            bail!("Blocked chat entry cannot be empty");
        }
        blocked.insert(normalized);
    }
    Ok(blocked)
}

/// Parses comma-separated `TELEGRAM_ALLOWED_FOLDERS` names or positive numeric folder IDs.
pub(super) fn parse_folders(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Resolves current peer IDs across Telegram folders matching `allowed_folders`.
/// Always queries `messages.getDialogFilters` so membership changes apply without restart.
pub(super) async fn resolve_folder_peers(
    api: &dyn Telegram,
    allowed_folders: &[String],
) -> Result<BTreeSet<String>> {
    let mut allowed = BTreeSet::new();
    if allowed_folders.is_empty() {
        return Ok(allowed);
    }
    let result = api.invoke("messages.getDialogFilters", json!({})).await?;
    for filter in result["filters"].as_array().into_iter().flatten() {
        if !matches!(
            filter["_"].as_str(),
            Some("dialogFilter" | "dialogFilterChatlist")
        ) {
            continue;
        }
        let folder_id = filter["id"].as_i64().map(|id| id.to_string());
        let title = filter["title"]["text"]
            .as_str()
            .or_else(|| filter["title"].as_str())
            .map(|t| t.trim().to_ascii_lowercase());
        let matched = folder_id
            .as_deref()
            .is_some_and(|id| allowed_folders.iter().any(|f| f == id))
            || title
                .as_deref()
                .is_some_and(|t| allowed_folders.iter().any(|f| f == t));
        if !matched {
            continue;
        }
        let mut excluded = BTreeSet::new();
        for peer in filter["exclude_peers"].as_array().into_iter().flatten() {
            if let Some(id) = marked_peer(peer) {
                excluded.insert(id);
            }
        }
        for key_name in ["include_peers", "pinned_peers"] {
            for peer in filter[key_name].as_array().into_iter().flatten() {
                if let Some(id) = marked_peer(peer)
                    && !excluded.contains(&id)
                {
                    allowed.insert(id);
                }
            }
        }
    }
    Ok(allowed)
}

/// Checks if a literal or marked ID matches any entry in `blocked`, including bare group/channel IDs.
pub(super) fn matches_blocked(blocked: &BTreeSet<String>, candidate: &str) -> bool {
    if blocked.is_empty() {
        return false;
    }
    let norm = key(candidate);
    if blocked.contains(&norm) {
        return true;
    }
    if let Ok(id) = norm.parse::<i64>() {
        if id < 0 {
            let bare_chat = -id;
            if blocked.contains(&bare_chat.to_string()) {
                return true;
            }
            if let Some(bare_chan) = (-1_000_000_000_000i64).checked_sub(id)
                && bare_chan > 0
                && blocked.contains(&bare_chan.to_string())
            {
                return true;
            }
        } else if id > 0 {
            if blocked.contains(&(-id).to_string()) {
                return true;
            }
            if let Some(chan_id) = (-1_000_000_000_000i64).checked_sub(id)
                && blocked.contains(&chan_id.to_string())
            {
                return true;
            }
        }
    }
    false
}
