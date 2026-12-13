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

/// A cached reference is a hint, never proof that a username still belongs to it.
#[derive(Default)]
pub(super) struct UsernameCache(std::sync::Mutex<std::collections::HashMap<String, Value>>);

enum Lookup<'a> {
    Cached(Value),
    Resolve(floodgate::Permit<'a>),
}

impl UsernameCache {
    fn remember(&self, username: &str, peer: &Value) {
        if let Ok(mut cache) = self.0.lock() {
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(username.to_ascii_lowercase(), peer.clone());
        }
    }

    async fn lookup<'a>(
        &self,
        api: &dyn Telegram,
        gate: &'a floodgate::Floodgate,
        username: &str,
    ) -> Result<Lookup<'a>> {
        let cached = self
            .0
            .lock()
            .ok()
            .and_then(|cache| cache.get(&username.to_ascii_lowercase()).cloned());
        if let Some(peer) = cached {
            let (method, input, field) =
                if let Some(channel) = crate::tools::messaging::helpers::channel(&peer) {
                    ("channels.getChannels", channel, Some("chats"))
                } else {
                    (
                        "users.getUsers",
                        crate::tools::messaging::helpers::input_user(&peer)?,
                        None,
                    )
                };
            let response = match api.invoke(method, json!({"id":[input]})).await {
                Ok(response) => response,
                Err(error) if floodgate::retry_after_seconds(&error).is_some() => {
                    return Err(error);
                }
                Err(_) => return Ok(Lookup::Resolve(gate.admit(floodgate::RESOLVE)?)),
            };
            let rows = field.map_or(&response, |key| &response[key]);
            let matches = |value: &Value| {
                value
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(username))
            };
            if let Some(id) = crate::server::access::marked_peer(&peer)
                && rows.as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        crate::server::access::row_identity(row).as_ref() == Some(&id)
                            && (matches(&row["username"])
                                || row["usernames"].as_array().is_some_and(|names| {
                                    names.iter().any(|name| {
                                        name["active"] == true && matches(&name["username"])
                                    })
                                }))
                    })
                })
            {
                return Ok(Lookup::Cached(peer));
            }
        }
        Ok(Lookup::Resolve(gate.admit(floodgate::RESOLVE)?))
    }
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
            && !text.contains('/')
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
        let username = match crate::permalinks::normalize_public_username(text, None) {
            Some(name) => name,
            None if !text.contains('/')
                && !text.starts_with(['@', '+'])
                && !text.is_empty()
                && text.chars().count() <= 255 =>
            {
                text.to_owned()
            }
            None => bail!("Invalid Telegram username or dialog title"),
        };
        let permit = match self
            .0
            .usernames
            .lookup(self, &self.0.floodgate, &username)
            .await?
        {
            Lookup::Cached(peer) => return Ok(peer),
            Lookup::Resolve(permit) => permit,
        };
        let result = self
            .0
            .client
            .invoke(&tl::functions::contacts::ResolveUsername {
                username: username.clone(),
                referer: None,
            })
            .await;
        permit.finish(&result);
        let by_username = result.is_ok();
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
        let input = Schema::global().decode("InputPeer", &raw.to_bytes())?;
        if by_username
            && matches!(
                input["_"].as_str(),
                Some("inputPeerUser" | "inputPeerChannel")
            )
        {
            self.0.usernames.remember(&username, &input);
        }
        Ok(input)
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

    #[tokio::test(start_paused = true)]
    async fn cached_username_checks_current_owner_without_charging_resolve_budget() {
        struct Cached(&'static str);
        #[async_trait]
        impl Telegram for Cached {
            async fn invoke(&self, method: &str, params: Value) -> Result<Value> {
                assert_eq!(method, "channels.getChannels");
                assert_eq!(params["id"][0]["channel_id"], "7");
                Ok(json!({"chats":[{"_":"channel","id":"7","username":self.0}]}))
            }
            async fn resolve_peer(&self, _: &Value) -> Result<Value> {
                bail!("No recursive username lookup")
            }
        }
        let peer = json!({"_":"inputPeerChannel","channel_id":"7","access_hash":"9"});
        let cache = UsernameCache::default();
        let gate = floodgate::Floodgate::default();
        cache.remember("Ada", &peer);
        for _ in 0..20 {
            gate.admit(floodgate::RESOLVE).unwrap().finish(&Ok(()));
        }
        let cached = cache.lookup(&Cached("ADA"), &gate, "ada").await.unwrap();
        assert!(matches!(cached, Lookup::Cached(value) if value == peer));
        assert!(cache.lookup(&Cached("other"), &gate, "Ada").await.is_err());
        assert!(
            cache
                .lookup(&Cached("ADA"), &gate, "uncached")
                .await
                .is_err()
        );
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
