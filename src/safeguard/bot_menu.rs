//! Owner-only views and revocation for the existing approval store.
use super::{chat_target, unix_seconds};
use crate::state::State;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::bot::language::{Language, bidi};

const MENU: &[(&str, &str, &str)] = &[
    (
        "pending",
        "Show pending requests",
        "نمایش درخواست‌های در انتظار تأیید",
    ),
    (
        "always",
        "List or revoke permanent chat approvals",
        "نمایش یا لغو مجوزهای دائمی گفتگو",
    ),
    (
        "reset_always",
        "Remove all permanent chat approvals",
        "حذف همهٔ مجوزهای دائمی گفتگو",
    ),
    (
        "folders",
        "List or revoke recorded folder grants",
        "نمایش یا لغو مجوزهای پوشه‌ها",
    ),
    (
        "status",
        "Show approval counts",
        "نمایش تعداد درخواست‌ها و مجوزها",
    ),
    (
        "bypass",
        "View or change temporary automatic approval",
        "نمایش یا تغییر تنظیمات تأیید خودکار",
    ),
    (
        "accounts",
        "Show configured Telegram accounts",
        "نمایش حساب‌های تلگرام",
    ),
    (
        "language",
        "Choose the language for this chat",
        "انتخاب زبان این گفتگو",
    ),
    (
        "help",
        "Show approval bot commands",
        "نمایش دستورهای ربات تأیید",
    ),
];

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum View {
    Help,
    Pending,
    Always(usize),
    Folders(usize),
    Reset,
    Status,
    Bypass,
    Instructions,
    Accounts,
    Language,
    InvalidBypass,
    BypassSaveFailed,
    LanguageSaveFailed,
}

const PAGE_SIZE: usize = 8;

pub(super) fn html(text: &str, limit: usize) -> String {
    let mut output = String::new();
    for ch in text.chars().take(limit) {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            ch if ch.is_control()
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                output.push(' ')
            }
            _ => output.push(ch),
        }
    }
    output
}

pub(super) fn prompt_text(
    code: &str,
    tool: &str,
    args: &Value,
    reasons: &[String],
    token: &str,
    details: &str,
    lang: Language,
) -> String {
    let field = |text: &str, limit| html(&text.replace(token, "[REDACTED]"), limit);
    let account = field(args["account"].as_str().unwrap_or("default"), 64);
    let target = field(
        &chat_target(args).map(Value::to_string).unwrap_or_else(|| {
            lang.pick("No specific chat", "گفتگوی مشخصی ندارد")
                .to_owned()
        }),
        120,
    );
    let arguments = super::approval_details::prompt_summary(args);
    let summary = field(&arguments, 1400);
    let truncation = if arguments.chars().nth(1400).is_some() {
        lang.pick(
            "\n(Arguments abbreviated. Use the owner terminal to review the full request.)",
            "\n(ورودی‌ها خلاصه شده‌اند. برای دیدن درخواست کامل، ترمینال مالک را باز کنید.)",
        )
    } else {
        ""
    };
    let details = if details.is_empty() {
        String::new()
    } else {
        format!("\n\n<pre>{}</pre>", field(details, 600))
    };
    let tool = field(tool, 100);
    let reasons = field(&reasons.join(", "), 280);
    let code = field(code, 16);
    let prompt = match lang {
        Language::English => format!(
            "🔐 <b>Numera Telegram mcp approval</b>\nAccount: <code>{account}</code>\nTool: <code>{tool}</code>\nTarget: <code>{target}</code>\nReasons: {reasons}\nRequest: <code>{code}</code>\n\n<pre>{summary}</pre>{truncation}{details}"
        ),
        Language::Persian => format!(
            "🔐 <b>تأیید درخواست Numera Telegram mcp</b>\nحساب: <code>{account}</code>\nابزار: <code>{tool}</code>\nمقصد: <code>{target}</code>\nدلیل درخواست تأیید: {reasons}\nشناسهٔ درخواست: <code>{code}</code>\n\n<pre>{summary}</pre>{truncation}{details}"
        ),
    };
    bidi(&prompt)
}

pub(super) fn commands(lang: Language, owner: Option<i64>) -> Value {
    let scope = owner.map_or_else(
        || json!({"type":"all_private_chats"}),
        |id| json!({"type":"chat","chat_id":id}),
    );
    let commands: Vec<_> = MENU
        .iter()
        .map(|(name, en, fa)| json!({"command":name,"description":bidi(lang.pick(en, fa))}))
        .collect();
    json!({"commands":commands,"scope":scope})
}

fn pending(state: &State) -> Result<Vec<Value>> {
    let requests = state.read_json("approval-pending.json", json!({}))?;
    let now = unix_seconds();
    Ok(requests
        .as_object()
        .context("Approval request record is invalid")?
        .values()
        .filter(|entry| {
            entry["expires"]
                .as_u64()
                .is_some_and(|expires| expires >= now)
        })
        .cloned()
        .collect())
}

pub(super) fn parse_command<'a>(
    input: &'a str,
    username: &str,
) -> Option<(&'a str, std::str::SplitWhitespace<'a>)> {
    let mut words = input.split_whitespace();
    let command = words.next()?.strip_prefix('/')?;
    if let Some((name, target)) = command.split_once('@') {
        return target
            .eq_ignore_ascii_case(username)
            .then_some((name, words));
    }
    Some((command, words))
}

pub(super) fn command(
    state: &State,
    name: &str,
    mut args: std::str::SplitWhitespace<'_>,
    owner: i64,
) -> Option<View> {
    if name == "bypass" {
        let input = args
            .next()
            .map(|first| if args.next().is_none() { first } else { "" });
        return Some(super::bot_bypass::command(state, input, owner));
    }
    if name == "accounts" {
        return args.next().is_none().then_some(View::Accounts);
    }
    let page = args.next().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    Some(match name {
        "help" | "start" => View::Help,
        "pending" => View::Pending,
        "always" => View::Always(page),
        "folders" => View::Folders(page),
        "reset_always" => View::Reset,
        "status" => View::Status,
        _ => return None,
    })
}

impl View {
    /// Rendering a previously shown screen must never replay its command.
    pub(super) fn render(
        self,
        state: &State,
        token: &str,
        observed: &std::collections::BTreeMap<String, super::channels::ChannelAvailability>,
        lang: Language,
    ) -> Value {
        let field = |value: &str, limit| html(&value.replace(token, "[REDACTED]"), limit);
        let no_chat = lang.pick("No specific chat", "گفتگوی مشخصی ندارد");
        let unreadable_pending = lang.pick(
            "The pending approval store is unreadable.",
            "فهرست درخواست‌های در انتظار تأیید باز نشد.",
        );
        match self {
            Self::Help => {
                let header = lang.pick(
                    "🤖 <b>Approval bot commands</b>",
                    "🤖 <b>دستورهای ربات تأیید</b>",
                );
                let lines = MENU
                    .iter()
                    .map(|(name, en, fa)| match lang {
                        Language::English => format!("/{name} - {en}"),
                        Language::Persian => format!("{fa}: /{name}"),
                    })
                    .collect::<Vec<_>>();
                text(&format!("{header}\n{}", lines.join("\n")))
            }
            Self::Pending => match pending(state) {
                Ok(rows) if rows.is_empty() => text(lang.pick(
                    "📭 No pending approval requests.",
                    "📭 درخواستی در انتظار تأیید نیست.",
                )),
                Ok(rows) => {
                    let heading = lang.pick("Pending requests", "درخواست‌های در انتظار تأیید");
                    let mut body = format!("⏳ <b>{heading} ({})</b>", lang.number(rows.len()));
                    for row in rows.iter().take(PAGE_SIZE) {
                        let args = &row["arguments"];
                        let account = field(args["account"].as_str().unwrap_or("default"), 64);
                        let tool = field(
                            row["tool"]
                                .as_str()
                                .unwrap_or(lang.pick("Unknown tool", "ابزار ناشناس")),
                            100,
                        );
                        let chat = chat_target(args)
                            .map_or_else(|| no_chat.to_owned(), |v| field(&v.to_string(), 120));
                        body.push_str(&format!("\n• {account}: <code>{tool}</code> ({chat})"));
                    }
                    if rows.len() > PAGE_SIZE {
                        body.push_str(lang.pick("\nUse the original prompts or the owner terminal to review individual requests.", "\nبرای بررسی هر درخواست، پیام اصلی یا ترمینال مالک را باز کنید."));
                    }
                    text(&body)
                }
                Err(_) => text(unreadable_pending),
            },
            Self::Always(page) | Self::Folders(page) => grant_list(state, self, page, token, lang),
            Self::Reset => json!({
                "text":lang.pick("⚠️ Remove every permanent chat approval? This does not change folder grants.", "⚠️ همهٔ مجوزهای دائمی گفتگو حذف شوند؟ مجوز پوشه‌ها تغییری نمی‌کند."),
                "reply_markup":{"inline_keyboard":[[{"text":lang.pick("🗑️ Remove all chat approvals","🗑️ حذف همهٔ مجوزهای گفتگو"),"callback_data":"mn:ra:y"},{"text":lang.pick("↩️ Cancel","↩️ انصراف"),"callback_data":"mn:ra:n"}]]}
            }),
            Self::Status => {
                let grants = state.always_approvals();
                if !grants["error"].is_null() {
                    text(unreadable_grants(lang))
                } else if let Ok(pending) = pending(state) {
                    let title = lang.pick("Approval status", "وضعیت تأییدها");
                    let requests = lang.pick("Pending requests", "درخواست‌های در انتظار تأیید");
                    let chats = lang.pick("Permanent chat approvals", "مجوزهای دائمی گفتگو");
                    let folders = lang.pick("Recorded folder grants", "مجوزهای ثبت‌شدهٔ پوشه‌ها");
                    text(&format!(
                        "📊 <b>{title}</b>\n⏳ {requests}: {}\n♾️ {chats}: {}\n📁 {folders}: {}",
                        lang.number(pending.len()),
                        lang.number(rows(&grants, "grants").len()),
                        lang.number(rows(&grants, "folders").len())
                    ))
                } else {
                    text(unreadable_pending)
                }
            }
            Self::Bypass => super::bot_bypass::menu(state, lang),
            Self::Instructions => super::bot_bypass::instructions(lang),
            Self::Accounts => super::bot_bypass::accounts(observed, lang),
            Self::Language => {
                json!({"text":lang.pick("This chat uses English. Choose a language.", "زبان این گفتگو فارسی است. زبان دلخواهتان را انتخاب کنید."),"reply_markup":{"inline_keyboard":[[{"text":"English","callback_data":"mn:lang:en"},{"text":"فارسی","callback_data":"mn:lang:fa"}]]}})
            }
            Self::InvalidBypass | Self::BypassSaveFailed => json!({"text":self.bypass_error(lang)}),
            Self::LanguageSaveFailed => text(lang.pick(
                "Could not save the language. Try /language again.",
                "زبان ذخیره نشد. دوباره /language را بفرستید.",
            )),
        }
    }

    pub(super) fn bypass_error(self, lang: Language) -> &'static str {
        match self {
            Self::BypassSaveFailed => lang.pick(
                "⚠️ Could not save bypass state. Check /bypass before relying on it.",
                "⚠️ تنظیمات تأیید خودکار ذخیره نشد. وضعیت را با /bypass بررسی کنید.",
            ),
            _ => lang.pick(
                "⚠️ Invalid bypass duration. Use /bypass to see valid options.",
                "⚠️ مدت واردشده معتبر نیست. گزینه‌ها را با /bypass ببینید.",
            ),
        }
    }
}

fn unreadable_grants(lang: Language) -> &'static str {
    lang.pick(
        "The permanent approval store is unreadable.",
        "فهرست مجوزهای دائمی باز نشد.",
    )
}

fn text(body: &str) -> Value {
    json!({"text":body,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}})
}

fn rows<'a>(store: &'a Value, key: &str) -> &'a [Value] {
    store[key].as_array().map_or(&[], Vec::as_slice)
}

fn grant_list(state: &State, view: View, page: usize, token: &str, lang: Language) -> Value {
    let (key, kind, command, label) = if matches!(view, View::Always(_)) {
        (
            "grants",
            "a",
            "always",
            lang.pick("Permanent chat approvals", "مجوزهای دائمی گفتگو"),
        )
    } else {
        (
            "folders",
            "f",
            "folders",
            lang.pick("Recorded folder grants", "مجوزهای ثبت‌شدهٔ پوشه‌ها"),
        )
    };
    let store = state.always_approvals();
    if !store["error"].is_null() {
        return text(unreadable_grants(lang));
    }
    let entries = rows(&store, key);
    if entries.is_empty() {
        return text(&format!(
            "📭 {label}: {}",
            lang.pick("none.", "موردی نیست.")
        ));
    }
    let pages = entries.len().div_ceil(PAGE_SIZE);
    let page = page.clamp(1, pages);
    let start = (page - 1) * PAGE_SIZE;
    let mut body = format!(
        "<b>{label}</b> ({} {} {} {})",
        lang.pick("page", "صفحهٔ"),
        lang.number(page),
        lang.pick("of", "از"),
        lang.number(pages)
    );
    let mut buttons = Vec::new();
    for (index, row) in entries.iter().skip(start).take(PAGE_SIZE).enumerate() {
        let number = start + index + 1;
        let display = if kind == "a" {
            format!(
                "{}: {} {} {}",
                row[0].as_str().unwrap_or(""),
                row[1].as_str().unwrap_or(""),
                lang.pick("in", "در"),
                row[2].as_str().unwrap_or("")
            )
        } else if let Some(path) = row.as_str() {
            path.to_owned()
        } else {
            continue;
        };
        let number = lang.number(number);
        body.push_str(&format!(
            "\n{number}. <code>{}</code>",
            html(&display.replace(token, "[REDACTED]"), 180)
        ));
        buttons.push([json!({"text":format!("{} {number}", lang.pick("🗑️ Revoke", "🗑️ لغو مجوز")), "callback_data":format!("mn:rm:{kind}:{}", row_key(row))})]);
    }
    if page < pages {
        body.push_str(&format!(
            "\n➡️ {}: /{command} {}",
            lang.pick("Next page", "صفحهٔ بعد"),
            page + 1
        ));
    }
    let mut body = text(&body);
    body["reply_markup"] = json!({"inline_keyboard":buttons});
    body
}

fn row_key(row: &Value) -> String {
    crate::lowercase_hex(&Sha256::digest(row.to_string().as_bytes())[..16])
}

pub(super) fn callback(state: &State, data: &str, lang: Language) -> Result<&'static str> {
    let (key, target) = match data {
        "mn:ra:n" => return Ok(lang.pick("↩️ Cancelled", "↩️ لغو شد")),
        "mn:ra:y" => ("grants", None),
        _ => match data
            .strip_prefix("mn:rm:")
            .and_then(|body| body.split_once(':'))
        {
            Some(("a", id)) => ("grants", Some(id)),
            Some(("f", id)) => ("folders", Some(id)),
            _ => return Ok(lang.pick("Unknown action", "این گزینه شناخته نشد")),
        },
    };
    let removed = state.update_json(
        "always-approvals.json",
        json!({"grants":[],"folders":[]}),
        |store| {
            let rows = store
                .get_mut(key)
                .and_then(Value::as_array_mut)
                .context("Permanent approval store is invalid")?;
            let before = rows.len();
            rows.retain(|row| target.is_some_and(|id| row_key(row) != id));
            Ok(rows.len() != before)
        },
    )?;
    Ok(if removed {
        lang.pick("🗑️ Approval removed", "🗑️ مجوز حذف شد")
    } else {
        lang.pick("No matching approval", "مجوزی با این مشخصات پیدا نشد")
    })
}
