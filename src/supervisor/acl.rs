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

/// Resolves the private launcher state directory matching `State::from_environment` and
/// returns its canonical path so `logging` accepts log files created beneath it.
pub fn resolve_state_dir(env_dir_override: Option<&Path>) -> Result<PathBuf> {
    let raw = if let Some(dir) = env_dir_override.filter(|p| !p.as_os_str().is_empty()) {
        dir.to_path_buf()
    } else if let Some(dir) = std::env::var_os("TELEGRAM_STATE_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg).join("numera-telegram-mcp")
    } else {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .context("HOME or USERPROFILE is not set")?;
        PathBuf::from(home).join(".local/state/numera-telegram-mcp")
    };
    ensure_private_dir(&raw)?;
    raw.canonicalize()
        .context("Cannot resolve private state directory")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;

    #[test]
    fn resolve_state_dir_canonicalizes_to_match_state_root() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join(".state");
        let files_dir = dir.path().join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let resolved = resolve_state_dir(Some(&state_path)).unwrap();
        let state =
            State::at_with_installation(state_path, vec![files_dir], dir.path().to_path_buf())
                .unwrap();
        assert_eq!(resolved, state.root());
        assert!(
            super::super::lock::prepare_log_file(&resolved.join("logs"))
                .unwrap()
                .starts_with(state.root())
        );
    }
}
