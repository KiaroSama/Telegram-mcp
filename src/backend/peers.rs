use super::*;
use grammers_session::types::{ChannelKind, PeerAuth, PeerId, PeerInfo, PeerKind};

fn peer_integer(peer: &Value, field: &str) -> Option<i64> {
    peer[field]
        .as_str()
        .and_then(|text| text.parse().ok())
        .or_else(|| peer[field].as_i64())
}

/// RPCs may return peers directly, as a Vector<User>, or in the usual wrapper
/// arrays. Only those explicit positions are peer records; arbitrary nested
/// message content is never treated as authoritative cache data.
fn peer_infos(value: &Value) -> Vec<PeerInfo> {
    std::iter::once(value)
        .chain(value.as_array().into_iter().flatten())
        .chain(
            value
                .get("users")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
        .chain(
            value
                .get("chats")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        )
        .filter_map(|peer| {
            let id = peer_integer(peer, "id").filter(|id| *id > 0)?;
            // A `min` access hash is scoped to its source message, not full
            // peer authority. None also preserves previously cached full auth
            // through Session::cache_peers / PeerInfo::extend_info.
            let auth = if peer["min"] == true {
                None
            } else {
                peer_integer(peer, "access_hash").map(PeerAuth::from_hash)
            };
            Some(match peer["_"].as_str()? {
                "user" => PeerInfo::User {
                    id,
                    auth,
                    bot: peer["bot"].as_bool(),
                    is_self: peer["self"].as_bool(),
                },
                "userEmpty" => PeerInfo::User {
                    id,
                    auth: None,
                    bot: None,
                    is_self: None,
                },
                "chat" | "chatForbidden" | "chatEmpty" => PeerInfo::Chat { id },
                "channel" | "channelForbidden" => {
                    let kind = if peer["gigagroup"] == true {
                        Some(ChannelKind::Gigagroup)
                    } else if peer["broadcast"] == true {
                        Some(ChannelKind::Broadcast)
                    } else if peer["megagroup"] == true {
                        Some(ChannelKind::Megagroup)
                    } else {
                        None
                    };
                    PeerInfo::Channel { id, auth, kind }
                }
                "community" | "communityForbidden" => PeerInfo::Channel {
                    id,
                    auth,
                    kind: Some(ChannelKind::Community),
                },
                _ => return None,
            })
        })
        .collect()
}

fn title_fallback_allowed(text: &str, username: &str, error: &InvocationError) -> bool {
    !text.starts_with('@')
        && text == username
        && (error.is("USERNAME_INVALID") || error.is("USERNAME_NOT_OCCUPIED"))
}

struct ExactDialogTitle<T> {
    title: String,
    scanned: usize,
    found: Option<(PeerId, T)>,
}

impl<T> ExactDialogTitle<T> {
    fn new(title: &str) -> Self {
        Self {
            title: title.to_lowercase(),
            scanned: 0,
            found: None,
        }
    }

    fn observe(&mut self, title: &str, id: PeerId, peer: T) -> Result<()> {
        self.scanned += 1;
        anyhow::ensure!(
            self.scanned <= 1000,
            "Dialog title lookup did not finish within 1000 dialogs; use a username or ID"
        );
        if title.to_lowercase() == self.title {
            match &self.found {
                Some((found, _)) if *found != id => {
                    bail!("Dialog title is ambiguous; use a username or ID")
                }
                Some(_) => {}
                None => self.found = Some((id, peer)),
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<T> {
        self.found
            .map(|(_, peer)| peer)
            .context("No dialog has that exact title; use a username or ID")
    }
}

impl Native {
    pub(super) async fn resolve(&self, input: &Value) -> Result<Value> {
        if input.is_object() {
            let encoded = Schema::global().encode_object(input)?;
            Schema::global().decode("InputPeer", &encoded)?;
            return Ok(input.clone());
        }
        let text = match input {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => bail!("Peer must be a numeric id, username or saved alias"),
        };
        let text = text.trim();
        if matches!(
            text.to_ascii_lowercase().as_str(),
            "me" | "self" | "saved" | "saved messages"
        ) {
            return Ok(json!({"_":"inputPeerSelf"}));
        }
        if !text.starts_with('@')
            && let Some(alias) = self.0.state.alias_lookup(&self.0.label, text)?
        {
            let target = &alias["peer"];
            if target.is_number() || target.as_str().is_some_and(|s| s.parse::<i64>().is_ok()) {
                return Box::pin(self.resolve(target)).await;
            }
            let bytes = Schema::global().encode_object(target)?;
            return Schema::global().decode("InputPeer", &bytes);
        }
        if let Ok(id) = text.parse::<i64>() {
            let peer_id = PeerId::from_bot_api_dialog_id(id).context("Invalid Telegram peer id")?;
            if let Some(reference) = self.0.session.peer_ref(peer_id).await? {
                let raw: tl::enums::InputPeer = reference.into();
                return Schema::global().decode("InputPeer", &raw.to_bytes());
            }
            if matches!(peer_id.kind(), PeerKind::Chat) {
                return Ok(
                    json!({"_":"inputPeerChat","chat_id":peer_id.bare_id_unchecked().to_string()}),
                );
            }
            // Warm dialogs once before declaring a missing access hash. Never guess
            // access_hash=0 for a user/channel, which can target the wrong entity.
            let mut dialogs = self.0.client.iter_dialogs();
            for _ in 0..1000 {
                let Some(dialog) = dialogs.next().await? else {
                    break;
                };
                if dialog.peer().id() == peer_id {
                    let reference = dialog
                        .peer()
                        .to_ref()
                        .await
                        .map_err(|_| anyhow::anyhow!("Peer reference storage failed"))?
                        .context("Peer has no usable access reference")?;
                    let raw: tl::enums::InputPeer = reference.into();
                    return Schema::global().decode("InputPeer", &raw.to_bytes());
                }
            }
            bail!(
                "Peer access reference was not found in the bounded dialog search; use its username"
            );
        }
        let username = crate::permalinks::strip_username_prefix(text, None);
        anyhow::ensure!(
            !username.is_empty() && username.chars().count() <= 255,
            "Invalid Telegram username or dialog title"
        );
        let result = self
            .0
            .client
            .invoke(&tl::functions::contacts::ResolveUsername {
                username: username.clone(),
                referer: None,
            })
            .await;
        let peer = match result {
            Ok(tl::enums::contacts::ResolvedPeer::Peer(resolved)) => {
                let id = PeerId::from(resolved.peer);
                resolved
                    .users
                    .into_iter()
                    .map(|raw| {
                        grammers_client::peer::Peer::User(grammers_client::peer::User::from_raw(
                            &self.0.client,
                            raw,
                        ))
                    })
                    .chain(
                        resolved
                            .chats
                            .into_iter()
                            .map(|raw| grammers_client::peer::Peer::from_raw(&self.0.client, raw)),
                    )
                    .find(|peer| peer.id() == id)
                    .context("Telegram username was not found")?
            }
            Err(error) if title_fallback_allowed(text, &username, &error) => {
                let mut dialogs = self.0.client.iter_dialogs();
                let mut scan = ExactDialogTitle::new(text);
                let mut visited = std::collections::HashSet::new();
                let mut reported_total = 0;
                while let Some(dialog) = dialogs.next().await? {
                    reported_total = reported_total.max(dialogs.total().await?);
                    let peer = dialog.peer();
                    visited.insert(peer.id());
                    let name = match peer {
                        grammers_client::peer::Peer::User(user) => user.full_name(),
                        _ => peer.name().unwrap_or_default().to_owned(),
                    };
                    scan.observe(&name, peer.id(), peer.clone())?;
                }
                // The iterator can end on a short page, even if Telegram reports more dialogs.
                anyhow::ensure!(
                    visited.len() >= reported_total.max(dialogs.total().await?),
                    "Dialog title lookup ended before all dialogs could be checked; use a username or ID"
                );
                scan.finish()?
            }
            Err(error) => return Err(error.into()),
        };
        let reference = peer
            .to_ref()
            .await
            .map_err(|_| anyhow::anyhow!("Peer reference storage failed"))?
            .context("Peer has no access reference")?;
        // Keep the authoritative reference available for future marked-ID calls.
        self.0
            .session
            .cache_peers(vec![PeerInfo::from(&peer)])
            .await
            .map_err(|_| anyhow::anyhow!("Peer reference storage failed"))?;
        let raw: tl::enums::InputPeer = reference.into();
        Schema::global().decode("InputPeer", &raw.to_bytes())
    }
}

pub(super) async fn cache_rpc_outcome(session: &PersistentSession, result: Value) -> Result<Value> {
    // Telegram's response already establishes the remote outcome. Peer caching
    // is supplementary local work and cannot turn an accepted mutation into a
    // retryable failure. PersistentSession leaves failed snapshots unpublished.
    if session.cache_peers(peer_infos(&result)).await.is_err() {
        tracing::warn!("Telegram completed an RPC but supplementary peer caching failed");
    }
    Ok(result)
}

#[cfg(test)]
#[path = "../../tests/unit/backend_peers.rs"]
mod tests;

#[cfg(test)]
mod dialog_title_tests {
    use super::*;
    use grammers_mtsender::RpcError;

    fn rpc(name: &str, code: i32) -> InvocationError {
        InvocationError::Rpc(RpcError {
            name: name.into(),
            code,
            value: None,
            caused_by: None,
        })
    }

    #[test]
    fn title_fallback_only_accepts_the_two_username_errors_on_bare_inputs() {
        for name in ["USERNAME_INVALID", "USERNAME_NOT_OCCUPIED"] {
            let error = rpc(name, 400);
            assert!(title_fallback_allowed(
                "Fixture title",
                "Fixture title",
                &error
            ));
            assert!(!title_fallback_allowed("@fixture", "fixture", &error));
            assert!(!title_fallback_allowed(
                "https://t.me/fixture",
                "fixture",
                &error
            ));
        }
        for error in [
            rpc("FLOOD_WAIT", 420),
            rpc("TIMEOUT", 500),
            InvocationError::Io(std::io::ErrorKind::TimedOut.into()),
        ] {
            assert!(!title_fallback_allowed("fixture", "fixture", &error));
        }
    }

    #[test]
    fn dialog_title_requires_a_complete_scan_and_one_distinct_exact_peer() {
        let a = PeerId::from_bot_api_dialog_id(-7).unwrap();
        let b = PeerId::from_bot_api_dialog_id(-8).unwrap();
        let mut scan = ExactDialogTitle::new("Fixture Title");
        scan.observe("Prefix Fixture Title", b, "not exact")
            .unwrap();
        scan.observe("fixture title", a, "canonical").unwrap();
        scan.observe("FIXTURE TITLE", a, "duplicate").unwrap();
        assert_eq!(scan.finish().unwrap(), "canonical");
        let mut scan = ExactDialogTitle::new("Fixture Title");
        scan.observe("fixture title", a, ()).unwrap();
        assert!(scan.observe("fixture title", b, ()).is_err());
        let mut scan = ExactDialogTitle::new("Fixture Title");
        scan.observe("fixture title", a, ()).unwrap();
        for _ in 1..1000 {
            scan.observe("Other title", b, ()).unwrap();
        }
        assert!(scan.observe("Other title", b, ()).is_err());
        assert!(ExactDialogTitle::<()>::new("No results").finish().is_err());
    }
}
