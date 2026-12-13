//! Native Telegram transport and mockable domain boundary.
mod config;
mod files;
pub(crate) mod floodgate;
mod peers;
mod startup;
mod updates;
use crate::{session::PersistentSession, state::State, tl::Schema};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
pub use config::{
    ClientIdentity, PooledSession, account_labels, accounts_snapshot,
    generation as account_generation, health, live_accounts_snapshot, pooled_sessions,
    public_configuration_json, session_auth_key_identity,
};
use grammers_client::{Client, SignInError};
use grammers_mtsender::{
    ConnectionParams, InvocationError, NoRetries, SenderPool, SenderPoolFatHandle,
};
use grammers_session::Session;
use grammers_tl_types::{self as tl, Serializable};
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::Duration,
};

#[async_trait]
pub trait Telegram: Send + Sync {
    async fn invoke(&self, method: &str, params: Value) -> Result<Value>;
    async fn resolve_peer(&self, input: &Value) -> Result<Value>;
    /// Use the existing invoke seam so account and recipient wrappers retain their policy.
    async fn secret_call(&self, method: &str, params: Value) -> Result<Value> {
        self.invoke(&format!("local.secret.{method}"), params).await
    }
    /// Stable identity previously proved for an exact private peer reference.
    /// Implementations must never derive this authority from caller metadata.
    fn pinned_identity(&self, _peer: &Value) -> Option<String> {
        None
    }
    async fn upload(&self, _path: &Path) -> Result<Value> {
        bail!("Upload is unavailable for this backend")
    }
    async fn download(
        &self,
        _location: Value,
        _destination: &Path,
        _max_bytes: u64,
    ) -> Result<Value> {
        bail!("Download is unavailable for this backend")
    }
    async fn download_memory(&self, location: Value, max_bytes: u64) -> Result<Vec<u8>> {
        if max_bytes == 0 || max_bytes > 512 * 1024 * 1024 {
            bail!("In-memory download byte budget must be within 1 byte and 512 MiB");
        }
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("media.bin");
        self.download(location, &path, max_bytes).await?;
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() > max_bytes {
            bail!("Media exceeded its in-memory byte budget");
        }
        use std::io::Read;
        let mut data = Vec::new();
        file.take(max_bytes + 1).read_to_end(&mut data)?;
        if data.len() as u64 > max_bytes {
            bail!("Media exceeded its in-memory byte budget");
        }
        Ok(data)
    }
    /// Only a backend tied to an acting account can deliver owner prompts in Saved Messages.
    fn supports_saved_messages_approval(&self) -> bool {
        false
    }
    fn clone_handle(&self) -> Option<Arc<dyn Telegram>> {
        None
    }
    /// Explicitly retain an admitted mutation's serialization while its owned
    /// cleanup continues after cancellation. Ordinary background clones do not.
    fn operation_guard(&self) -> Option<Arc<dyn Send + Sync>> {
        None
    }
    fn cache_key(&self) -> Option<String> {
        None
    }
    fn alias_matches(&self, _query: &str) -> Result<Value> {
        Ok(json!([]))
    }
    /// True once the transport can no longer serve requests and must be replaced.
    fn is_closed(&self) -> bool {
        false
    }
    /// Stop every worker that holds the account so its session lease can be released.
    async fn close_connection(&self) -> Result<()> {
        Ok(())
    }
}
struct RawRequest(Vec<u8>);
struct RawResponse(Vec<u8>);
impl tl::Serializable for RawRequest {
    fn serialize(&self, sink: &mut impl FnMut(&[u8])) {
        sink(&self.0)
    }
}
impl tl::RemoteCall for RawRequest {
    type Return = RawResponse;
}
impl tl::Deserializable for RawResponse {
    fn deserialize(cursor: &mut tl::Cursor<'_>) -> tl::deserialize::Result<Self> {
        let mut bytes = Vec::new();
        cursor.read_to_end(&mut bytes)?;
        Ok(Self(bytes))
    }
}
struct Inner {
    client: Client,
    floodgate: floodgate::Floodgate,
    usernames: peers::UsernameCache,
    handle: SenderPoolFatHandle,
    session: Arc<PersistentSession>,
    state: Arc<State>,
    label: String,
    stats_dc: AtomicI32,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    source: Option<(String, String)>,
    nonce: u128,
    authorized_dcs: tokio::sync::Mutex<std::collections::HashSet<i32>>,
    route: crate::proxy::Route,
    secret: Option<Arc<crate::secret::SecretRuntime>>,
    closed: Arc<AtomicBool>,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.handle.quit();
        if let Ok(tasks) = self.tasks.lock() {
            for task in tasks.iter() {
                task.abort();
            }
        }
    }
}
#[derive(Clone)]
pub struct Native(Arc<Inner>);
impl Native {
    pub async fn open(label: &str) -> Result<Self> {
        let state = State::global()?;
        crate::account_manager::recover_rename(&state)?;
        crate::account_manager::recover_logins(&state)?;
        let snapshot = crate::account_manager::current_config()?;
        Self::open_snapshot(state, label, label, &snapshot, false).await
    }
    async fn open_snapshot(
        state: Arc<State>,
        label: &str,
        policy_label: &str,
        snapshot: &crate::account_manager::ConfigSnapshot,
        staged: bool,
    ) -> Result<Self> {
        crate::session::validate_label(label)?;
        crate::session::validate_label(policy_label)?;
        let api_id = config::api_id(snapshot)?;
        let identity = config::ClientIdentity::from_snapshot(snapshot)?;
        let (session, source, leased_label) =
            startup::open_leased_session(&state, label, snapshot, staged).await?;
        let route = crate::proxy::route(Arc::clone(&state), snapshot, policy_label).await?;
        if !staged {
            startup::ensure_self_peer(&session, api_id, &route, &identity).await?;
        }
        crate::session::check_deferred_custody_with_config(&state, &leased_label, snapshot)
            .map_err(crate::secret::custody_startup_error)?;
        let source =
            source.map(|(key, value)| (key, crate::account_manager::config_digest(&value)));
        session.bind_source(
            source
                .as_ref()
                .map(|(key, digest)| format!("{key}:{digest}")),
        )?;
        // A pool's public revision covers every configured candidate, while each
        // persistent slot remains bound only to its selected authorization source.
        let source = config::source_from(snapshot, label)
            .map(|(key, value)| (key, crate::account_manager::config_digest(&value)));
        let mut connection = ConnectionParams {
            app_version: format!("telegram-mcp/{}", env!("CARGO_PKG_VERSION")),
            retry_policy: Box::new(NoRetries),
            ..Default::default()
        };
        identity.apply_to(&mut connection);
        session.check_health()?;
        let mut prepared = if staged {
            None
        } else {
            crate::secret::SecretRuntime::prepare(Arc::clone(&state), label, &session)
                .await
                .map_err(crate::secret::custody_startup_error)?
        };
        route.configure(&mut connection);
        let SenderPool {
            runner,
            handle,
            updates,
        } = SenderPool::with_configuration(Arc::clone(&session), api_id, connection);
        let client = Client::new(handle.clone());
        if let Some(prepared) = &mut prepared {
            prepared
                .attach(&handle)
                .await
                .map_err(crate::secret::custody_startup_error)?;
        }
        let closed = Arc::new(AtomicBool::new(false));
        let mut task = tokio::spawn({
            let closed = Arc::clone(&closed);
            async move {
                let _ = runner.run().await;
                // Every quit path (update stream, health watch, drop) ends here.
                closed.store(true, Ordering::SeqCst);
                tracing::warn!("Telegram sender pool exited");
            }
        });
        let secret = startup::start_secret(
            prepared,
            client.clone(),
            Arc::clone(&state),
            Arc::clone(&session),
            label.to_owned(),
            &handle,
            &mut task,
        )
        .await
        .map_err(crate::secret::custody_startup_error)?;
        let native = Self(Arc::new(Inner {
            client: client.clone(),
            floodgate: floodgate::Floodgate::default(),
            usernames: peers::UsernameCache::default(),
            handle,
            session,
            state: Arc::clone(&state),
            label: label.into(),
            source,
            nonce: rand::random(),
            route,
            authorized_dcs: tokio::sync::Mutex::new(std::collections::HashSet::new()),
            stats_dc: AtomicI32::new(0),
            tasks: std::sync::Mutex::new(vec![task]),
            secret,
            closed,
        }));
        let watched = Arc::clone(&native.0.session);
        let stop = native.0.handle.thin.clone();
        let health_task = tokio::spawn(async move {
            watched.wait_for_write_uncertainty().await;
            stop.quit();
        });
        let update_task = tokio::spawn(updates::run_with_secret(
            client,
            native.0.handle.clone(),
            updates,
            state,
            Arc::clone(&native.0.session),
            label.to_owned(),
            native.0.secret.clone(),
        ));
        native
            .0
            .tasks
            .lock()
            .map_err(|_| anyhow::anyhow!("Session task lock unavailable"))?
            .extend([health_task, update_task]);
        Ok(native)
    }
    pub fn generation(&self) -> Option<String> {
        self.0
            .source
            .as_ref()
            .map(|(key, digest)| format!("{key}:{digest}"))
    }
    pub fn secret_runtime(&self) -> Result<&crate::secret::SecretRuntime> {
        self.0
            .secret
            .as_deref()
            .context("Secret runtime unavailable for this account")
    }
    pub async fn shutdown(self) -> Result<()> {
        self.stop_workers()
            .await
            .context("The staged authorization was not published")
    }
    /// Stop the secret manager, the sender pool and every owned task; the
    /// session lease is released once the last `Native` clone is dropped.
    async fn stop_workers(&self) -> Result<()> {
        self.0.closed.store(true, Ordering::SeqCst);
        let secret = match self.0.secret.as_ref() {
            Some(secret) => secret.stop().await,
            None => Ok(()),
        };
        self.0.handle.quit();
        let tasks = {
            std::mem::take(
                &mut *self
                    .0
                    .tasks
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Session task lock unavailable"))?,
            )
        };
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .context("A session worker did not stop")?
                .ok();
        }
        secret
    }
    async fn authorize_dc(&self, dc: i32) -> Result<()> {
        if dc == self.0.session.home_dc_id()? {
            return Ok(());
        }
        let mut authorized = self.0.authorized_dcs.lock().await;
        if authorized.contains(&dc) {
            return Ok(());
        }
        let tl::enums::auth::ExportedAuthorization::Authorization(export) = self
            .0
            .client
            .invoke(&tl::functions::auth::ExportAuthorization { dc_id: dc })
            .await
            .context("Could not authorize the requested Telegram datacenter")?;
        self.0
            .client
            .invoke_in_dc(
                dc,
                &tl::functions::auth::ImportAuthorization {
                    id: export.id,
                    bytes: export.bytes,
                },
            )
            .await
            .context("Could not authorize the requested Telegram datacenter")?;
        authorized.insert(dc);
        Ok(())
    }
    async fn restore_ghost(&self) {
        if self.0.session.check_health().is_err() {
            return;
        }
        if self.0.state.ghost_mode(Some(&self.0.label), None)["effective"].as_bool() == Some(true) {
            let outcome = tokio::time::timeout(
                Duration::from_secs(5),
                self.0
                    .client
                    .invoke(&tl::functions::account::UpdateStatus { offline: true }),
            )
            .await;
            if !matches!(outcome, Ok(Ok(_))) {
                tracing::warn!("Could not restore offline presence after account activity");
            }
        }
    }
    async fn invoke_raw(&self, method: &str, params: Value) -> Result<Value> {
        self.0.session.check_health()?;
        let request = RawRequest(Schema::global().encode_call(method, &params)?);
        let dc = if method.starts_with("stats.") {
            self.0.stats_dc.load(Ordering::Relaxed)
        } else {
            0
        };
        let permit = self.0.floodgate.admit(method)?;
        let result = if dc > 0 {
            self.authorize_dc(dc).await?;
            self.0.client.invoke_in_dc(dc, &request).await
        } else {
            self.0.client.invoke(&request).await
        };
        let result = match result {
            Err(InvocationError::Rpc(error))
                if matches!(
                    error.name.as_str(),
                    "STATS_MIGRATE" | "USER_MIGRATE" | "NETWORK_MIGRATE"
                ) =>
            {
                let dc = i32::try_from(
                    error
                        .value
                        .context("Migration did not specify a datacenter")?,
                )?;
                if !(1..=5).contains(&dc) {
                    bail!("Telegram requested an unknown datacenter");
                }
                if method.starts_with("stats.") {
                    self.0.stats_dc.store(dc, Ordering::Relaxed);
                }
                self.authorize_dc(dc).await?;
                self.0.client.invoke_in_dc(dc, &request).await
            }
            result => result,
        };
        permit.finish(&result);
        let bytes = result.map_err(|error| match error {
            InvocationError::Rpc(rpc) => floodgate::rpc_error(rpc),
            error => {
                // Static event per variant: raw error text may carry endpoints or payload detail.
                log_transport_error(&error);
                anyhow::anyhow!(
                    "Telegram transport failed; operation outcome may be unknown and was not retried"
                )
            }
        })?;
        let result = Schema::global().decode_response(method, &params, &bytes.0)?;
        peers::cache_rpc_outcome(self.0.session.as_ref(), result).await
    }
}
#[async_trait]
impl Telegram for Native {
    fn supports_saved_messages_approval(&self) -> bool {
        true
    }
    fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::SeqCst)
    }
    async fn close_connection(&self) -> Result<()> {
        self.stop_workers().await?;
        self.0.session.check_health().context(
            "Account recovery refused after uncertain session persistence; inspect the saved state before explicit repair",
        )
    }
    async fn invoke(&self, method: &str, params: Value) -> Result<Value> {
        let result = match method {
            "local.accounts" => accounts_snapshot(),
            "local.session_health" => {
                self.0.session.check_health()?;
                let requested = params["config_key"]
                    .as_str()
                    .zip(params["config_digest"].as_str());
                let current = self
                    .0
                    .source
                    .as_ref()
                    .map(|(key, digest)| (key.as_str(), digest.as_str()));
                if requested != current {
                    return Ok(
                        json!({"status":"unknown","account":self.0.label,"reason":"Requested configuration is not owned by this live session"}),
                    );
                }
                let authorized = self.0.client.is_authorized().await?;
                let user_id = if authorized {
                    Some(
                        self.0
                            .client
                            .get_me()
                            .await?
                            .id()
                            .bare_id_unchecked()
                            .to_string(),
                    )
                } else {
                    None
                };
                Ok(
                    json!({"account":self.0.label,"authorized":authorized,"user_id":user_id,"connected":true,"config_key":current.map(|s|s.0),"config_digest":current.map(|s|s.1)}),
                )
            }
            "local.connection_route" => Ok(self.0.route.metadata()),
            _ if let Some(secret) = method.strip_prefix("local.secret.") => {
                self.0.session.check_health()?;
                if self.0.secret.is_none() && secret == "get_secret_backend_status" {
                    Ok(
                        json!({"account":self.0.label,"mode":null,"ready":false,"durable_ingress":false,"auto_save_folder":null,"custody_upgrade":crate::secret::CustodyUpgrade::NotApplicable.json()}),
                    )
                } else if self.0.secret.is_none() && secret == "check_secret_custody" {
                    Ok(
                        json!({"account":self.0.label,"mode":null,"paused_chats":[],"custody_upgrade":crate::secret::CustodyUpgrade::NotApplicable.json()}),
                    )
                } else {
                    self.secret_runtime()?.call(self, secret, params).await
                }
            }
            _ => self.invoke_raw(method, params).await,
        };
        if method != "account.updateStatus" {
            self.restore_ghost().await;
        }
        result
    }
    async fn resolve_peer(&self, input: &Value) -> Result<Value> {
        self.0.session.check_health()?;
        let result = self.resolve(input).await;
        self.restore_ghost().await;
        result
    }
    async fn upload(&self, path: &Path) -> Result<Value> {
        self.0.session.check_health()?;
        let result = self.upload_file(path).await;
        self.restore_ghost().await;
        result
    }
    async fn download(&self, location: Value, destination: &Path, max_bytes: u64) -> Result<Value> {
        self.0.session.check_health()?;
        let result = self.download_file(location, destination, max_bytes).await;
        self.restore_ghost().await;
        result
    }
    async fn download_memory(&self, location: Value, max_bytes: u64) -> Result<Vec<u8>> {
        self.0.session.check_health()?;
        let result = self.download_in_memory(location, max_bytes).await;
        self.restore_ghost().await;
        result
    }
    fn clone_handle(&self) -> Option<Arc<dyn Telegram>> {
        Some(Arc::new(self.clone()))
    }
    fn cache_key(&self) -> Option<String> {
        Some(format!("{}:{:032x}", self.0.label, self.0.nonce))
    }
    fn alias_matches(&self, query: &str) -> Result<Value> {
        self.0.state.alias_matches(&self.0.label, query)
    }
}
pub fn parse_text(text: &str, mode: Option<&str>) -> Result<(String, Vec<Value>)> {
    let (text, entities) = match mode.unwrap_or("plain").to_ascii_lowercase().as_str() {
        "plain" | "none" | "" => (text.to_owned(), Vec::new()),
        "markdown" | "md" => grammers_client::parsers::parse_markdown_message(text),
        "html" => grammers_client::parsers::parse_html_message(text),
        _ => bail!("parse_mode must be plain, markdown or html"),
    };
    Ok((
        text,
        entities
            .into_iter()
            .map(|entity| Schema::global().decode("MessageEntity", &entity.to_bytes()))
            .collect::<Result<_>>()?,
    ))
}
pub async fn login(label: &str) -> Result<()> {
    login_transaction(label, Path::new(".env"), None, None, None).await?;
    Ok(())
}
pub async fn login_transaction(
    label: &str,
    env_file: &Path,
    replace_key: Option<&str>,
    expected_config_digest: Option<&str>,
    expected_user_id: Option<i64>,
) -> Result<Value> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("Login requires a genuine interactive terminal");
    }
    let transaction = crate::account_manager::begin_login(
        State::global()?,
        label,
        env_file,
        replace_key,
        expected_config_digest,
        expected_user_id,
    )?;
    let snapshot = crate::account_manager::read_config(env_file)?;
    let hash = snapshot
        .values
        .get("TELEGRAM_API_HASH")
        .context("TELEGRAM_API_HASH is required; obtain it from my.telegram.org/apps")?;
    let native = Native::open_snapshot(
        State::global()?,
        transaction.stage_label(),
        label,
        &snapshot,
        true,
    )
    .await?;
    let phone = prompt("Phone number (international format): ")?;
    native.0.session.check_health()?;
    let token = native
        .0
        .client
        .request_login_code(&phone, hash)
        .await
        .context("Could not request login code")?;
    let password_token = retry_auth(
        async || {
            let code = prompt("Telegram login code: ")?;
            if code.is_empty() {
                eprintln!("No code entered; nothing was submitted.");
                return Ok(None);
            }
            native.0.session.check_health()?;
            match native.0.client.sign_in(&token, &code).await {
                Ok(_) => Ok(Some(None)),
                Err(SignInError::PasswordRequired(token)) => Ok(Some(Some(token))),
                Err(SignInError::InvalidCode) => {
                    eprintln!("Telegram rejected that code. Check the newest message and try again.");
                    Ok(None)
                }
                Err(SignInError::SignUpRequired) => {
                    bail!("Create the account in an official Telegram client before logging in here")
                }
                Err(_) => bail!("Telegram sign-in could not be completed; no session was saved"),
            }
        },
        "Telegram login was not accepted after three attempts; start a new login if the code expired",
    )
    .await?;
    if password_token.is_some() {
        let mut challenge = password_token;
        retry_auth(
            async || {
                let password = rpassword::prompt_password("Two-step verification password: ")?;
                if password.is_empty() {
                    eprintln!("No password entered; nothing was submitted.");
                    return Ok(None);
                }
                native.0.session.check_health()?;
                let token = challenge
                    .take()
                    .context("Two-step verification challenge is missing")?;
                match native.0.client.check_password(token, password).await {
                    Ok(_) => Ok(Some(())),
                    Err(SignInError::InvalidPassword(token)) => {
                        challenge = Some(token);
                        eprintln!("Telegram rejected that password. Try again.");
                        Ok(None)
                    }
                    Err(_) => bail!("Telegram two-step verification could not be completed"),
                }
            },
            "Telegram two-step verification was not accepted after three attempts",
        )
        .await?;
    }
    native.0.session.check_health()?;
    anyhow::ensure!(
        native
            .0
            .client
            .is_authorized()
            .await
            .context("Could not verify Telegram authorization")?,
        "Telegram has not authorized this session; nothing was saved"
    );
    let id = native
        .0
        .client
        .get_me()
        .await
        .context("Could not verify the authorized account identity")?
        .id()
        .bare_id_unchecked();
    native.shutdown().await?;
    let result = transaction.commit(id)?;
    eprintln!("Account authorized; the native session was saved privately");
    Ok(result)
}
async fn retry_auth<T>(
    mut attempt: impl AsyncFnMut() -> Result<Option<T>>,
    exhausted: &str,
) -> Result<T> {
    for _ in 0..3 {
        if let Some(result) = attempt().await? {
            return Ok(result);
        }
    }
    bail!("{exhausted}")
}

fn log_transport_error(error: &InvocationError) {
    match error {
        InvocationError::Rpc(_) => tracing::warn!("Telegram RPC request failed"),
        InvocationError::Io(_) => tracing::warn!("Telegram transport I/O failed"),
        InvocationError::Transport(_) => tracing::warn!("Telegram transport protocol failed"),
        InvocationError::Deserialize(_) => {
            tracing::warn!("Telegram response deserialization failed")
        }
        InvocationError::Session(_) => tracing::warn!("Telegram session state failed"),
        InvocationError::Authentication(_) => {
            tracing::warn!("Telegram transport authentication failed")
        }
        InvocationError::Dropped(_) => tracing::warn!("Telegram transport sender pool dropped"),
        InvocationError::InvalidDc => tracing::warn!("Telegram transport datacenter is invalid"),
    }
}

fn prompt(message: &str) -> Result<String> {
    eprint!("{message}");
    std::io::stderr().flush()?;
    let mut value = String::new();
    if std::io::stdin().read_line(&mut value)? == 0 {
        bail!("Login input closed; no session was saved");
    }
    Ok(value.trim().to_owned())
}

#[cfg(test)]
#[path = "../tests/unit/backend_login.rs"]
mod login_tests;
