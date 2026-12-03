//! Telegram Bot API transport and owner approval requests.
pub(super) mod language;
mod request;

use super::{
    bot_menu::{self, View, prompt_text},
    chat_target, request_fingerprint,
};
use crate::state::State;
use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use language::{Language, Languages, bidi};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OnceCell, oneshot},
    time::Instant,
};
use zeroize::Zeroizing;

pub(super) const DEFAULT_TIMEOUT: u64 = 300;
const API: &str = "https://api.telegram.org";
const POLL_SECONDS: u64 = 20;
const DELIVERY_SECONDS: u64 = 4;

#[derive(Debug)]
struct RejectedRequest;

impl std::fmt::Display for RejectedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Telegram rejected the approval bot request")
    }
}

impl std::error::Error for RejectedRequest {}

pub(super) struct Config {
    token: Zeroizing<String>,
    owners: BTreeSet<i64>,
    pub(super) timeout: Duration,
}

impl Config {
    pub(super) fn from_environment() -> Option<Self> {
        Self::parse(
            std::env::var("TELEGRAM_APPROVAL_BOT_TOKEN").ok()?.trim(),
            std::env::var("TELEGRAM_APPROVAL_OWNER_IDS").ok().as_deref(),
            std::env::var("TELEGRAM_APPROVAL_OWNER_ID").ok().as_deref(),
            std::env::var("TELEGRAM_APPROVAL_TIMEOUT_SECONDS")
                .ok()
                .as_deref(),
        )
    }

    pub(super) fn parse(
        token: &str,
        owners: Option<&str>,
        owner: Option<&str>,
        timeout: Option<&str>,
    ) -> Option<Self> {
        let (id, secret) = token.split_once(':')?;
        token_id(token)?;
        if !id.bytes().all(|byte| byte.is_ascii_digit())
            || secret.is_empty()
            || !secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return None;
        }
        let owners: BTreeSet<_> = owners
            .filter(|value| !value.trim().is_empty())
            .or(owner)?
            .split(',')
            .map(|value| value.trim().parse::<i64>().ok().filter(|id| *id > 0))
            .collect::<Option<_>>()?;
        let timeout = timeout
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(DEFAULT_TIMEOUT)
            .clamp(5, 3600);
        Some(Self {
            token: Zeroizing::new(token.to_owned()),
            owners,
            timeout: Duration::from_secs(timeout),
        })
    }

    pub(super) fn status(&self) -> Value {
        json!(format!("configured ({} owner accounts)", self.owners.len()))
    }
}

pub(super) fn token_id(token: &str) -> Option<i64> {
    token
        .trim()
        .split_once(':')?
        .0
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
}

pub(crate) fn effective_timeout(configured: Option<Duration>) -> Duration {
    configured.unwrap_or(Duration::from_secs(DEFAULT_TIMEOUT))
}

pub(crate) fn status(
    state: &State,
    bot: Option<&ApprovalBot>,
    account: Option<&str>,
    remembered: BTreeMap<String, usize>,
    observed: BTreeMap<String, super::channels::ChannelAvailability>,
) -> Value {
    let config = bot.is_none().then(Config::from_environment).flatten();
    let config = bot.map(|bot| &bot.config).or(config.as_ref());
    super::status_value(state, account, remembered, observed, config)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Approved,
    Denied,
    TimedOut,
    Unavailable,
}

impl From<Outcome> for super::channels::ChannelOutcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Approved => Self::ApprovedOnce,
            Outcome::Denied => Self::Denied,
            Outcome::TimedOut => Self::TimedOut,
            Outcome::Unavailable => Self::Unsupported,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct PromptDeliverySnapshot {
    pub(crate) deadline: Instant,
    pub(crate) acknowledged: HashMap<i64, i64>,
    pub(crate) registered: HashMap<i64, i64>,
    pub(crate) accepting_reply: bool,
    pub(crate) allow_always: bool,
}

struct Pending {
    fingerprint: String,
    deadline: Instant,
    always: bool,
    reply: Option<oneshot::Sender<Outcome>>,
    messages: HashMap<i64, i64>,
    view: Option<Arc<request::PromptView>>,
    #[cfg(test)]
    acknowledged_messages: HashMap<i64, i64>,
}

enum CallbackMenu {
    Edit(View),
    EditOrSend(View),
    Send(View),
}

pub(crate) struct ApprovalBot {
    config: Config,
    state: Arc<State>,
    api: reqwest::Client,
    endpoint: String,
    identity: OnceCell<(i64, String)>,
    pending: Mutex<HashMap<String, Pending>>,
    menus: Mutex<super::bot_bypass::OwnerMenus>,
    languages: Languages,
    accounts: Mutex<BTreeMap<String, super::channels::ChannelAvailability>>,
}

impl ApprovalBot {
    pub(super) fn from_environment(state: Arc<State>) -> Option<Arc<Self>> {
        Self::new(Config::from_environment()?, state, API, true).ok()
    }

    fn new(
        config: Config,
        state: Arc<State>,
        endpoint: &str,
        https_only: bool,
    ) -> Result<Arc<Self>> {
        let api = reqwest::Client::builder()
            .https_only(https_only)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(POLL_SECONDS + 5))
            .build()
            .map_err(|_| anyhow::anyhow!("Could not initialize the approval bot transport"))?;
        let bot_id = token_id(&config.token).context("Invalid approval bot identity")?;
        let languages = Languages::load(&state, &config.owners, bot_id);
        Ok(Arc::new(Self {
            languages,
            config,
            state,
            api,
            endpoint: endpoint.to_owned(),
            identity: OnceCell::new(),
            pending: Mutex::new(HashMap::new()),
            menus: Mutex::default(),
            accounts: Mutex::default(),
        }))
    }

    #[cfg(test)]
    pub(crate) fn for_loopback(
        state: Arc<State>,
        address: std::net::SocketAddr,
        timeout: Duration,
    ) -> Arc<Self> {
        assert!(address.ip().is_loopback());
        let mut config = Config::parse("7:fixture-only", Some("101,202"), None, None).unwrap();
        config.timeout = timeout;
        Self::new(config, state, &format!("http://{address}"), false).unwrap()
    }

    #[cfg(test)]
    fn note_prompt_acknowledgment_for_test(&self, code: &str, owner: i64, message_id: i64) {
        if let Ok(mut pending) = self.pending.lock()
            && let Some(request) = pending.get_mut(code)
        {
            request.acknowledged_messages.insert(owner, message_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn prompt_delivery_for_test(&self, code: &str) -> Option<PromptDeliverySnapshot> {
        let pending = self.pending.lock().ok()?;
        let request = pending.get(code)?;
        Some(PromptDeliverySnapshot {
            deadline: request.deadline,
            acknowledged: request.acknowledged_messages.clone(),
            registered: request.messages.clone(),
            accepting_reply: request.reply.is_some(),
            allow_always: request.always,
        })
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.config.timeout
    }

    pub(super) fn peer_keys(&self) -> impl Iterator<Item = String> + '_ {
        token_id(&self.config.token)
            .into_iter()
            .map(|id| id.to_string())
            .chain(
                self.identity
                    .get()
                    .into_iter()
                    .flat_map(|(id, name)| [id.to_string(), name.clone()]),
            )
    }

    pub(super) fn has_waiter(&self, fingerprint: &str) -> bool {
        self.pending.lock().map_or(true, |pending| {
            pending
                .values()
                .any(|request| request.fingerprint == fingerprint)
        })
    }

    pub(super) fn codes(&self) -> Result<Vec<String>> {
        Ok(self
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Approval bot request lock is unavailable"))?
            .keys()
            .cloned()
            .collect())
    }

    pub(crate) fn start(self: &Arc<Self>) -> tokio_util::sync::DropGuard {
        let bot = Arc::clone(self);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let worker = shutdown.clone();
        tokio::spawn(async move {
            tokio::select! { () = worker.cancelled() => {}, () = bot.poll() => {}, () = bot.sync_languages() => {} }
        });
        shutdown.drop_guard()
    }

    pub(super) async fn api(&self, method: &'static str, body: Value) -> Result<Value> {
        // reqwest errors and Telegram response descriptions may contain the token-bearing URL.
        let failure = || anyhow::anyhow!("Approval bot request failed ({method})");
        let response = self
            .api
            .post(format!(
                "{}/bot{}/{method}",
                self.endpoint,
                self.config.token.as_str()
            ))
            .json(&body)
            .send()
            .await
            .map_err(|_| failure())?;
        let success = response.status().is_success();
        let value: Value = response.json().await.map_err(|_| failure())?;
        // Re-rendering an unchanged menu is a harmless no-op, not a failed edit.
        if method == "editMessageText"
            && value["description"]
                .as_str()
                .is_some_and(|text| text.contains("message is not modified"))
        {
            return Ok(Value::Bool(true));
        }
        if method == "editMessageText"
            && value["error_code"] == 400
            && value["description"]
                .as_str()
                .is_some_and(|text| text.ends_with("message to edit not found"))
        {
            return Err(language::MissingMenu.into());
        }
        ensure!(success, failure());
        if value["ok"] == false {
            return Err(RejectedRequest.into());
        }
        ensure!(value["ok"] == true, failure());
        Ok(value["result"].clone())
    }

    async fn identify(&self) -> Result<()> {
        self.identity
            .get_or_try_init(|| async {
                let me = self.api("getMe", json!({})).await?;
                let id = me["id"]
                    .as_i64()
                    .filter(|id| Some(*id) == token_id(&self.config.token))
                    .context("Approval bot identity did not match its configuration")?;
                let username = me["username"]
                    .as_str()
                    .filter(|name| {
                        !name.is_empty()
                            && name.len() <= 32
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
                    .context("Approval bot identity has no valid username")?;
                ensure!(me["is_bot"] == true, "Approval bot identity is not a bot");
                Ok::<_, anyhow::Error>((id, username.to_ascii_lowercase()))
            })
            .await?;
        Ok(())
    }

    async fn poll(&self) {
        let mut offset: Option<i64> = None;
        let mut commands_registered = false;
        loop {
            if self.identify().await.is_err() {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            if !commands_registered {
                commands_registered = self
                    .api("setMyCommands", bot_menu::commands(Language::English, None))
                    .await
                    .is_ok();
            }
            let mut query =
                json!({"timeout":POLL_SECONDS,"allowed_updates":["message","callback_query"]});
            if let Some(offset) = offset {
                query["offset"] = json!(offset);
            }
            let updates = self.api("getUpdates", query).await;
            match updates.as_ref().ok().and_then(Value::as_array) {
                Some(updates) => {
                    for update in updates {
                        if let Some(next) = update["update_id"]
                            .as_i64()
                            .and_then(|id| id.checked_add(1))
                        {
                            if offset.is_some_and(|old| next <= old) {
                                continue;
                            }
                            offset = Some(next);
                            // Bound the callback answer and its subsequent menu refresh.
                            let _ =
                                tokio::time::timeout(Duration::from_secs(10), self.update(update))
                                    .await;
                        }
                    }
                }
                None => tokio::time::sleep(Duration::from_secs(2)).await,
            }
        }
    }

    async fn update(&self, update: &Value) {
        if let Some(callback) = update.get("callback_query") {
            let from = callback["from"]["id"].as_i64();
            let Some(owner) = from.filter(|owner| self.config.owners.contains(owner)) else {
                return;
            };
            let message = &callback["message"];
            if message["chat"]["id"].as_i64() != Some(owner) || message["chat"]["type"] != "private"
            {
                return;
            }
            let (Some(data), Some(id)) = (callback["data"].as_str(), callback["id"].as_str())
            else {
                return;
            };
            let Some(message_id) = message["message_id"].as_i64().filter(|id| *id > 0) else {
                return;
            };
            if !super::bot_bypass::valid_callback(data) {
                return;
            }
            let lang = self.languages.get(owner);
            let mut menu = None;
            let notice = if let Some((code, action)) = data
                .strip_prefix("ap:")
                .and_then(|body| body.split_once(':'))
            {
                match self.decide(code, action, owner, message_id) {
                    Ok(true) => lang
                        .pick("✅ Decision recorded", "✅ تصمیم ثبت شد")
                        .to_owned(),
                    Ok(false) => lang
                        .pick(
                            "This request is no longer pending",
                            "این درخواست دیگر در انتظار تأیید نیست",
                        )
                        .to_owned(),
                    Err(_) => lang
                        .pick(
                            "⚠️ Could not save decision; no approval was issued",
                            "⚠️ تصمیم ذخیره نشد و مجوزی صادر نشد",
                        )
                        .to_owned(),
                }
            } else if let Some(selected) = data.strip_prefix("mn:lang:").and_then(Language::parse) {
                if !self.languages.is_picker(owner, message_id) {
                    lang.pick(
                        "This menu is outdated. Send /language again.",
                        "این منو قدیمی است. دوباره /language را بفرستید.",
                    )
                    .to_owned()
                } else if self.languages.save(&self.state, owner, selected).is_ok() {
                    selected.pick("Language saved", "زبان ذخیره شد").to_owned()
                } else {
                    lang.pick(
                        "Could not save the language. Try /language again.",
                        "زبان ذخیره نشد. دوباره /language را بفرستید.",
                    )
                    .to_owned()
                }
            } else if let Some(key) = data.strip_prefix("mn:bp:") {
                // Bypass buttons are idempotent owner settings: they stay usable on
                // every click and across restarts, so they skip the single-use menu.
                let (notice, next) = self.bypass_callback(key, owner, lang);
                menu = next;
                notice
            } else if data == "mn:ac" {
                menu = Some(CallbackMenu::EditOrSend(View::Accounts));
                lang.pick(
                    "🔄 Refreshing account list",
                    "🔄 فهرست حساب‌ها در حال به‌روزرسانی است",
                )
                .to_owned()
            } else if data.starts_with("mn:") {
                // Revocations stay single-use so a stale button cannot remove a newer grant.
                let current = self
                    .menus
                    .lock()
                    .is_ok_and(|mut menus| menus.consume(owner, message_id, data));
                if current {
                    self.languages.dismiss(owner, message_id);
                    bot_menu::callback(&self.state, data, lang)
                        .unwrap_or(lang.pick(
                            "⚠️ Could not update approvals",
                            "⚠️ مجوزها به‌روزرسانی نشدند",
                        ))
                        .to_owned()
                } else {
                    lang.pick(
                        "This menu is outdated. Send the command again.",
                        "این منو قدیمی است. دوباره دستور را بفرستید.",
                    )
                    .to_owned()
                }
            } else {
                return;
            };
            let _ = self
                .api(
                    "answerCallbackQuery",
                    json!({"callback_query_id":id,"text":bidi(&notice)}),
                )
                .await;
            // Acknowledge the recorded action before awaiting optional menu delivery.
            if let Some(menu) = menu {
                match menu {
                    CallbackMenu::Edit(view) => {
                        if !self.edit_view(owner, message_id, view).await {
                            tracing::warn!(
                                "Approval bot menu refresh failed after persisting state"
                            );
                        }
                    }
                    CallbackMenu::EditOrSend(view) => {
                        if !self.edit_view(owner, message_id, view).await {
                            self.send_menu(owner, view).await;
                        }
                    }
                    CallbackMenu::Send(view) => self.send_menu(owner, view).await,
                }
            }
        } else if let Some(message) = update.get("message") {
            let from = message["from"]["id"].as_i64();
            let Some(owner) = from.filter(|owner| self.config.owners.contains(owner)) else {
                return;
            };
            if message["chat"]["id"].as_i64() != Some(owner) || message["chat"]["type"] != "private"
            {
                return;
            }
            let Some(command) = message["text"].as_str() else {
                return;
            };
            let username = self
                .identity
                .get()
                .map(|(_, name)| name.as_str())
                .unwrap_or("");
            let Some((name, mut args)) = bot_menu::parse_command(command, username) else {
                return;
            };
            let view = if name == "language" {
                let selected = args
                    .next()
                    .and_then(Language::parse)
                    .filter(|_| args.next().is_none());
                if selected
                    .is_some_and(|lang| self.languages.save(&self.state, owner, lang).is_err())
                {
                    View::LanguageSaveFailed
                } else {
                    View::Language
                }
            } else if let Some(view) = bot_menu::command(&self.state, name, args, owner) {
                view
            } else {
                return;
            };
            self.send_menu(owner, view).await;
        }
    }

    pub(super) fn observed_accounts(
        &self,
    ) -> BTreeMap<String, super::channels::ChannelAvailability> {
        self.accounts
            .lock()
            .map(|rows| rows.clone())
            .unwrap_or_default()
    }

    pub(super) fn observe_account(
        &self,
        account: &str,
        availability: super::channels::ChannelAvailability,
    ) {
        if let Ok(mut rows) = self.accounts.lock() {
            rows.insert(account.to_owned(), availability);
        }
    }

    fn render_view(&self, view: View, lang: Language) -> Value {
        language::format_menu(view.render(
            &self.state,
            &self.config.token,
            &self.observed_accounts(),
            lang,
        ))
    }

    fn bypass_callback(
        &self,
        key: &str,
        owner: i64,
        lang: Language,
    ) -> (String, Option<CallbackMenu>) {
        use super::bypass::BypassPreset;
        let Some((_, preset)) = BypassPreset::MENU
            .iter()
            .find(|(selector, _)| *selector == key)
        else {
            return (
                lang.pick(
                    "This menu is outdated. Send /bypass again.",
                    "این منو قدیمی است. دوباره /bypass را بفرستید.",
                )
                .to_owned(),
                None,
            );
        };
        match super::bot_bypass::apply(&self.state, *preset, owner) {
            Ok(true) => {
                // The state is saved either way; a failed edit only leaves an older view.
                let notice = if *preset == BypassPreset::Off {
                    lang.pick("🔒 Bypass is off", "🔒 تأیید خودکار خاموش است")
                        .to_owned()
                } else {
                    lang.pick("🔓 Bypass is on", "🔓 تأیید خودکار روشن است")
                        .to_owned()
                };
                (notice, Some(CallbackMenu::Edit(View::Bypass)))
            }
            Ok(false) => (
                lang.pick("✏️ Send a custom duration", "✏️ مدت دلخواهتان را بفرستید")
                    .to_owned(),
                Some(CallbackMenu::Send(View::Instructions)),
            ),
            Err(error) => (error.bypass_error(lang).to_owned(), None),
        }
    }

    /// Replace a menu in place with the same chat and message identity.
    async fn edit_menu(&self, owner: i64, message_id: i64, mut body: Value) -> Result<()> {
        body["chat_id"] = json!(owner);
        body["message_id"] = json!(message_id);
        self.api("editMessageText", body).await.map(|_| ())
    }

    async fn edit_view(&self, owner: i64, message: i64, view: View) -> bool {
        let lang = self.languages.get(owner);
        if self
            .edit_menu(owner, message, self.render_view(view, lang))
            .await
            .is_ok()
        {
            self.languages.record(owner, message, view, lang);
            true
        } else {
            false
        }
    }

    async fn send_menu(&self, owner: i64, view: View) {
        let lang = self.languages.get(owner);
        let mut body = self.render_view(view, lang);
        body["chat_id"] = json!(owner);
        if let Ok(result) = self.api("sendMessage", body.clone()).await
            && let Some(id) = result["message_id"].as_i64().filter(|id| *id > 0)
        {
            self.languages.record(owner, id, view, lang);
            if !matches!(view, View::Language)
                && let Ok(mut menus) = self.menus.lock()
            {
                menus.record(owner, id, &body);
            }
        }
    }

    fn decide(&self, code: &str, action: &str, owner: i64, message_id: i64) -> Result<bool> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Approval bot request lock is unavailable"))?;
        let Some(request) = pending.get_mut(code).filter(|request| {
            request.reply.is_some()
                && request.deadline > Instant::now()
                && request.messages.get(&owner) == Some(&message_id)
        }) else {
            return Ok(false);
        };
        let outcome = match action {
            "once" => {
                super::terminal::accept_bot(&self.state, &request.fingerprint, false)?;
                Outcome::Approved
            }
            "always" if request.always => {
                super::terminal::accept_bot(&self.state, &request.fingerprint, true)?;
                Outcome::Approved
            }
            "deny" => {
                self.remove_pending(&request.fingerprint)?;
                Outcome::Denied
            }
            _ => return Ok(false),
        };
        if let Some(reply) = request.reply.take() {
            let _ = reply.send(outcome);
        }
        Ok(true)
    }

    fn remove_pending(&self, fingerprint: &str) -> Result<()> {
        self.state
            .update_json("approval-pending.json", json!({}), |rows| {
                rows.as_object_mut()
                    .context("Approval request record is invalid")?
                    .remove(fingerprint);
                Ok(())
            })
    }

    pub(crate) fn begin(
        self: &Arc<Self>,
        fingerprint: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Option<Request>> {
        ensure!(
            request_fingerprint(tool, args)? == fingerprint,
            "Approval request identity changed"
        );
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Approval bot request lock is unavailable"))?;
        if pending
            .values()
            .any(|request| request.fingerprint == fingerprint)
        {
            return Ok(None);
        }
        let code = loop {
            let code = format!("{:016x}", rand::random::<u64>());
            if !pending.contains_key(&code) {
                break code;
            }
        };
        let (reply, outcome) = oneshot::channel();
        let deadline = Instant::now() + self.config.timeout;
        pending.insert(
            code.clone(),
            Pending {
                fingerprint: fingerprint.to_owned(),
                deadline,
                always: chat_target(args).is_some(),
                reply: Some(reply),
                messages: HashMap::new(),
                view: None,
                #[cfg(test)]
                acknowledged_messages: HashMap::new(),
            },
        );
        Ok(Some(Request {
            bot: Arc::clone(self),
            code,
            deadline,
            outcome,
        }))
    }
}

pub(crate) struct Request {
    bot: Arc<ApprovalBot>,
    code: String,
    deadline: Instant,
    outcome: oneshot::Receiver<Outcome>,
}

fn prompt_buttons(code: &str, always: bool, lang: Language) -> Vec<Value> {
    let mut buttons = vec![
        json!({"text":bidi(lang.pick("✅ Approve once", "✅ تأیید برای یک بار")),"callback_data":format!("ap:{code}:once")}),
    ];
    if always {
        buttons
            .push(json!({"text":bidi(lang.pick("♾️ Always approve", "♾️ تأیید همیشگی")),"callback_data":format!("ap:{code}:always")}));
    }
    buttons.push(json!({"text":bidi(lang.pick("❌ Deny", "❌ رد درخواست")),"callback_data":format!("ap:{code}:deny")}));
    buttons
}
