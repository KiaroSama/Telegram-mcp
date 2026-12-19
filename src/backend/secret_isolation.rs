//! Fault isolation boundary keeping secret chats independent of standard Telegram operations.
use crate::{
    secret::{CustodyUpgrade, CustodyUpgradeRefusal, Prepared, SecretRuntime},
    session::PersistentSession,
    state::State,
};
use anyhow::anyhow;
use grammers_client::Client;
use grammers_mtsender::{ConnectionParams, SenderPool, SenderPoolFatHandle, SenderPoolRunner};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
pub(super) enum SecretBackend {
    Active(Arc<SecretRuntime>),
    Disabled,
    Unavailable(CustodyUpgradeRefusal),
}

#[derive(Clone)]
pub(super) struct SecretSlot(Arc<RwLock<SecretBackend>>);

impl SecretSlot {
    pub(super) fn active(runtime: Arc<SecretRuntime>) -> Self {
        Self(Arc::new(RwLock::new(SecretBackend::Active(runtime))))
    }

    pub(super) fn disabled() -> Self {
        Self(Arc::new(RwLock::new(SecretBackend::Disabled)))
    }

    pub(super) fn unavailable(refusal: CustodyUpgradeRefusal) -> Self {
        Self(Arc::new(RwLock::new(SecretBackend::Unavailable(refusal))))
    }

    fn snapshot(&self) -> SecretBackend {
        self.0
            .read()
            .map(|guard| guard.clone())
            .unwrap_or(SecretBackend::Unavailable(
                CustodyUpgradeRefusal::CustodyUnavailable,
            ))
    }

    pub(super) fn active_runtime(&self) -> Option<Arc<SecretRuntime>> {
        match self.snapshot() {
            SecretBackend::Active(runtime) => Some(runtime),
            SecretBackend::Disabled | SecretBackend::Unavailable(_) => None,
        }
    }

    pub(super) fn is_ingress_failed(&self) -> bool {
        self.active_runtime()
            .is_some_and(|runtime| runtime.is_ingress_failed())
    }

    /// Replaces an active secret-chat runtime with `Unavailable(refusal)` and returns it
    /// so callers can stop it outside the slot lock.
    pub(super) fn isolate(&self, refusal: CustodyUpgradeRefusal) -> Option<Arc<SecretRuntime>> {
        let mut guard = self.0.write().ok()?;
        let previous = std::mem::replace(&mut *guard, SecretBackend::Unavailable(refusal));
        match previous {
            SecretBackend::Active(runtime) => Some(runtime),
            SecretBackend::Disabled | SecretBackend::Unavailable(_) => None,
        }
    }

    pub(super) fn status_response(&self, account: &str, method: &str) -> Option<Value> {
        let (mode, upgrade) = match self.snapshot() {
            SecretBackend::Active(_) => return None,
            SecretBackend::Disabled => (Value::Null, CustodyUpgrade::NotApplicable.json()),
            SecretBackend::Unavailable(refusal) => (
                Value::String("ingress".into()),
                CustodyUpgrade::Blocked(refusal).json(),
            ),
        };
        match method {
            "get_secret_backend_status" => Some(json!({
                "account": account,
                "mode": mode,
                "ready": false,
                "durable_ingress": false,
                "auto_save_folder": Value::Null,
                "custody_upgrade": upgrade,
            })),
            "check_secret_custody" => Some(json!({
                "account": account,
                "mode": mode,
                "paused_chats": [],
                "custody_upgrade": upgrade,
            })),
            _ => None,
        }
    }

    pub(super) fn refusal_error(&self) -> anyhow::Error {
        match self.snapshot() {
            SecretBackend::Disabled => anyhow!(
                "Secret-chat support is disabled for this server (TELEGRAM_SECRET_CHAT_ENABLED=false); standard Telegram operations remain available"
            ),
            SecretBackend::Unavailable(_) => anyhow!(
                "Secret-chat backend is isolated or unavailable for this account; standard Telegram operations remain available"
            ),
            SecretBackend::Active(_) => {
                anyhow!("Secret runtime unavailable for this account")
            }
        }
    }
}

fn degraded_registry() -> &'static Mutex<HashMap<String, CustodyUpgradeRefusal>> {
    static DEGRADED_SECRET_ACCOUNTS: OnceLock<Mutex<HashMap<String, CustodyUpgradeRefusal>>> =
        OnceLock::new();
    DEGRADED_SECRET_ACCOUNTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn mark_degraded(label: &str, refusal: CustodyUpgradeRefusal) {
    if let Ok(mut map) = degraded_registry().lock() {
        map.insert(label.to_owned(), refusal);
    }
}

pub(super) fn degraded_reason(label: &str) -> Option<CustodyUpgradeRefusal> {
    degraded_registry()
        .lock()
        .ok()
        .and_then(|map| map.get(label).copied())
}

#[cfg(test)]
pub(super) fn clear_degraded(label: &str) {
    if let Ok(mut map) = degraded_registry().lock() {
        map.remove(label);
    }
}

pub(super) fn extract_refusal(error: &anyhow::Error) -> CustodyUpgradeRefusal {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<CustodyUpgradeRefusal>())
        .or_else(|| error.downcast_ref::<CustodyUpgradeRefusal>())
        .copied()
        .unwrap_or(CustodyUpgradeRefusal::CustodyUnavailable)
}

pub(super) async fn prepare_isolated(
    state: &Arc<State>,
    label: &str,
    leased_label: &str,
    snapshot: &crate::account_manager::ConfigSnapshot,
    session: &Arc<PersistentSession>,
    secret_enabled: bool,
) -> (Option<Prepared>, Option<CustodyUpgradeRefusal>) {
    if !secret_enabled {
        return (None, None);
    }
    if let Some(refusal) = degraded_reason(label) {
        tracing::warn!(
            "Secret-chat backend remains isolated after prior ingress refusal; continuing with standard Telegram operations only"
        );
        return (None, Some(refusal));
    }
    let checked = crate::session::check_deferred_custody_with_config(state, leased_label, snapshot)
        .map_err(crate::secret::custody_startup_error);
    if let Err(error) = checked {
        tracing::warn!(
            "Secret-chat backend unavailable during account startup; continuing with standard Telegram operations only"
        );
        return (None, Some(extract_refusal(&error)));
    }
    match crate::secret::SecretRuntime::prepare(Arc::clone(state), label, session)
        .await
        .map_err(crate::secret::custody_startup_error)
    {
        Ok(prepared) => (prepared, None),
        Err(error) => {
            tracing::warn!(
                "Secret-chat backend unavailable during account startup; continuing with standard Telegram operations only"
            );
            (None, Some(extract_refusal(&error)))
        }
    }
}

fn spawn_runner(runner: SenderPoolRunner, closed: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = runner.run().await;
        // Every quit path (update stream, health watch, drop) ends here.
        closed.store(true, Ordering::SeqCst);
        tracing::warn!("Telegram sender pool exited");
    })
}

pub(super) struct ConnectedPool {
    pub(super) handle: SenderPoolFatHandle,
    pub(super) updates: tokio::sync::mpsc::Receiver<grammers_session::updates::UpdatesLike>,
    pub(super) client: Client,
    pub(super) task: tokio::task::JoinHandle<()>,
    pub(super) secret: SecretSlot,
    pub(super) closed: Arc<AtomicBool>,
}

fn unhooked_pool(
    session: &Arc<PersistentSession>,
    api_id: i32,
    connection: ConnectionParams,
    secret: SecretSlot,
) -> ConnectedPool {
    let SenderPool {
        runner,
        handle,
        updates,
    } = SenderPool::with_configuration(Arc::clone(session), api_id, connection);
    let client = Client::new(handle.clone());
    let closed = Arc::new(AtomicBool::new(false));
    let task = spawn_runner(runner, Arc::clone(&closed));
    ConnectedPool {
        handle,
        updates,
        client,
        task,
        secret,
        closed,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn connect_pool<F>(
    state: &Arc<State>,
    label: &str,
    session: &Arc<PersistentSession>,
    api_id: i32,
    build_connection: F,
    prepared: Option<Prepared>,
    isolated_refusal: Option<CustodyUpgradeRefusal>,
) -> ConnectedPool
where
    F: Fn() -> ConnectionParams,
{
    let Some(mut prepared_secret) = prepared else {
        let slot = isolated_refusal
            .map(SecretSlot::unavailable)
            .unwrap_or_else(SecretSlot::disabled);
        return unhooked_pool(session, api_id, build_connection(), slot);
    };
    let SenderPool {
        runner,
        handle,
        updates,
    } = SenderPool::with_configuration(Arc::clone(session), api_id, build_connection());
    let client = Client::new(handle.clone());
    if let Err(error) = prepared_secret.attach(&handle).await {
        let refusal = extract_refusal(&error);
        mark_degraded(label, refusal);
        handle.quit();
        drop(runner);
        tracing::warn!(
            "Secret-chat ingress failed to attach; continuing with standard Telegram operations only"
        );
        return unhooked_pool(
            session,
            api_id,
            build_connection(),
            SecretSlot::unavailable(refusal),
        );
    }
    let closed = Arc::new(AtomicBool::new(false));
    let mut task = spawn_runner(runner, Arc::clone(&closed));
    match super::startup::start_secret(
        Some(prepared_secret),
        client.clone(),
        Arc::clone(state),
        Arc::clone(session),
        label.to_owned(),
        &handle,
        &mut task,
    )
    .await
    {
        Ok(Some(runtime)) => ConnectedPool {
            handle,
            updates,
            client,
            task,
            secret: SecretSlot::active(runtime),
            closed,
        },
        Ok(None) => ConnectedPool {
            handle,
            updates,
            client,
            task,
            secret: SecretSlot::disabled(),
            closed,
        },
        Err(error) => {
            let refusal = extract_refusal(&error);
            mark_degraded(label, refusal);
            tracing::warn!(
                "Secret-chat backend failed to start; continuing with standard Telegram operations only"
            );
            unhooked_pool(
                session,
                api_id,
                build_connection(),
                SecretSlot::unavailable(refusal),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_slot_isolates_runtime_and_returns_redacted_status() {
        let slot = SecretSlot::unavailable(CustodyUpgradeRefusal::CustodyUnavailable);
        assert!(slot.active_runtime().is_none());
        assert!(!slot.is_ingress_failed());
        let status = slot
            .status_response("acct", "get_secret_backend_status")
            .unwrap();
        assert_eq!(status["account"], "acct");
        assert_eq!(status["ready"], false);
        assert_eq!(status["durable_ingress"], false);
        assert_eq!(status["custody_upgrade"]["state"], "blocked");
        assert_eq!(status["custody_upgrade"]["reason"], "custody_unavailable");
        let custody = slot
            .status_response("acct", "check_secret_custody")
            .unwrap();
        assert_eq!(custody["paused_chats"], json!([]));
        assert_eq!(custody["custody_upgrade"]["state"], "blocked");
        assert!(
            slot.status_response("acct", "send_secret_message")
                .is_none()
        );
        let err = slot.refusal_error().to_string();
        assert!(err.contains("standard Telegram operations remain available"));
        assert!(
            slot.isolate(CustodyUpgradeRefusal::SnapshotUnverified)
                .is_none()
        );
        let updated = slot
            .status_response("acct", "get_secret_backend_status")
            .unwrap();
        assert_eq!(updated["custody_upgrade"]["reason"], "snapshot_unverified");
    }

    #[test]
    fn secret_slot_disabled_reports_not_applicable_and_refuses_secret_calls() {
        let slot = SecretSlot::disabled();
        assert!(slot.active_runtime().is_none());
        assert!(!slot.is_ingress_failed());
        let status = slot
            .status_response("acct", "get_secret_backend_status")
            .unwrap();
        assert_eq!(status["account"], "acct");
        assert!(status["mode"].is_null());
        assert_eq!(status["ready"], false);
        assert_eq!(status["durable_ingress"], false);
        assert_eq!(status["custody_upgrade"]["state"], "not_applicable");
        let custody = slot
            .status_response("acct", "check_secret_custody")
            .unwrap();
        assert!(custody["mode"].is_null());
        assert_eq!(custody["custody_upgrade"]["state"], "not_applicable");
        let err = slot.refusal_error().to_string();
        assert!(err.contains("TELEGRAM_SECRET_CHAT_ENABLED=false"));
    }

    #[test]
    fn degraded_account_registry_tracks_and_clears_labels() {
        let label = "__test_degraded_secret_slot";
        clear_degraded(label);
        assert_eq!(degraded_reason(label), None);
        mark_degraded(label, CustodyUpgradeRefusal::SnapshotUnverified);
        assert_eq!(
            degraded_reason(label),
            Some(CustodyUpgradeRefusal::SnapshotUnverified)
        );
        clear_degraded(label);
        assert_eq!(degraded_reason(label), None);
        let wrapped =
            anyhow::anyhow!("private-detail").context(CustodyUpgradeRefusal::InvalidLegacyMetadata);
        assert_eq!(
            extract_refusal(&wrapped),
            CustodyUpgradeRefusal::InvalidLegacyMetadata
        );
        assert_eq!(
            extract_refusal(&anyhow::anyhow!("generic failure")),
            CustodyUpgradeRefusal::CustodyUnavailable
        );
    }
}
