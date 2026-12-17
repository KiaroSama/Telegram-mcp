use super::*;

impl AccessPolicy {
    pub fn filter(&self, value: &mut Value) -> Result<()> {
        self.filter_scoped(value, false);
        Ok(())
    }
    fn filter_scoped(&self, value: &mut Value, secret: bool) {
        if self.enabled {
            self.filter_value(value, 0, secret);
            if let Some(object) = value.as_object_mut() {
                object.insert("access_filtered".into(), json!(true));
            }
        }
    }
    pub fn filter_for(&self, name: &str, value: &mut Value) -> Result<()> {
        // These handlers check private peer metadata before projection. A second
        // pass would discard username-scoped events or failed batch checkpoints.
        if matches!(
            name,
            "wait_for_events"
                | "wait_for_new_message"
                | "wait_for_settled_message"
                | "get_messages_after_batch"
                | "list_communities"
        ) || (name == "get_community_chats" && value.get("privacy_skipped").is_some())
        {
            if self.enabled {
                value["access_filtered"] = json!(true);
            }
            return Ok(());
        }
        if self.enabled
            && name == "get_messages"
            && let Some(target) = &self.id_read_peer
        {
            if let Some(rows) = value["messages"].as_array_mut() {
                let mut removed = Vec::new();
                rows.retain(|row| {
                    let allowed = marked_peer(&row["peer_id"]).as_ref() == Some(target)
                        && self.chats.get(target).is_some_and(|scope| {
                            scope.as_ref().is_none_or(|topics| {
                                row["peer_id"]["_"] == "peerChannel"
                                    && crate::tools::local::upstream_events::message_topic_id(
                                        row, true,
                                    )
                                    .is_some_and(|topic| {
                                        (topic != 1 || self.id_read_general_verified)
                                            && topics.contains(&topic)
                                    })
                            })
                        });
                    if !allowed && let Ok(id) = crate::tools::messaging::helpers::id(row, "id") {
                        removed.push(json!(id));
                    }
                    allowed
                });
                value["returned"] = json!(rows.len());
                if !removed.is_empty() {
                    if let Some(missing) = value["missing_ids"].as_array_mut() {
                        missing.extend(removed);
                    } else {
                        value["missing_ids"] = Value::Array(removed);
                    }
                }
            }
            value["access_filtered"] = json!(true);
            return Ok(());
        }
        if self.enabled
            && matches!(
                name,
                "get_history"
                    | "get_messages"
                    | "list_messages"
                    | "search_messages"
                    | "get_message_context"
            )
            && let Some(rows) = value.get_mut("messages").and_then(Value::as_array_mut)
        {
            // Linked discussion rows can belong to a different, restricted peer.
            rows.retain(|row| {
                marked_peer(&row["peer_id"]).is_some_and(|id| {
                    let topic = crate::tools::local::upstream_events::message_topic_id(
                        row,
                        row["peer_id"]["_"] == "peerChannel",
                    );
                    self.allows_message_event(&id, None, topic)
                })
            });
            let count = rows.len();
            if value.get("returned").is_some() {
                value["returned"] = json!(count);
            }
        }
        if self.enabled && matches!(name, "get_common_chats" | "get_contact_chats") {
            let field = if name == "get_common_chats" {
                "chats"
            } else {
                "results"
            };
            let summary = value["format"] == "summary";
            if let Some(rows) = value[field].as_array_mut() {
                rows.retain(|row| {
                    let id = if summary || field == "results" {
                        row["chat_id"]
                            .as_i64()
                            .or_else(|| row["chat_id"].as_str()?.parse().ok())
                            .map(|id| id.to_string())
                    } else if matches!(
                        row["_"].as_str(),
                        Some(
                            "chat"
                                | "chatEmpty"
                                | "chatForbidden"
                                | "channel"
                                | "channelForbidden"
                                | "community"
                                | "communityForbidden"
                        )
                    ) {
                        row_identity(row)
                    } else {
                        None
                    };
                    id.is_some_and(|id| self.allows_event(&id))
                });
                let count = rows.len();
                if summary {
                    value["returned"] = json!(count);
                    value["total"] = Value::Null;
                } else if field == "chats" && value.get("count").is_some() {
                    value["count"] = json!(count);
                }
            }
            value["access_filtered"] = json!(true);
            return Ok(());
        }
        if self.enabled
            && matches!(
                name,
                "list_contacts"
                    | "export_contacts"
                    | "search_contacts"
                    | "list_chats"
                    | "get_chats"
                    | "search_chats"
                    | "get_direct_chat_by_contact"
            )
        {
            let rows = if value.is_array() {
                value.as_array_mut()
            } else {
                value.get_mut("results").and_then(Value::as_array_mut)
            };
            if let Some(rows) = rows {
                rows.retain(|row| {
                    let id = row_identity(row).unwrap_or_else(|| {
                        row["id"]
                            .as_str()
                            .map(key)
                            .unwrap_or_else(|| row["id"].to_string())
                    });
                    self.allows_listed_id(&id)
                });
            }
        }
        self.filter_scoped(value, crate::tools::secret::TOOL_NAMES.contains(&name));
        Ok(())
    }
    fn filter_value(&self, value: &mut Value, depth: usize, secret: bool) {
        if depth > 64 {
            *value = Value::Null;
            return;
        }
        match value {
            Value::Array(values) => {
                values.retain(|value| {
                    if secret {
                        return ["chat_id", "secret_chat_id"]
                            .iter()
                            .filter_map(|field| value.get(field))
                            .all(|id| {
                                wire_secret_chat_id(id)
                                    .is_some_and(|id| self.secret_chats.contains(&id))
                            });
                    }
                    if let Some(peer) = value.get("peer_id").or_else(|| value.get("peer"))
                        && let Some(id) = marked_peer(peer)
                    {
                        return self.allows_listed_id(&id);
                    }
                    if let Some(id) = value.get("chat_id").filter(|id| !id.is_null()) {
                        return self.allows_listed_id(
                            &id.as_str().map(key).unwrap_or_else(|| id.to_string()),
                        );
                    }
                    true
                });
                for value in values {
                    self.filter_value(value, depth + 1, secret);
                }
            }
            Value::Object(object) => {
                for (name, values) in object.iter_mut() {
                    if !secret
                        && matches!(name.as_str(), "chats" | "dialogs")
                        && let Some(rows) = values.as_array_mut()
                    {
                        rows.retain(|row| {
                            let id = row_identity(row).unwrap_or_else(|| {
                                row["id"]
                                    .as_str()
                                    .map(key)
                                    .unwrap_or_else(|| row["id"].to_string())
                            });
                            self.allows_listed_id(&id)
                        });
                    }
                    self.filter_value(values, depth + 1, secret);
                }
            }
            _ => {}
        }
    }
}
