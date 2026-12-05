use super::*;
use std::sync::OnceLock;

pub(super) struct PromptView {
    english: String,
    persian: String,
    pub(super) finished: OnceLock<(Outcome, bool)>,
}

impl PromptView {
    pub(super) fn body(&self, lang: Language, code: &str, always: bool) -> Value {
        json!({
            "text":lang.pick(&self.english, &self.persian),
            "parse_mode":"HTML",
            "reply_markup":{"inline_keyboard":[prompt_buttons(code, always, lang)]},
            "link_preview_options":{"is_disabled":true}
        })
    }
}

pub(super) fn terminal(outcome: Outcome, ambiguous: bool, lang: Language) -> Option<Value> {
    let text = match outcome {
        Outcome::Approved => lang.pick(
            "✅ Approved. The server will recheck the operation before running it.",
            "✅ درخواست تأیید شد. سرور پیش از اجرا دوباره آن را بررسی می‌کند.",
        ),
        Outcome::Denied => lang.pick(
            "❌ Denied. The operation did not run.",
            "❌ درخواست رد شد. عملیات اجرا نشد.",
        ),
        Outcome::TimedOut => lang.pick(
            "⌛ Timed out. The operation did not run.",
            "⌛ مهلت تأیید تمام شد. عملیات اجرا نشد.",
        ),
        Outcome::Unavailable if ambiguous => lang.pick(
            "⚠️ Delivery could not be confirmed. The operation did not run.",
            "⚠️ تحویل پیام تأیید نشد. عملیات اجرا نشد.",
        ),
        Outcome::Unavailable => return None,
    };
    Some(json!({"text":bidi(text),"reply_markup":{"inline_keyboard":[]}}))
}

impl Request {
    pub(in crate::safeguard) async fn wait_detailed(
        &mut self,
        tool: &str,
        args: &Value,
        fingerprint: &str,
        reasons: &[String],
        details: &str,
        allow_always: bool,
    ) -> Result<crate::safeguard::channels::ChannelOutcome> {
        use crate::safeguard::channels::ChannelOutcome;
        let bot = &self.bot;
        let seals = crate::safeguard::sealed::SealedStore::new(Arc::clone(&bot.state));
        let args_display = seals.redact_value(args);
        let delivery_deadline = self
            .deadline
            .min(Instant::now() + Duration::from_secs(DELIVERY_SECONDS));
        let render = |lang| {
            prompt_text(
                &self.code,
                tool,
                &args_display,
                reasons,
                &bot.config.token,
                details,
                lang,
            )
        };
        let view = Arc::new(PromptView {
            english: render(Language::English),
            persian: render(Language::Persian),
            finished: OnceLock::new(),
        });
        seals.seal_prompt(&self.code, [&view.english, &view.persian])?;
        {
            let mut pending = bot
                .pending
                .lock()
                .map_err(|_| anyhow::anyhow!("Approval bot request lock is unavailable"))?;
            let request = pending
                .get_mut(&self.code)
                .context("Approval request is no longer pending")?;
            // The effective policy must be fixed before any owner can answer.
            request.always = allow_always;
            request.view = Some(Arc::clone(&view));
        }
        let code = self.code.as_str();
        let send_all = async {
            if !matches!(
                tokio::time::timeout_at(delivery_deadline, bot.identify()).await,
                Ok(Ok(()))
            ) {
                return vec![];
            }
            join_all(bot.config.owners.iter().map(|&owner| {
                let lang = bot.languages.get(owner);
                let mut body = view.body(lang, code, allow_always);
                body["chat_id"] = json!(owner);
                async move {
                    let result = match tokio::time::timeout_at(
                        delivery_deadline,
                        bot.api("sendMessage", body),
                    )
                    .await
                    {
                        Ok(Ok(result)) => result,
                        Ok(Err(error)) if error.downcast_ref::<RejectedRequest>().is_some() => {
                            return Ok(None);
                        }
                        _ => return Err(()),
                    };
                    let id = result["message_id"]
                        .as_i64()
                        .filter(|id| *id > 0)
                        .ok_or(())?;
                    {
                        let mut pending = bot.pending.lock().map_err(|_| ())?;
                        let request = pending.get_mut(code).ok_or(())?;
                        // A confirmed owner can answer while another delivery is pending.
                        request.messages.insert(owner, id);
                    }
                    bot.languages.prompt_delivered(owner, lang);
                    #[cfg(test)]
                    bot.note_prompt_acknowledgment_for_test(code, owner, id);
                    Ok(Some((owner, id)))
                }
            }))
            .await
        };
        let deliveries = send_all.await;
        let ambiguous = deliveries.iter().any(Result::is_err);
        let sent: Vec<_> = deliveries
            .into_iter()
            .filter_map(|delivery| delivery.ok().flatten())
            .collect();
        let mut ticket = tokio::time::interval(Duration::from_millis(250));
        let outcome = loop {
            if let Ok(outcome) = self.outcome.try_recv() {
                break outcome;
            }
            if ambiguous || sent.is_empty() {
                break Outcome::Unavailable;
            }
            tokio::select! {
                biased;
                result = &mut self.outcome => break result.unwrap_or(Outcome::Unavailable),
                () = tokio::time::sleep_until(self.deadline) => break Outcome::TimedOut,
                _ = ticket.tick() => {
                    if crate::safeguard::terminal::has_grant(&bot.state, fingerprint, tool, args)? { break Outcome::Approved; }
                }
            }
        };
        let outcome = {
            let mut map = bot
                .pending
                .lock()
                .map_err(|_| anyhow::anyhow!("Approval bot request lock is unavailable"))?;
            // Serialize finalization with decide(): a recorded decision wins, but
            // no late callback can issue a grant after a refusal is finalized.
            if let Some(request) = map.get_mut(&self.code) {
                request.reply.take();
            }
            self.outcome.try_recv().unwrap_or(outcome)
        };
        let final_outcome = if outcome == Outcome::Unavailable && ambiguous {
            ChannelOutcome::AmbiguousDelivery
        } else {
            outcome.into()
        };
        if matches!(
            final_outcome,
            ChannelOutcome::TimedOut | ChannelOutcome::AmbiguousDelivery
        ) {
            bot.remove_pending(fingerprint)?;
        }
        let _ = view.finished.set((outcome, ambiguous));
        let completed = join_all(sent.into_iter().filter_map(|(owner, message)| {
            let mut body = terminal(outcome, ambiguous, bot.languages.get(owner))?;
            body["chat_id"] = json!(owner);
            body["message_id"] = json!(message);
            Some(bot.api("editMessageText", body))
        }));
        let _ = tokio::time::timeout(Duration::from_secs(2), completed).await;
        Ok(final_outcome)
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.bot.pending.lock() {
            pending.remove(&self.code);
        }
    }
}
