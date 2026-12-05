use super::{
    bot::language::Language,
    bot_menu::View,
    bypass::{BypassPreset, BypassState},
    unix_time,
};
use crate::state::State;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

const INSTRUCTIONS: &str = "✏️ Send /bypass 2h30m or /bypass 90m to set a custom time. Send /bypass off to restore prompts.";

#[derive(Default)]
pub(super) struct OwnerMenus(HashMap<i64, (i64, BTreeSet<String>)>);

impl OwnerMenus {
    pub(super) fn record(&mut self, owner: i64, message_id: i64, body: &Value) {
        let Some(rows) = body["reply_markup"]["inline_keyboard"].as_array() else {
            return;
        };
        let callbacks = rows
            .iter()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|button| button["callback_data"].as_str())
            .filter(|data| valid_callback(data))
            .map(str::to_owned)
            .collect();
        self.0.insert(owner, (message_id, callbacks));
    }

    pub(super) fn bound_callbacks(&self, owner: i64, message_id: i64) -> Option<&BTreeSet<String>> {
        self.0
            .get(&owner)
            .and_then(|(id, callbacks)| (*id == message_id).then_some(callbacks))
    }

    pub(super) fn consume(&mut self, owner: i64, message_id: i64, data: &str) -> bool {
        if self
            .0
            .get(&owner)
            .is_some_and(|(id, allowed)| *id == message_id && allowed.contains(data))
        {
            self.0.remove(&owner);
            return true;
        }
        false
    }
}

pub(super) fn valid_callback(data: &str) -> bool {
    (1..=64).contains(&data.len()) && data.is_ascii()
}

/// Render the same bypass state for each owner chat.
fn status_html(bypass: BypassState, now: f64, lang: Language) -> String {
    let blocked = lang.pick(
        "🛡️ Protected actions remain blocked.",
        "🛡️ عملیات محافظت‌شده همچنان مسدود است.",
    );
    let on = lang.pick(
        "🔓 Bypass mode: <b>ON</b>",
        "🔓 تأیید خودکار <b>روشن</b> است.",
    );
    match bypass.effective(now) {
        BypassState::Off => format!(
            "{}\n{blocked}",
            lang.pick(
                "🔒 Bypass mode: <b>OFF</b>",
                "🔒 تأیید خودکار <b>خاموش</b> است."
            )
        ),
        BypassState::Indefinite { .. } => {
            format!(
                "{on}\n{}\n{blocked}",
                lang.pick("♾️ Until you turn it off.", "♾️ تا وقتی خاموشش کنید.")
            )
        }
        BypassState::Timed {
            expires_at_unix, ..
        } => {
            let left = ((expires_at_unix - now).max(0.0).ceil() as u64).div_ceil(60) * 60;
            let span = match lang {
                Language::English => format!("For {}.", super::bypass::span(left)),
                Language::Persian => {
                    let hours = if left >= 8 * 86_400 {
                        (left % 86_400) / 3_600
                    } else {
                        left / 3_600
                    };
                    let days = if left >= 8 * 86_400 {
                        format!("{} روز و ", lang.number(left / 86_400))
                    } else {
                        String::new()
                    };
                    format!(
                        "{days}{} ساعت و {} دقیقه مانده است.",
                        lang.number(hours),
                        lang.number(left % 3_600 / 60)
                    )
                }
            };
            format!("{on}\n⏳ {span}\n{blocked}")
        }
    }
}

pub(super) fn menu(state: &State, lang: Language) -> Value {
    let now = unix_time();
    let status = status_html(BypassState::read(state, now), now, lang);
    let labels = [
        ("⏱️ 1 hour", "⏱️ ۱ ساعت"),
        ("⏱️ 6 hours", "⏱️ ۶ ساعت"),
        ("📅 1 day", "📅 ۱ روز"),
        ("📅 7 days", "📅 ۷ روز"),
        ("🗓️ 30 days", "🗓️ ۳۰ روز"),
        ("♾️ Until I turn it off", "♾️ تا وقتی خاموشش کنم"),
        ("✏️ Custom time", "✏️ مدت دلخواه"),
        ("🔒 Turn bypass off", "🔒 خاموش کردن تأیید خودکار"),
    ];
    let buttons: Vec<_> = BypassPreset::MENU.iter().zip(labels)
        .map(|((key, _), (en, fa))| json!({"text":lang.pick(en, fa),"callback_data":format!("mn:bp:{key}")}))
        .collect();
    json!({"text":status, "parse_mode":"HTML", "reply_markup":{"inline_keyboard":[&buttons[..3], &buttons[3..5], [&buttons[6]], [&buttons[5]], [&buttons[7]]]}})
}

/// Custom time opens the instructions without changing the saved setting.
pub(super) fn apply(state: &State, preset: BypassPreset, owner: i64) -> Result<bool, View> {
    match preset.state(unix_time(), owner) {
        Ok(Some(next)) => next
            .write(state)
            .map(|()| true)
            .map_err(|_| View::BypassSaveFailed),
        Ok(None) => Ok(false),
        Err(_) => Err(View::InvalidBypass),
    }
}

pub(super) fn instructions(lang: Language) -> Value {
    json!({"text":lang.pick(INSTRUCTIONS, "✏️ برای تعیین مدت، /bypass 2h30m یا /bypass 90m را بفرستید. برای برگشت به تأیید دستی، /bypass off را بفرستید.")})
}

pub(super) fn command(state: &State, input: Option<&str>, owner: i64) -> View {
    let Some(input) = input else {
        return View::Bypass;
    };
    match BypassPreset::parse(input)
        .map_err(|_| View::InvalidBypass)
        .and_then(|preset| apply(state, preset, owner))
    {
        Ok(true) => View::Bypass,
        Ok(false) => View::Instructions,
        Err(error) => error,
    }
}

pub(super) fn accounts(
    observed: &std::collections::BTreeMap<String, super::channels::ChannelAvailability>,
    lang: Language,
) -> Value {
    use super::channels::ChannelAvailability::{Available, Unavailable};
    let text = match crate::backend::account_labels() {
        Ok(labels) if labels.is_empty() => lang
            .pick(
                "👤 No Telegram accounts are configured.",
                "👤 هنوز حساب تلگرامی تنظیم نشده است.",
            )
            .to_owned(),
        Ok(labels) => {
            let rows = labels
                .iter()
                .take(48)
                .map(|label| {
                    let health = match observed.get(label) {
                        Some(Available) => lang.pick("🟢 connected", "🟢 متصل"),
                        Some(Unavailable) => lang.pick("🔴 unavailable", "🔴 در دسترس نیست"),
                        _ => lang.pick("⚪ unknown", "⚪ نامشخص"),
                    };
                    format!(
                        "<code>{}</code>: {health}",
                        super::bot_menu::html(label, 64)
                    )
                })
                .collect::<Vec<_>>();
            let remainder = if labels.len() > rows.len() {
                format!(
                    "\n{} {}",
                    lang.number(labels.len() - rows.len()),
                    lang.pick("more configured accounts", "حساب تنظیم‌شدهٔ دیگر")
                )
            } else {
                String::new()
            };
            format!(
                "👥 <b>{}</b>\n{}{remainder}",
                lang.pick("Telegram accounts", "حساب‌های تلگرام"),
                rows.join("\n")
            )
        }
        Err(_) => lang
            .pick(
                "⚠️ Configured Telegram accounts could not be read.",
                "⚠️ فهرست حساب‌های تلگرام باز نشد.",
            )
            .to_owned(),
    };
    json!({"text":text,"parse_mode":"HTML","reply_markup":{"inline_keyboard":[[{"text":lang.pick("🔄 Refresh accounts","🔄 به‌روزرسانی حساب‌ها"),"callback_data":"mn:ac"}]]}})
}
