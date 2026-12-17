//! Single-instance takeover lock and retained private launcher log management.
#![forbid(unsafe_code)]

use super::{
    acl::{ensure_private_dir, ensure_private_file},
    helpers::select_stale_log_names,
};
use anyhow::{Context, Result, bail};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MAX_RETAINED_LOGS: usize = 10;
const MAX_ROTATED_PARTS: usize = 10;

/// Exclusive cross-process takeover lock held during interactive instance handoff.
pub struct TakeoverGuard {
    file: File,
}

impl Drop for TakeoverGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquires an exclusive owner-restricted lock file serializing `supervise` takeovers.
pub fn acquire_takeover_lock(state_dir: &Path) -> Result<TakeoverGuard> {
    let locks_dir = state_dir.join("locks");
    ensure_private_dir(&locks_dir)?;
    let lock_path = locks_dir.join("supervise-takeover.lock");
    let file = open_private_rw(&lock_path)?;
    ensure_private_file(&lock_path)?;
    file.lock_exclusive()
        .context("Cannot acquire the supervisor takeover lock")?;
    Ok(TakeoverGuard { file })
}

/// Creates a private timestamped launcher log (`start-mcp_YYYY-MM-DD_HH-MM-SS_UTC[_NN].log`)
/// and prunes stale logs beyond `MAX_RETAINED_LOGS` along with their `.1`..`.10` rotated parts.
pub fn prepare_log_file(logs_dir: &Path) -> Result<PathBuf> {
    ensure_private_dir(logs_dir)?;
    let stamp = jiff::Timestamp::now().strftime("%Y-%m-%d_%H-%M-%S_UTC");
    for suffix in 0..100 {
        let name = if suffix == 0 {
            format!("start-mcp_{stamp}.log")
        } else {
            format!("start-mcp_{stamp}_{suffix:02}.log")
        };
        let path = logs_dir.join(&name);
        match create_private_new(&path) {
            Ok(file) => {
                drop(file);
                prune_stale_logs(logs_dir, &name)?;
                return Ok(path);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    bail!("Too many supervisor logs share one UTC timestamp")
}

/// Prunes old `start-mcp_*.log` files (and `.1`..`.10` rotated siblings), keeping `latest_name`
/// and up to `MAX_RETAINED_LOGS` newest files.
pub fn prune_stale_logs(logs_dir: &Path, latest_name: &str) -> Result<()> {
    let entries = match fs::read_dir(logs_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with("start-mcp_") && name.ends_with(".log") {
            names.push(name);
        }
    }
    for stale in select_stale_log_names(&names, MAX_RETAINED_LOGS, latest_name) {
        let base = logs_dir.join(&stale);
        let _ = fs::remove_file(&base);
        for part in 1..=MAX_ROTATED_PARTS {
            let rotated = logs_dir.join(format!("{stale}.{part}"));
            let _ = fs::remove_file(rotated);
        }
    }
    Ok(())
}

fn create_private_new(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if let Err(error) = ensure_private_file(path) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(std::io::Error::other(error.to_string()));
    }
    Ok(file)
}

fn open_private_rw(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_log_creates_private_file_and_prunes_stale_with_rotated_parts() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        for day in 1..=11 {
            let name = format!("start-mcp_2000-01-{day:02}_00-00-00_UTC.log");
            fs::write(logs.join(&name), b"old").unwrap();
            fs::write(logs.join(format!("{name}.1")), b"part").unwrap();
        }
        let created = prepare_log_file(&logs).unwrap();
        assert!(created.is_file());
        let kept: Vec<_> = fs::read_dir(&logs)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".log"))
            .collect();
        assert_eq!(kept.len(), MAX_RETAINED_LOGS);
        assert!(!logs.join("start-mcp_2000-01-01_00-00-00_UTC.log").exists());
        assert!(
            !logs
                .join("start-mcp_2000-01-01_00-00-00_UTC.log.1")
                .exists()
        );
    }
}
