//! Display preferences for private owner chats. Approval bindings live separately.
use super::{ApprovalBot, Duration, Instant, join_all};
use crate::{
    safeguard::bot_menu::{self, View},
    state::State,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};
use tokio::sync::Notify;

const FILE: &str = "approval-bot-languages.json";

#[derive(Debug)]
pub(super) struct MissingMenu;

impl std::fmt::Display for MissingMenu {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The approval bot menu message no longer exists")
    }
}

impl std::error::Error for MissingMenu {}

fn refreshed(result: Result<()>) -> bool {
    result.is_ok() || result.is_err_and(|error| error.is::<MissingMenu>())
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(in crate::safeguard) enum Language {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "fa")]
    Persian,
}

impl Language {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "en" => Some(Self::English),
            "fa" => Some(Self::Persian),
            _ => None,
        }
    }

    fn code(self) -> &'static str {
        self.pick("en", "fa")
    }

    pub(in crate::safeguard) fn pick<'a>(self, english: &'a str, persian: &'a str) -> &'a str {
        match self {
            Self::English => english,
            Self::Persian => persian,
        }
    }

    pub(in crate::safeguard) fn number(self, number: impl std::fmt::Display) -> String {
        let digits = number.to_string();
        if self == Self::English {
            return digits;
        }
        const PERSIAN: [char; 10] = ['۰', '۱', '۲', '۳', '۴', '۵', '۶', '۷', '۸', '۹'];
        digits
            .chars()
            .map(|ch| ch.to_digit(10).map_or(ch, |n| PERSIAN[n as usize]))
            .collect()
    }
}

/// Isolate each Persian line, including labels beside Latin commands or HTML.
pub(in crate::safeguard) fn bidi(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line
                .chars()
                .any(|ch| ('\u{0600}'..='\u{06ff}').contains(&ch))
            {
                format!("\u{200f}\u{2067}{line}\u{2069}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(in crate::safeguard) fn format_menu(mut body: Value) -> Value {
    if let Some(text) = body["text"].as_str() {
        body["text"] = json!(bidi(text));
    }
    if let Some(rows) = body
        .get_mut("reply_markup")
        .and_then(|markup| markup.get_mut("inline_keyboard"))
        .and_then(Value::as_array_mut)
    {
        for button in rows.iter_mut().filter_map(Value::as_array_mut).flatten() {
            if let Some(label) = button["text"].as_str() {
                button["text"] = json!(bidi(label));
            }
        }
    }
    body
}

// Keep display targets only until Telegram confirms the change. Old approval
// messages and single-use callback bindings are never restored from this file.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct PendingViews {
    bot: i64,
    language: Language,
    screen: Option<(i64, View)>,
    picker: Option<i64>,
}

#[derive(Default, Clone, Copy)]
struct Chat {
    language: Language,
    screen: Option<(i64, View)>,
    picker: Option<i64>,
    revision: u64,
    pending: bool,
    saved_views: Option<PendingViews>,
}

pub(super) struct Languages {
    bot: i64,
    chats: Mutex<BTreeMap<i64, Chat>>,
    changed: Notify,
}

impl Languages {
    pub(super) fn load(state: &State, owners: &BTreeSet<i64>, bot: i64) -> Self {
        let mut chats = BTreeMap::new();
        match state.read_json(FILE, json!({})) {
            Ok(saved) => {
                for &owner in owners {
                    let Some(value) = saved.get(owner.to_string()) else {
                        continue;
                    };
                    let saved_views = serde_json::from_value::<PendingViews>(value.clone()).ok();
                    let Some(language) = value
                        .as_str()
                        .and_then(Language::parse)
                        .or(saved_views.map(|v| v.language))
                    else {
                        continue;
                    };
                    let targets = saved_views.filter(|v| v.bot == bot);
                    chats.insert(
                        owner,
                        Chat {
                            language,
                            pending: true,
                            saved_views,
                            screen: targets.and_then(|v| v.screen).filter(|(id, _)| *id > 0),
                            picker: targets.and_then(|v| v.picker).filter(|id| *id > 0),
                            ..Default::default()
                        },
                    );
                }
            }
            Err(_) => tracing::warn!("Could not read approval bot language preferences"),
        }
        Self {
            bot,
            chats: Mutex::new(chats),
            changed: Notify::new(),
        }
    }

    pub(super) fn get(&self, owner: i64) -> Language {
        self.chats
            .lock()
            .ok()
            .and_then(|chats| chats.get(&owner).map(|chat| chat.language))
            .unwrap_or_default()
    }

    pub(super) fn save(&self, state: &State, owner: i64, language: Language) -> Result<()> {
        let screens = self
            .chats
            .lock()
            .map_err(|_| anyhow::anyhow!("Approval bot language lock is unavailable"))?
            .get(&owner)
            .copied()
            .unwrap_or_default();
        let saved_views =
            (screens.screen.is_some() || screens.picker.is_some()).then_some(PendingViews {
                bot: self.bot,
                language,
                screen: screens.screen,
                picker: screens.picker,
            });
        let value = saved_views.map_or_else(|| json!(language.code()), |v| json!(v));
        state.update_json(FILE, json!({}), |saved| {
            saved
                .as_object_mut()
                .context("Invalid approval bot language preferences")?
                .insert(owner.to_string(), value);
            Ok(())
        })?;
        let mut chats = self
            .chats
            .lock()
            .map_err(|_| anyhow::anyhow!("Approval bot language lock is unavailable"))?;
        let chat = chats.entry(owner).or_default();
        chat.language = language;
        chat.saved_views = saved_views;
        chat.pending = true;
        chat.revision += 1;
        self.changed.notify_one();
        Ok(())
    }

    fn synced(&self, state: &State, owner: i64, snapshot: Chat) {
        if let Some(views) = snapshot.saved_views {
            let cleared = state.update_json(FILE, json!({}), |saved| {
                let rows = saved
                    .as_object_mut()
                    .context("Invalid approval bot language preferences")?;
                let key = owner.to_string();
                if rows.get(&key) == Some(&json!(views)) {
                    rows.insert(key, json!(snapshot.language.code()));
                }
                Ok(())
            });
            if cleared.is_err() {
                return;
            }
        }
        if let Ok(mut chats) = self.chats.lock()
            && let Some(current) = chats.get_mut(&owner)
            && current.revision == snapshot.revision
        {
            current.pending = false;
            current.saved_views = None;
        }
    }

    pub(super) fn is_picker(&self, owner: i64, message: i64) -> bool {
        self.chats
            .lock()
            .is_ok_and(|chats| chats.get(&owner).and_then(|chat| chat.picker) == Some(message))
    }

    pub(super) fn record(&self, owner: i64, message: i64, view: View, language: Language) {
        if let Ok(mut chats) = self.chats.lock() {
            let chat = chats.entry(owner).or_default();
            if matches!(view, View::Language) {
                chat.picker = Some(message);
            } else {
                chat.screen = Some((message, view));
            }
            if chat.language != language {
                chat.pending = true;
                chat.revision += 1;
                self.changed.notify_one();
            }
        }
    }

    pub(super) fn dismiss(&self, owner: i64, message: i64) {
        if let Ok(mut chats) = self.chats.lock()
            && let Some(chat) = chats.get_mut(&owner)
            && chat.screen.is_some_and(|(id, _)| id == message)
        {
            chat.screen = None;
        }
    }

    pub(super) fn prompt_delivered(&self, owner: i64, shown: Language) {
        if let Ok(mut chats) = self.chats.lock()
            && let Some(chat) = chats.get_mut(&owner)
            && chat.language != shown
        {
            chat.pending = true;
            chat.revision += 1;
            self.changed.notify_one();
        }
    }
}

impl ApprovalBot {
    pub(super) async fn sync_languages(&self) {
        let initial_delay = Duration::from_secs(2);
        let mut delay = initial_delay;
        loop {
            let pending: Vec<_> = self
                .languages
                .chats
                .lock()
                .map(|chats| {
                    chats
                        .iter()
                        .filter(|(_, chat)| chat.pending)
                        .map(|(&owner, &chat)| (owner, chat))
                        .collect()
                })
                .unwrap_or_default();
            if pending.is_empty() {
                self.languages.changed.notified().await;
                delay = initial_delay;
                continue;
            }
            if self.identify().await.is_ok() {
                join_all(pending.into_iter().map(|(owner, chat)| async move {
                    let synced =
                        tokio::time::timeout(Duration::from_secs(8), self.sync_chat(owner, chat))
                            .await;
                    if matches!(synced, Ok(true)) {
                        self.languages.synced(&self.state, owner, chat);
                    }
                }))
                .await;
            }
            tokio::select! {
                () = self.languages.changed.notified() => { delay = initial_delay; },
                () = tokio::time::sleep(delay) => { delay = (delay * 2).min(Duration::from_secs(60)); },
            }
        }
    }

    async fn sync_chat(&self, owner: i64, chat: Chat) -> bool {
        // Register the selected language regardless of Telegram's client locale.
        let commands = self.api(
            "setMyCommands",
            bot_menu::commands(chat.language, Some(owner)),
        );
        let button = self.api(
            "setChatMenuButton",
            json!({"chat_id":owner,"menu_button":{"type":"commands"}}),
        );
        let screens = chat
            .screen
            .into_iter()
            .chain(chat.picker.map(|id| (id, View::Language)));
        let views = join_all(screens.map(|(id, view)| {
            let mut body = self.render_view(view, chat.language);
            if matches!(view, View::Always(_) | View::Folders(_)) {
                // A translation must not arm callbacks missing from the original menu.
                let keyboard = &mut body["reply_markup"]["inline_keyboard"];
                if let Ok(menus) = self.menus.lock()
                    && let Some(bound) = menus.bound_callbacks(owner, id)
                    && let Some(rows) = keyboard.as_array_mut()
                {
                    rows.retain(|row| {
                        row[0]["callback_data"]
                            .as_str()
                            .is_some_and(|data| bound.contains(data))
                    });
                } else {
                    *keyboard = json!([]);
                }
            }
            self.edit_menu(owner, id, body)
        }));
        let (commands, button, views, prompts) = tokio::join!(
            commands,
            button,
            views,
            self.refresh_prompts(owner, chat.language)
        );
        matches!(commands, Ok(Value::Bool(true)))
            && matches!(button, Ok(Value::Bool(true)))
            && views.into_iter().all(refreshed)
            && prompts
    }

    async fn refresh_prompts(&self, owner: i64, language: Language) -> bool {
        let open: Vec<_> = self
            .pending
            .lock()
            .map(|requests| {
                requests
                    .iter()
                    .filter_map(|(code, request)| {
                        if request.reply.is_none() || request.deadline <= Instant::now() {
                            return None;
                        }
                        Some((
                            code.clone(),
                            *request.messages.get(&owner)?,
                            request.always,
                            request.view.clone()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let edits = open.into_iter().map(|(code, id, always, view)| async move {
            if view.finished.get().is_some() {
                return true;
            }
            let edited = self
                .edit_menu(owner, id, view.body(language, &code, always))
                .await;
            // A decision may have closed this prompt during the language edit.
            if let Some(&(outcome, ambiguous)) = view.finished.get()
                && let Some(terminal) = super::request::terminal(outcome, ambiguous, language)
            {
                return refreshed(self.edit_menu(owner, id, terminal).await);
            }
            refreshed(edited)
        });
        join_all(edits).await.into_iter().all(|ok| ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safeguard::sealed::{HIDDEN_REQUEST, SealedStore};
    use std::sync::Arc;

    #[test]
    fn both_prompt_languages_are_sealed_under_one_single_use_code() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = SealedStore::new(Arc::new(State::at(root.path().to_owned(), vec![])?));
        let english = "Review this request";
        let persian = bidi("این درخواست را بررسی کنید");
        store.seal_prompt("abcd1234", [english, &persian])?;
        assert_eq!(store.redact_text(english), HIDDEN_REQUEST);
        assert_eq!(store.redact_text(&persian), HIDDEN_REQUEST);
        assert!(
            store
                .seal_prompt("ABCD1234", ["different", "another"])
                .is_err()
        );
        assert_eq!(store.redact_text("different"), "different");
        Ok(())
    }
}
