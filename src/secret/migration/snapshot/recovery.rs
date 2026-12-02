use super::*;
use crate::secret::{private_directory, write_atomic};
use grammers_secret_chat::{
    ingress::EncryptedIngressStorage,
    storage::{FileStorage, Storage},
};
use std::path::PathBuf;

use super::super::{Receipt as MigrationReceipt, key_bytes, migration_lock, receipts, status};

fn backup_directory(directory: &Path, saved: &MigrationReceipt) -> Result<PathBuf> {
    let base = directory.join("legacy-backups");
    ensure!(
        check_directory(&base)?,
        "Secret-chat backup directory is unavailable"
    );
    let path = base.join(&saved.backup);
    ensure!(
        check_directory(&path)?,
        "Secret-chat backup directory is unavailable"
    );
    Ok(path)
}

fn read_backup(
    directory: &Path,
    saved: &MigrationReceipt,
    name: &str,
    expected: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    let source = backup_directory(directory, saved)?;
    let bytes =
        read_artifact(&source.join(name), name)?.context("Secret-chat backup is incomplete")?;
    ensure!(
        hash(&bytes) == expected,
        "Secret-chat backup SHA-256 verification failed"
    );
    // Revalidate the source directories after the bounded, independent-handle read.
    backup_directory(directory, saved)?;
    Ok(bytes)
}

pub(super) fn require_complete_v1(
    directory: &Path,
    label: &str,
    saved: Option<&MigrationReceipt>,
) -> Result<()> {
    const INCOMPLETE: &str = "Version-1 secret-chat snapshot recovery is incomplete: pending consumer input was not captured; retain the live custody and original backups";
    if let Some(saved) = saved {
        let original = receipts::backup_label(saved)?;
        let name = format!("{original}{CONSUMER}");
        if saved.sha256.contains_key(&name) {
            return Ok(());
        }
        let retained = backup_directory(directory, saved)?.join(name);
        ensure!(
            metadata(&retained).context(INCOMPLETE)?.is_none(),
            INCOMPLETE
        );
    }
    ensure!(
        metadata(&directory.join(format!("{label}{CONSUMER}")))
            .context(INCOMPLETE)?
            .is_none(),
        INCOMPLETE
    );
    if let Some(raw) = read_independent_private(
        &directory.join(format!("{label}.migration.json")),
        RECEIPT_LIMIT,
    )
    .context(INCOMPLETE)?
    {
        let raw = Zeroizing::new(raw);
        let later: MigrationReceipt = strict_json::from_slice(&raw).context(INCOMPLETE)?;
        let original = receipts::backup_label(&later).context(INCOMPLETE)?;
        ensure!(
            !later.sha256.contains_key(&format!("{original}{CONSUMER}")),
            INCOMPLETE
        );
    }
    Ok(())
}

fn prepare_backups(
    directory: &Path,
    label: &str,
    inventory: &Inventory,
    files: &Files,
) -> Result<Option<MigrationReceipt>> {
    let saved = files
        .get(".migration.json")
        .map(|raw| strict_json::from_slice::<MigrationReceipt>(raw))
        .transpose()?;
    if let Some(saved) = &saved {
        ensure!(
            saved.version == 1,
            "Unknown secret-chat migration receipt version"
        );
        receipts::backup_label(saved)?;
        for (name, expected) in &saved.sha256 {
            read_backup(directory, saved, name, expected)?;
        }
    }
    if inventory.version == 1 {
        require_complete_v1(directory, label, saved.as_ref())?;
    }
    if files.contains_key(CONSUMER) {
        let saved = saved
            .as_ref()
            .context("Captured secret-chat consumer has no migration receipt")?;
        let original = receipts::backup_label(saved)?;
        ensure!(
            !saved.sha256.contains_key(&format!("{original}{CONSUMER}")),
            "Captured secret-chat consumer is already recorded in the migration receipt"
        );
    }
    Ok(saved)
}

fn restore_backups(directory: &Path, recovered: &Path, saved: &MigrationReceipt) -> Result<()> {
    let base = recovered.join("legacy-backups");
    private_directory(&base)?;
    let target = base.join(&saved.backup);
    private_directory(&target)?;
    for (name, expected) in &saved.sha256 {
        // Do not reuse a preflight handle or an unchecked path. A copy is accepted
        // only from a currently independent, private, readonly source with this hash.
        let raw = read_backup(directory, saved, name, expected)?;
        let path = target.join(name);
        readonly_copy(&path, &raw)?;
        ensure!(
            read_artifact(&path, name)?.as_deref() == Some(&*raw),
            "Secret-chat recovery backup differs from its retained source"
        );
    }
    receipts::validate_backup(&base, saved)?;
    sync_directory(&target)?;
    sync_directory(&base)?;
    Ok(())
}

#[cfg(windows)]
fn writable_staging_files(directory: &Path) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let meta = metadata(&path)?.context("Secret-chat recovery staging file disappeared")?;
        if meta.is_dir() {
            writable_staging_files(&path)?;
        } else {
            let file = open_private_options(false).open(&path)?;
            ensure_independent_regular_file(&file)?;
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(false);
            // These files exist only in our unpublished private TempDir. Never
            // clear attributes on the source snapshot or on a published recovery.
            fs::set_permissions(&path, permissions)?;
        }
    }
    Ok(())
}

fn close_stage(stage: tempfile::TempDir) -> Result<()> {
    #[cfg(windows)]
    writable_staging_files(stage.path())?;
    stage
        .close()
        .context("Cannot remove secret-chat recovery staging directory")
}

/// Recover a verified snapshot to a separate, empty root while the account is offline.
/// This never rewinds live custody and never copies the storage key. Retain the original
/// checksum-bound legacy backups until recovery and application reopen are verified.
pub fn restore_pre_upgrade_v2_snapshot(
    root: &Path,
    label: &str,
    binding: &AuthorizationBinding,
    recovery_root: &Path,
) -> Result<()> {
    crate::session::validate_label(label)?;
    binding.validate()?;
    let directory = super::super::custody_dir(root)?;
    let destination = super::super::custody_dir(recovery_root)?;
    ensure!(
        fs::read_dir(recovery_root)?.next().is_none(),
        "Secret-chat recovery root must be empty"
    );
    ensure!(
        directory != destination && !destination.starts_with(&directory),
        "Secret-chat recovery root must be separate"
    );
    let _account = migration_lock(&root.join(format!("{label}.session.lock")))?;
    let _migration = migration_lock(&directory.join(format!("{label}.migrate.lock")))?;
    let live = directory.join(format!("{label}{STORE}"));
    super::super::check_store_paths(&live)?;
    let _owner =
        FileStorage::open(&live).context("Secret-chat custody is still active or unavailable")?;
    let key = key_bytes(&directory.join(format!("{label}.store.key")), false)?;
    let (inventory, files) = verify(&location(&directory, binding), binding, &key)
        .map_err(snapshot_error)?
        .context(CustodyUpgradeRefusal::SnapshotUnverified)?;
    ensure!(
        inventory.kind == Kind::Snapshot,
        "No pre-upgrade secret-chat snapshot exists"
    );
    let backups = prepare_backups(&directory, label, &inventory, &files)?;
    // Authenticate the ciphertext before creating readonly copies. If any later
    // operation fails, clean our owned staging files even on Windows.
    let stage = tempfile::tempdir_in(recovery_root)?;
    let result = (|| -> Result<()> {
        restrict(stage.path(), true)?;
        let recovered = stage.path().join("secret-chats");
        private_directory(&recovered)?;
        for (name, bytes) in &files {
            let target = recovered.join(format!("{label}{name}"));
            write_atomic(&target, bytes, false)?;
            ensure!(
                read_independent_private(&target, limit(name))?.as_deref()
                    == Some(bytes.as_slice()),
                "Secret-chat recovery copy differs from its snapshot"
            );
        }
        let recovered_store = recovered.join(format!("{label}{STORE}"));
        let store =
            EncryptedIngressStorage::open(&recovered_store, *key, binding.clone(), MAX_BYTES)
                .map_err(status::open_error)?;
        ensure!(
            store.load()?.is_some(),
            "Secret-chat recovery store is empty"
        );
        drop(store);
        fs::remove_file(recovered.join(format!("{label}{STORE}.lock")))?;
        if let Some(saved) = backups {
            restore_backups(&directory, &recovered, &saved)?;
        }
        sync_directory(&recovered)?;
        ensure!(
            metadata(&destination)?.is_none(),
            "Secret-chat recovery destination already exists"
        );
        fs::rename(&recovered, &destination)?;
        sync_directory(recovery_root).context(
            "Secret-chat recovery was published but directory durability could not be confirmed",
        )?;
        Ok(())
    })();
    let cleanup = close_stage(stage);
    if let Err(error) = result {
        if let Err(cleanup) = cleanup {
            return Err(error.context(format!(
                "Secret-chat recovery staging cleanup failed: {cleanup:#}"
            )));
        }
        return Err(error);
    }
    cleanup
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_only_unpublished_readonly_recovery_files() {
        let root = tempfile::tempdir().unwrap();
        let originals = root.path().join("retained");
        private_directory(&originals).unwrap();
        let original = originals.join("legacy.json");
        let snapshot = originals.join("snapshot.json");
        readonly_copy(&original, b"original retained input").unwrap();
        readonly_copy(&snapshot, b"authenticated snapshot bytes").unwrap();
        let before = [&original, &snapshot].map(|path| fs::read(path).unwrap());
        let recovery_root = root.path().join("recovery");
        private_directory(&recovery_root).unwrap();
        let stage = tempfile::tempdir_in(&recovery_root).unwrap();
        let stage_path = stage.path().to_owned();
        let recovered = stage.path().join("secret-chats");
        private_directory(&recovered).unwrap();
        let backups = recovered.join("legacy-backups");
        private_directory(&backups).unwrap();
        let restored = backups.join("original.json");
        readonly_copy(&restored, &before[0]).unwrap();
        assert!(fs::metadata(&restored).unwrap().permissions().readonly());
        // This is the real cleanup path used after a late prepublication failure.
        close_stage(stage).unwrap();
        assert!(!stage_path.exists());
        assert!(fs::read_dir(&recovery_root).unwrap().next().is_none());
        for (path, bytes) in [&original, &snapshot].into_iter().zip(before) {
            assert_eq!(fs::read(path).unwrap(), bytes);
            assert!(fs::metadata(path).unwrap().permissions().readonly());
        }
        // All artifacts here belong to this test; remove its retained fixtures too.
        close_stage(root).unwrap();
    }
}
