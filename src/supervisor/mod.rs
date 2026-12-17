//! Cross-platform native supervisor for starting and retaining logs of `Numera-Telegram-mcp`.
#![forbid(unsafe_code)]

pub mod acl;
pub mod helpers;
pub mod lock;
pub mod process;

use anyhow::Result;
use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
};

/// Options passed to `Numera-Telegram-mcp supervise`.
#[derive(Debug, Clone)]
pub struct SuperviseOptions {
    pub no_log_to_file: bool,
    pub log_to_file: bool,
    pub no_takeover: bool,
}

/// Resolved pre-Tokio environment updates requested by `supervise`.
#[derive(Debug, Clone)]
pub struct PreparedSupervision {
    pub log_env_value: Option<String>,
    pub checkout_root: Option<PathBuf>,
    pub takeover_state_dir: Option<PathBuf>,
}

/// Resolves logging file creation/rotation and interactive takeover inputs synchronously
/// before Tokio threads start so `main` can safely apply `NUMERA_TELEGRAM_MCP_LOG_FILE`.
pub fn prepare(
    options: &SuperviseOptions,
    raw_args: &[String],
    cwd: Option<&Path>,
) -> Result<PreparedSupervision> {
    let launcher_log_env = std::env::var("NUMERA_TELEGRAM_MCP_LAUNCHER_LOG").unwrap_or_default();
    let existing_log_file = std::env::var("NUMERA_TELEGRAM_MCP_LOG_FILE")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let disabled_reason = helpers::log_disabled_reason(
        options.no_log_to_file,
        options.log_to_file,
        &launcher_log_env,
    );
    let takeover_allowed = !options.no_takeover
        && helpers::is_opened_by_person(raw_args, std::io::stdin().is_terminal());
    let need_log_file = disabled_reason.is_none() && existing_log_file.is_none();
    let state_dir = if need_log_file || takeover_allowed {
        Some(acl::resolve_state_dir(None)?)
    } else {
        None
    };
    let log_env_value = if disabled_reason.is_some() {
        Some("off".to_owned())
    } else if let Some(dir) = state_dir.as_deref().filter(|_| need_log_file) {
        let log_path = lock::prepare_log_file(&dir.join("logs"))?;
        Some(log_path.to_string_lossy().into_owned())
    } else {
        None
    };

    let checkout_root = resolve_checkout_root(cwd);

    Ok(PreparedSupervision {
        log_env_value,
        checkout_root: takeover_allowed.then_some(checkout_root).flatten(),
        takeover_state_dir: takeover_allowed.then_some(state_dir).flatten(),
    })
}

/// Executes any pending interactive takeover and runs `crate::server::serve`.
pub async fn run(prepared: PreparedSupervision, http: Option<std::net::SocketAddr>) -> Result<()> {
    if let (Some(root), Some(state_dir)) = (
        prepared.checkout_root.as_deref(),
        prepared.takeover_state_dir.as_deref(),
    ) {
        let _guard = lock::acquire_takeover_lock(state_dir)?;
        let _ = process::stop_other_instances(root)?;
    }
    crate::server::serve(http).await
}

fn resolve_checkout_root(cwd: Option<&Path>) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let file_name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name.eq_ignore_ascii_case("bin") {
            return parent.parent().map(Path::to_path_buf);
        }
        if matches!(file_name.to_ascii_lowercase().as_str(), "debug" | "release")
            && parent
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("target"))
        {
            return parent
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf);
        }
    }
    cwd.map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
}
