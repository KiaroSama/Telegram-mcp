//! Owner-only directory/file permissions and state root resolution for `supervise`.
#![forbid(unsafe_code)]

use crate::state::storage::{private_directory, restrict};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Ensures `path` exists as a private owner-only directory.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    private_directory(path)
}

/// Applies owner-only permissions to an existing regular file.
pub fn ensure_private_file(path: &Path) -> Result<()> {
    restrict(path, false)
}

/// Resolves the private launcher state directory (`TELEGRAM_STATE_DIR`, `XDG_STATE_HOME`, or platform default).
pub fn resolve_state_dir(env_dir_override: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = env_dir_override.filter(|p| !p.as_os_str().is_empty()) {
        return Ok(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os("TELEGRAM_STATE_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("numera-telegram-mcp"));
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(local).join("numera-telegram-mcp"));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .context("HOME or USERPROFILE is not set")?;
    Ok(PathBuf::from(home).join(".local/state/numera-telegram-mcp"))
}
