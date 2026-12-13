//! One gate per native account. Only validated Telegram RPC methods are keys.
use grammers_mtsender::InvocationError;
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    sync::Mutex,
    time::Duration,
};
use tokio::time::Instant;

pub(super) const RESOLVE: &str = "contacts.resolveUsername";
const COOLDOWN: Duration = Duration::from_secs(300);
const HOUR: Duration = Duration::from_secs(3600);

#[derive(Debug)]
struct Deferred(u64);

impl fmt::Display for Deferred {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Rate limit exceeded (FloodGate). Wait {} seconds. Do NOT retry immediately.",
            self.0
        )
    }
}
impl std::error::Error for Deferred {}

pub(super) fn rpc_error(rpc: grammers_mtsender::RpcError) -> anyhow::Error {
    let detail = format!(
        "Telegram RPC {} {}{}",
        rpc.code,
        rpc.name,
        rpc.value.map(|n| format!(" ({n})")).unwrap_or_default()
    );
    anyhow::Error::new(InvocationError::Rpc(rpc)).context(detail)
}

pub(crate) fn is_deferred(error: &anyhow::Error) -> bool {
    error.is::<Deferred>()
}

fn flood_seconds(error: &InvocationError) -> Option<u32> {
    let InvocationError::Rpc(rpc) = error else {
        return None;
    };
    if rpc.name == "FLOOD_WAIT" {
        return Some(rpc.value.unwrap_or_default());
    }
    rpc.name.strip_prefix("FLOOD_WAIT_")?.parse().ok()
}

/// Accept typed failures and the native transport's existing public RPC format.
pub(crate) fn retry_after_seconds(error: &anyhow::Error) -> Option<u64> {
    if let Some(blocked) = error.downcast_ref::<Deferred>() {
        return Some(blocked.0);
    }
    if let Some(rpc) = error.downcast_ref::<InvocationError>() {
        return flood_seconds(rpc).map(u64::from);
    }
    error.chain().find_map(|cause| {
        let text = cause.to_string();
        let text = text.strip_prefix("Telegram RPC 420 ").unwrap_or(&text);
        if matches!(text, "FLOOD_WAIT" | "FloodWaitError") {
            return Some(0);
        }
        let seconds = text
            .strip_prefix("FLOOD_WAIT_")
            .or_else(|| text.strip_prefix("FLOOD_WAIT (")?.strip_suffix(')'))
            .or_else(|| text.strip_prefix("FloodWaitError (")?.strip_suffix(')'))?;
        seconds.parse::<u32>().ok().map(u64::from)
    })
}

#[derive(Default)]
pub(super) struct Floodgate(Mutex<HashMap<String, Operation>>);

#[derive(Default)]
struct Operation {
    calls: VecDeque<Instant>,
    floods: u8,
    open_until: Option<Instant>,
    probing: bool,
}

impl Operation {
    fn charge(&mut self, method: &str, now: Instant) -> Result<(), Deferred> {
        let (burst, seconds, hourly) = match method {
            RESOLVE => (20, 60, 60),
            "channels.createChannel" => (3, 300, 12),
            _ => return Ok(()),
        };
        while self
            .calls
            .front()
            .is_some_and(|&start| now.duration_since(start) >= HOUR)
        {
            self.calls.pop_front();
        }
        let mut until = now;
        for (limit, window) in [(burst, Duration::from_secs(seconds)), (hourly, HOUR)] {
            if self.calls.len() >= limit {
                until = until.max(self.calls[self.calls.len() - limit] + window);
            }
        }
        if until > now {
            return Err(defer(until - now));
        }
        self.calls.push_back(now);
        Ok(())
    }
}

fn defer(remaining: Duration) -> Deferred {
    Deferred(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
}

pub(super) struct Permit<'a> {
    gate: &'a Floodgate,
    method: &'a str,
    probe: bool,
}

impl Floodgate {
    pub(super) fn admit<'a>(&'a self, method: &'a str) -> anyhow::Result<Permit<'a>> {
        let mut operations = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Telegram rate limiter unavailable"))?;
        let op = operations.entry(method.to_owned()).or_default();
        let now = Instant::now();
        if op.probing {
            return Err(Deferred(2).into());
        }
        if let Some(until) = op.open_until
            && until > now
        {
            return Err(defer(until - now).into());
        }
        op.charge(method, now)?;
        op.probing = op.open_until.is_some();
        Ok(Permit {
            gate: self,
            method,
            probe: op.probing,
        })
    }
}

impl Permit<'_> {
    pub(super) fn finish<T>(mut self, result: &Result<T, InvocationError>) {
        let wait = result.as_ref().err().and_then(flood_seconds);
        self.settle(result.is_ok(), wait);
        self.probe = false;
    }

    fn settle(&self, success: bool, wait: Option<u32>) {
        // Post-RPC bookkeeping must never turn a completed write into a failure.
        let Ok(mut operations) = self.gate.0.lock() else {
            return;
        };
        let Some(op) = operations.get_mut(self.method) else {
            return;
        };
        if self.probe != op.probing {
            return;
        }
        op.probing = false;
        if success {
            if self.probe || op.open_until.is_none() {
                op.floods = 0;
                op.open_until = None;
            }
            return;
        }
        if wait.is_some() {
            op.floods = op.floods.saturating_add(1);
        }
        let seconds = wait.unwrap_or_default();
        let now = Instant::now();
        if seconds > 60 {
            let until = now + COOLDOWN.max(Duration::from_secs(u64::from(seconds)));
            op.open_until = Some(until.max(op.open_until.unwrap_or(now)));
        } else if self.probe || (op.floods >= 3 && op.open_until.is_none_or(|end| end <= now)) {
            op.open_until = Some(now + COOLDOWN);
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if self.probe {
            // Cancellation must not leave every later caller waiting on a lost trial.
            self.settle(false, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::advance;

    fn flood(seconds: u32) -> Result<(), InvocationError> {
        Err(InvocationError::Rpc(grammers_mtsender::RpcError {
            code: 420,
            name: "FLOOD_WAIT".into(),
            value: Some(seconds),
            caused_by: None,
        }))
    }

    fn wait(gate: &Floodgate, method: &str) -> u64 {
        let error = gate.admit(method).err().unwrap();
        assert!(is_deferred(&error));
        retry_after_seconds(&error).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn long_wait_blocks_only_its_account_and_method_until_one_probe_succeeds() {
        let gate = Floodgate::default();
        let method = "messages.sendMessage";
        let stale = gate.admit(method).unwrap();
        gate.admit(method).unwrap().finish(&flood(4120));
        stale.finish(&Ok(()));
        assert_eq!(wait(&gate, method), 4120);
        assert!(Floodgate::default().admit(method).is_ok());
        assert!(gate.admit("messages.getHistory").is_ok());
        advance(Duration::from_secs(4119)).await;
        assert_eq!(wait(&gate, method), 1);
        advance(Duration::from_secs(1)).await;
        let trial = gate.admit(method).unwrap();
        assert!(wait(&gate, method) <= 2);
        trial.finish(&Ok(()));
        assert!(gate.admit(method).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn consecutive_short_floods_trip_and_an_interrupted_probe_can_recover() {
        let gate = Floodgate::default();
        let method = "messages.transcribeAudio";
        for seconds in [30, 60] {
            gate.admit(method).unwrap().finish(&flood(seconds));
        }
        gate.admit(method).unwrap().finish(&Ok(()));
        for _ in 0..3 {
            gate.admit(method).unwrap().finish(&flood(60));
        }
        assert_eq!(wait(&gate, method), 300);
        advance(Duration::from_secs(300)).await;
        drop(gate.admit(method).unwrap());
        assert_eq!(wait(&gate, method), 300);
        advance(Duration::from_secs(300)).await;
        gate.admit(method).unwrap().finish(&flood(61));
        assert_eq!(wait(&gate, method), 300);
    }

    #[tokio::test(start_paused = true)]
    async fn burst_and_hourly_budgets_charge_only_admitted_calls() {
        for (method, burst, window, batches) in
            [(RESOLVE, 20, 60, 3), ("channels.createChannel", 3, 300, 4)]
        {
            let gate = Floodgate::default();
            for batch in 0..batches {
                for _ in 0..burst {
                    gate.admit(method).unwrap().finish(&Ok(()));
                }
                if batch == 0 {
                    assert_eq!(wait(&gate, method), window);
                }
                advance(Duration::from_secs(window)).await;
            }
            let remaining = 3600 - batches * window;
            assert_eq!(wait(&gate, method), remaining);
            advance(Duration::from_secs(remaining)).await;
            assert!(gate.admit(method).is_ok());
        }
    }

    #[test]
    fn flood_delays_survive_error_context_and_reject_unrelated_numbers() {
        for message in [
            "Telegram RPC 420 FLOOD_WAIT (15)",
            "FLOOD_WAIT_15",
            "Telegram RPC 420 FLOOD_WAIT_15",
            "FloodWaitError (15)",
        ] {
            let error = anyhow::anyhow!(message).context("history lookup failed");
            assert_eq!(retry_after_seconds(&error), Some(15));
            assert!(!is_deferred(&error));
        }
        assert_eq!(
            retry_after_seconds(&anyhow::anyhow!("Telegram RPC 420 FLOOD_WAIT")),
            Some(0)
        );
        let typed = rpc_error(grammers_mtsender::RpcError {
            code: 420,
            name: "FLOOD_WAIT".into(),
            value: Some(15),
            caused_by: None,
        });
        assert_eq!(typed.to_string(), "Telegram RPC 420 FLOOD_WAIT (15)");
        assert_eq!(retry_after_seconds(&typed), Some(15));
        for message in [
            "Chat 15 failed",
            "FLOOD_WAIT_-1",
            "FLOOD_WAIT_15/path",
            "Telegram RPC 403 PREMIUM_ACCOUNT_REQUIRED",
        ] {
            assert_eq!(retry_after_seconds(&anyhow::anyhow!(message)), None);
        }
    }
}
