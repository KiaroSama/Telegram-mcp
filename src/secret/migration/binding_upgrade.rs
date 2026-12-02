use super::*;
use grammers_secret_chat::{binding_migration::migrate_v1_enc_store_to_v2, storage::FileStorage};

// The upstream JSON envelope hex-encodes ciphertext and has its own 128 MiB limit.
// MAX_BYTES is the smaller decrypted-state budget, not the outer file size.
const MAX_ENVELOPE_BYTES: usize = 128 * 1024 * 1024;

pub(super) fn upgrade(
    directory: &Path,
    label: &str,
    encrypted: &Path,
    key: [u8; 32],
    old: &LegacyAuthorizationBinding,
    binding: &AuthorizationBinding,
) -> Result<()> {
    let key = Zeroizing::new(key);
    // Keep the real store lease from snapshot capture through backup and replacement.
    let mut owner = FileStorage::open(encrypted)?;
    let outer = owner
        .load()?
        .context("Encrypted secret-chat store is missing")?;
    ensure!(
        outer.mode == StoreMode::Ingress,
        "Secret-chat binding migration requires an encrypted ingress store"
    );
    if outer.authorization == binding.digest() {
        // The caller authenticates this store before publishing any receipt change.
        // An older interrupted upgrade may legitimately have no ciphertext backup.
        return Ok(());
    }
    ensure!(
        outer.authorization == old.fingerprint(),
        "Encrypted secret-chat store does not match the historical authorization"
    );
    let original = Zeroizing::new(
        read_private(encrypted, MAX_ENVELOPE_BYTES)?
            .context("Encrypted secret-chat store disappeared during migration")?,
    );
    let stage = tempfile::tempdir_in(directory)?;
    crate::state::storage::restrict(stage.path(), true)?;
    let staged_store = stage.path().join("binding.enc");
    write_atomic(&staged_store, &original, false)?;
    // Authenticate the original snapshot and both binding identities on a private
    // copy. A bad key, corrupt ciphertext, or invalid proof cannot change custody.
    migrate_v1_enc_store_to_v2(&staged_store, *key, old, binding, MAX_BYTES)
        .context("Historical secret-chat binding or state validation failed; check buffered-gap key provenance")?;
    let replacement = FileStorage::open(&staged_store)?
        .load()?
        .context("Rebound secret-chat snapshot is missing")?;
    ensure!(
        replacement.mode == StoreMode::Ingress && replacement.authorization == binding.digest(),
        "Rebound secret-chat snapshot has an invalid authorization or mode"
    );

    let base = directory.join("legacy-backups");
    private_directory(&base)?;
    let backup = base.join(format!("{label}-binding-v1-{}.enc", hash(&original)));
    receipts::retain_backup_file(&backup, &original)?;
    snapshot::mark(directory, binding, &key, snapshot::Kind::SourceMigration)?;
    // This copies the latest ciphertext, never the storage key or a hard link to
    // the live file. The older plaintext import backup may predate native changes.
    owner.commit(&replacement).context(
        "Cannot confirm secret-chat binding replacement; reopen the store before retrying",
    )?;
    crate::state::storage::sync_directory(directory).context(
        "Secret-chat binding was replaced but directory durability could not be confirmed",
    )?;
    Ok(())
}

pub(super) fn open_existing(
    directory: &Path,
    label: &str,
    encrypted: &Path,
    key: &[u8; 32],
    binding: &AuthorizationBinding,
) -> Result<(EncryptedIngressStorage, CustodyUpgrade)> {
    check_store_paths(encrypted)?;
    let owner = FileStorage::open(encrypted)?;
    let original = Zeroizing::new(
        super::super::read_independent_private(encrypted, MAX_ENVELOPE_BYTES)?
            .context("Encrypted secret-chat store is missing")?,
    );
    // The upstream open initializes missing state. Authenticate an exact private copy
    // while the real, existing-only lease excludes any concurrent custody writer.
    let stage = tempfile::tempdir_in(directory)?;
    crate::state::storage::restrict(stage.path(), true)?;
    let copy = stage.path().join("verify.enc");
    write_atomic(&copy, &original, false)?;
    let verified = EncryptedIngressStorage::open(&copy, *key, binding.clone(), MAX_BYTES)
        .map_err(status::open_error)?;
    drop(verified);
    let upgrade = snapshot::capture(directory, label, binding, key, original)?;
    drop(owner);
    // The migration lock still excludes every other consumer path during lease transfer.
    check_store_paths(encrypted)?;
    let store = EncryptedIngressStorage::open(encrypted, *key, binding.clone(), MAX_BYTES)
        .map_err(status::open_error)?;
    Ok((store, upgrade))
}
