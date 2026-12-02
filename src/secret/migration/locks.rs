use super::{CustodyUpgradeRefusal, metadata, plain_file};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    path::Path,
};

pub(super) fn validate_lock_path(path: &Path) -> Result<()> {
    if let Some(meta) = metadata(path)? {
        ensure!(
            meta.is_file() && meta.len() == 0,
            "Invalid secret-chat lock file"
        );
    }
    Ok(())
}

pub(in crate::secret) fn open_private_options(write: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

pub(super) fn migration_lock(path: &Path) -> Result<File> {
    (|| -> Result<File> {
        validate_lock_path(path)?;
        let file = open_private_options(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        crate::state::storage::ensure_independent_regular_file(&file)?;
        fs2::FileExt::try_lock_exclusive(&file)
            .context("Secret-chat migration is locked by another process")?;
        ensure!(file.metadata()?.len() == 0, "Invalid secret-chat lock file");
        validate_lock_path(path)?;
        crate::state::storage::restrict(path, false)?;
        Ok(file)
    })()
    .context(CustodyUpgradeRefusal::InvalidMigrationLock)
}

pub(super) fn check_store_paths(encrypted: &Path) -> Result<()> {
    ensure!(
        plain_file(encrypted)?,
        "Encrypted secret-chat store is missing"
    );
    let file = open_private_options(false).open(encrypted)?;
    crate::state::storage::ensure_independent_regular_file(&file)?;
    let lock = encrypted.with_extension("enc.lock");
    validate_lock_path(&lock)?;
    if plain_file(&lock)? {
        let file = open_private_options(false).open(&lock)?;
        crate::state::storage::ensure_independent_regular_file(&file)?;
    }
    Ok(())
}
