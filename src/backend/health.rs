//! Check the current authorization without consuming updates or publishing session changes.
use super::{config, startup};
use crate::{
    account_manager::{ConfigSnapshot, config_digest, session_validate, status_json},
    session::{self, PersistentSession},
    state::State,
};
use anyhow::{Context, Result, ensure};
use grammers_client::Client;
use grammers_mtsender::{ConnectionParams, InvocationError, NoRetries, SenderPool};
use grammers_session::{
    BoxFuture, Session,
    storages::{MemorySession, MemorySessionError},
    types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState},
};
use grammers_tl_types as tl;
use serde_json::Value;
use std::{collections::HashMap, fs::File, sync::Arc, time::Duration};
use tokio::time::timeout;

pub(crate) fn classify_invocation_error(error: &InvocationError) -> &'static str {
    match error {
        InvocationError::Rpc(rpc) => match rpc.name.as_str() {
            "SESSION_REVOKED"
            | "SESSION_EXPIRED"
            | "AUTH_KEY_DUPLICATED"
            | "USER_DEACTIVATED"
            | "USER_DEACTIVATED_BAN" => "revoked",
            name if rpc.code == 401
                || name.starts_with("AUTH_KEY")
                || name.starts_with("SESSION_")
                || name.starts_with("USER_DEACTIVATED") =>
            {
                "unauthorized"
            }
            _ => "network",
        },
        InvocationError::Transport(grammers_mtproto::transport::Error::BadStatus {
            status: 404,
        }) => "revoked",
        InvocationError::Io(_)
        | InvocationError::Transport(_)
        | InvocationError::Authentication(_) => "network",
        InvocationError::Dropped(_)
        | InvocationError::InvalidDc
        | InvocationError::Session(_)
        | InvocationError::Deserialize(_) => "unknown",
    }
}

pub(crate) fn classify_open_error(error: &anyhow::Error) -> &'static str {
    if let Some(invocation) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<InvocationError>())
    {
        return classify_invocation_error(invocation);
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    if ["already open", "already active", "lease", "busy"]
        .iter()
        .any(|part| message.contains(part))
    {
        "busy"
    } else if [
        "no longer configured",
        "no native or legacy session",
        "unsupported stringsession",
        "invalid stringsession",
        "invalid session",
    ]
    .iter()
    .any(|part| message.contains(part))
    {
        "invalid"
    } else {
        "unknown"
    }
}

pub(crate) async fn check_client_authorization(
    client: &Client,
) -> (&'static str, Option<bool>, Option<String>) {
    let query = tl::functions::InvokeWithoutUpdates {
        query: tl::functions::users::GetUsers {
            id: vec![tl::enums::InputUser::UserSelf],
        },
    };
    match client.invoke(&query).await {
        Ok(users) => {
            for user in users {
                if let tl::enums::User::User(user) = user
                    && user.is_self
                    && user.id > 0
                {
                    return ("healthy", Some(true), Some(user.id.to_string()));
                }
            }
            ("unauthorized", Some(false), None)
        }
        Err(error) => {
            let status = super::classify_invocation_error(&error);
            let authorized = matches!(status, "unauthorized" | "revoked").then_some(false);
            (status, authorized, None)
        }
    }
}

struct ProbeSession {
    memory: MemorySession,
    _label_lock: Arc<File>,
    _slot_lock: Option<File>,
    _auth_locks: HashMap<String, File>,
}

// The sender and the gateway both retain this owner, including during cancellation.
impl Session for ProbeSession {
    type Error = MemorySessionError;
    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        self.memory.home_dc_id()
    }
    fn set_home_dc_id(&self, id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.memory.set_home_dc_id(id)
    }
    fn dc_option(&self, id: i32) -> Result<Option<DcOption>, Self::Error> {
        self.memory.dc_option(id)
    }
    fn set_dc_option(&self, option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.memory.set_dc_option(option)
    }
    fn peer(&self, id: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        self.memory.peer(id)
    }
    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.memory.cache_peer(peer)
    }
    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        self.memory.updates_state()
    }
    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        self.memory.set_update_state(update)
    }
}

fn slot_lock(state: &State, slot: &str) -> Result<Option<File>> {
    match session::lock_session(state, slot, false) {
        Ok(file) => Ok(Some(file)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn load_candidate(
    state: &State,
    snapshot: &ConfigSnapshot,
    label: &str,
    key: &str,
    value: &str,
    label_lock: Arc<File>,
) -> Result<ProbeSession> {
    let pooled = key == "TELEGRAM_SESSION_STRINGS";
    let mut slot = if pooled {
        slot_lock(state, label)?
    } else {
        None
    };
    let generation = format!("{key}:{}", config_digest(value));
    let mut data = match session::load_readonly_snapshot(state, label, &generation) {
        Ok(Some(data)) => data,
        Err(error) if error.is::<serde_json::Error>() || error.is::<std::str::Utf8Error>() => {
            return Err(error.context("Invalid session snapshot"));
        }
        Err(error) => return Err(error),
        Ok(None) if key.starts_with("TELEGRAM_SESSION_STRING") => {
            session::decode_string_session(value.trim()).context("Invalid StringSession")?
        }
        Ok(None) => {
            let path = startup::legacy_session_path(state, snapshot, value)?;
            session::read_legacy_sqlite_readonly(&path)?
        }
    };
    let mut auth_locks = HashMap::new();
    session::acquire_auth_leases(state, &data, &mut auth_locks)?;
    if pooled && slot.is_none() {
        // An unimported slot has no file to lock. Recheck under its key lease, never create pool files.
        slot = slot_lock(state, label)?;
        ensure!(slot.is_none(), "Pool slot changed during lease acquisition");
    }
    if data
        .dc_options
        .get(&data.home_dc)
        .and_then(|dc| dc.auth_key.as_ref())
        .is_none()
        && let Some(dc) = data
            .dc_options
            .values()
            .filter(|dc| dc.auth_key.is_some())
            .map(|dc| dc.id)
            .min()
    {
        data.home_dc = dc;
    }
    if !auth_locks.is_empty() {
        PersistentSession::check_custody_identity(state, label, snapshot)?;
    }
    Ok(ProbeSession {
        memory: data.into(),
        _label_lock: label_lock,
        _slot_lock: slot,
        _auth_locks: auth_locks,
    })
}

fn open_probe(
    state: &State,
    label: &str,
    snapshot: &ConfigSnapshot,
    key: &str,
) -> Result<ProbeSession> {
    let lock = Arc::new(session::lock_session(state, label, true)?);
    if key != "TELEGRAM_SESSION_STRINGS" {
        let value = snapshot
            .values
            .get(key)
            .context("Account is no longer configured")?;
        return load_candidate(state, snapshot, label, key, value, lock);
    }
    let pool = config::pooled_sessions(snapshot);
    ensure!(
        !pool.is_empty()
            && pool
                .iter()
                .all(|entry| session_validate(&entry.value) == "valid"),
        "Invalid session pool"
    );
    let custody = startup::pool_custody_config(snapshot, &pool);
    for candidate in pool {
        match load_candidate(
            state,
            &custody,
            &candidate.slot_label,
            key,
            &candidate.value,
            Arc::clone(&lock),
        ) {
            Err(error) if classify_open_error(&error) == "busy" => continue,
            outcome => return outcome,
        }
    }
    anyhow::bail!("Every pool slot is busy")
}

pub(crate) async fn probe_session_health(
    state: &State,
    label: &str,
    snapshot: &ConfigSnapshot,
    key: &str,
    digest: &str,
) -> Value {
    let status = |name| status_json(name, digest, None);
    let session = match open_probe(state, label, snapshot, key) {
        Ok(session) => Arc::new(session),
        Err(error) => return status(classify_open_error(&error)),
    };
    let Ok(home) = session.home_dc_id() else {
        return status("unknown");
    };
    match session.dc_option(home) {
        Ok(Some(dc)) if dc.auth_key.is_some() => {}
        Ok(_) => return status("unauthorized"),
        Err(_) => return status("unknown"),
    }
    let (Ok(api_id), Ok(identity)) = (
        config::api_id(snapshot),
        config::ClientIdentity::from_snapshot(snapshot),
    ) else {
        return status("unknown");
    };
    let Ok(route) = crate::proxy::probe_route(state, snapshot, label, home, session.clone()).await
    else {
        return status("network");
    };
    let mut connection = ConnectionParams {
        app_version: format!("Numera-Telegram-mcp/{}", env!("CARGO_PKG_VERSION")),
        retry_policy: Box::new(NoRetries),
        ..Default::default()
    };
    identity.apply_to(&mut connection);
    route.configure(&mut connection);
    // Let the bounded shutdown finish even when the caller cancels its health request.
    let outcome = tokio::spawn(async move {
        let SenderPool {
            runner,
            handle,
            updates: _updates,
        } = SenderPool::with_configuration(Arc::clone(&session), api_id, connection);
        let client = Client::new(handle.clone());
        let task = tokio::spawn(runner.run());
        let answer = timeout(Duration::from_secs(15), check_client_authorization(&client)).await;
        handle.quit();
        task.abort();
        let stopped = timeout(Duration::from_secs(5), task).await;
        drop(route);
        match stopped {
            Err(_) => ("busy", None),
            Ok(Err(error)) if error.is_panic() => ("unknown", None),
            _ => match answer {
                Ok((name, _, id)) => (name, id),
                Err(_) => ("network", None),
            },
        }
    })
    .await;
    match outcome {
        Ok((name, id)) => status_json(name, digest, id),
        Err(_) => status("unknown"),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/backend_health.rs"]
mod tests;
