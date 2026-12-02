use super::{
    MAX_BYTES, Result, hash,
    locks::open_private_options,
    metadata, plain_file,
    status::{CustodyUpgrade, CustodyUpgradeRefusal},
    strict_json,
};
use crate::{
    secret::read_independent_private,
    state::storage::{ensure_independent_regular_file, restrict, sync_directory},
};
use anyhow::{Context, ensure};
use grammers_secret_chat::binding::AuthorizationBinding;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{collections::BTreeMap, fs, io::Read, path::Path};
use zeroize::Zeroizing;

mod recovery;
pub use recovery::restore_pre_upgrade_v2_snapshot;

const STORE: &str = ".v1.enc";
const CONSUMER: &str = "-consumer.json";
const RECEIPT: &str = "receipt.json";
const PREPARED: &str = "prepared.json";
const MAX_ENVELOPE: usize = 128 * 1024 * 1024;
const RECEIPT_LIMIT: usize = 16 * 1024;
const SIDECARS: [&str; 4] = [
    ".history.v1.json",
    ".media.v1.json",
    ".archive.v1.json",
    ".migration.json",
];

type Files = BTreeMap<String, Zeroizing<Vec<u8>>>;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Snapshot,
    Fresh,
    SourceMigration,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    version: u32,
    authorization: String,
    kind: Kind,
    source_generation: Option<String>,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    inventory: Inventory,
    mac: Vec<u8>,
}

fn location(directory: &Path, binding: &AuthorizationBinding) -> std::path::PathBuf {
    // Authorization identity survives an account-label rename.
    directory.join(format!("upgrade-v080-{}", binding.digest()))
}

fn mac(inventory: &Inventory, key: &[u8; 32]) -> Result<Hmac<Sha256>> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key).context("Invalid secret-chat snapshot key")?;
    mac.update(b"telegram-mcp/custody-upgrade/v080\0");
    mac.update(&serde_json::to_vec(inventory)?);
    Ok(mac)
}

fn limit(name: &str) -> usize {
    match name {
        STORE => MAX_ENVELOPE,
        RECEIPT | PREPARED | ".migration.json" => RECEIPT_LIMIT,
        _ => MAX_BYTES,
    }
}

fn check_directory(directory: &Path) -> Result<bool> {
    let Some(meta) = metadata(directory)? else {
        return Ok(false);
    };
    ensure!(meta.is_dir(), "Invalid secret-chat snapshot directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "Secret-chat snapshot directory is not private"
        );
    }
    Ok(true)
}

fn read_artifact(path: &Path, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
    if !plain_file(path)? {
        return Ok(None);
    }
    let mut file = open_private_options(false).open(path)?;
    ensure_independent_regular_file(&file)?;
    let permissions = file.metadata()?.permissions();
    ensure!(
        permissions.readonly(),
        "Secret-chat snapshot artifact is writable"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            permissions.mode() & 0o077 == 0,
            "Secret-chat snapshot artifact is not private"
        );
    }
    let mut bytes = Zeroizing::new(Vec::new());
    (&mut file)
        .take(limit(name) as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit(name),
        "Secret-chat snapshot artifact exceeds its byte budget"
    );
    ensure_independent_regular_file(&file)?;
    Ok(Some(bytes))
}

fn readonly_copy(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("Invalid secret-chat snapshot path")?;
    let staging_dir = parent
        .parent()
        .context("Invalid secret-chat snapshot staging path")?;
    let mut staging = tempfile::NamedTempFile::new_in(staging_dir)?;
    restrict(staging.path(), false)?;
    staging.write_all(bytes)?;
    staging.as_file().sync_all()?;
    let published = staging
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    ensure_independent_regular_file(&published)?;
    // Windows tempfile publication clears file attributes, so verify the final handle.
    let mut permissions = published.metadata()?.permissions();
    permissions.set_readonly(true);
    published.set_permissions(permissions)?;
    published.sync_all()?;
    sync_directory(parent)?;
    Ok(())
}

fn inventory(directory: &Path, files: &BTreeMap<String, String>, has_receipt: bool) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let name = entry?.file_name();
        ensure!(
            name.to_str().is_some_and(|name| {
                name == PREPARED || (name == RECEIPT && has_receipt) || files.contains_key(name)
            }),
            "Conflicting secret-chat snapshot candidate"
        );
    }
    Ok(())
}

fn authenticate(bytes: &[u8], binding: &AuthorizationBinding, key: &[u8; 32]) -> Result<Receipt> {
    let receipt: Receipt = strict_json::from_slice(bytes)?;
    let saved = &receipt.inventory;
    mac(saved, key)?
        .verify_slice(&receipt.mac)
        .context("Secret-chat snapshot receipt authentication failed")?;
    ensure!(
        matches!(saved.version, 1 | 2) && saved.authorization == binding.digest(),
        "Secret-chat snapshot authorization does not match"
    );
    ensure!(
        match saved.kind {
            Kind::Snapshot => saved
                .files
                .get(STORE)
                .is_some_and(|generation| Some(generation) == saved.source_generation.as_ref()),
            Kind::Fresh | Kind::SourceMigration =>
                saved.files.is_empty() && saved.source_generation.is_none(),
        },
        "Invalid secret-chat snapshot generation"
    );
    ensure!(
        saved.files.keys().all(|name| {
            name == STORE
                || SIDECARS.contains(&name.as_str())
                || (saved.version == 2 && name == CONSUMER)
        }),
        "Unexpected secret-chat snapshot artifact"
    );
    Ok(receipt)
}

fn verify(
    directory: &Path,
    binding: &AuthorizationBinding,
    key: &[u8; 32],
) -> Result<Option<(Inventory, Files)>> {
    if !check_directory(directory)? {
        return Ok(None);
    }
    let Some(bytes) = read_artifact(&directory.join(RECEIPT), RECEIPT)? else {
        return Ok(None);
    };
    ensure!(
        read_artifact(&directory.join(PREPARED), PREPARED)?.as_deref() == Some(&*bytes),
        "Secret-chat snapshot receipt does not match its prepared inventory"
    );
    let receipt = authenticate(&bytes, binding, key)?;
    let saved = &receipt.inventory;
    inventory(directory, &saved.files, true)?;
    let mut files = Files::new();
    for (name, digest) in &saved.files {
        let bytes = read_artifact(&directory.join(name), name)?
            .context("Secret-chat snapshot is incomplete")?;
        ensure!(
            hash(&bytes) == *digest,
            "Secret-chat snapshot artifact failed integrity verification"
        );
        files.insert(name.clone(), bytes);
    }
    // Reconfirm publication durability if the preceding process was interrupted after rename.
    sync_directory(directory)?;
    sync_directory(
        directory
            .parent()
            .context("Invalid secret-chat snapshot path")?,
    )?;
    Ok(Some((receipt.inventory, files)))
}

fn publish(
    directory: &Path,
    binding: &AuthorizationBinding,
    key: &[u8; 32],
    kind: Kind,
    files: &Files,
) -> Result<()> {
    if !check_directory(directory)? {
        crate::secret::private_directory(directory)?;
    }
    let digests: BTreeMap<_, _> = files
        .iter()
        .map(|(name, bytes)| (name.clone(), hash(bytes)))
        .collect();
    let prepared = directory.join(PREPARED);
    let has_prepared = read_artifact(&prepared, PREPARED)?;
    // Keep a complete old prepared plan byte-identical. Version 1 did not bind
    // absent consumer input, so it cannot resume after such an input appears.
    let version = if let Some(saved) = &has_prepared {
        let saved = authenticate(saved, binding, key)?;
        ensure!(
            saved.inventory.version != 1 || !files.contains_key(CONSUMER),
            "Interrupted version-1 secret-chat snapshot is incomplete: pending consumer input was not captured"
        );
        saved.inventory.version
    } else {
        2
    };
    let inventory_record = Inventory {
        version,
        authorization: binding.digest(),
        kind,
        source_generation: digests.get(STORE).cloned(),
        files: digests,
    };
    let receipt = Receipt {
        mac: mac(&inventory_record, key)?
            .finalize()
            .into_bytes()
            .to_vec(),
        inventory: inventory_record,
    };
    let manifest = serde_json::to_vec(&receipt)?;
    // Retain the authenticated inventory so resumption can prove that even absent
    // sidecars match the original write boundary.
    let digests = &receipt.inventory.files;
    inventory(directory, digests, false)?;
    if let Some(saved) = has_prepared {
        ensure!(
            saved.as_slice() == manifest,
            "Interrupted secret-chat snapshot differs from the live generation"
        );
    } else {
        ensure!(
            fs::read_dir(directory)?.next().is_none(),
            "Secret-chat snapshot candidates lack a prepared inventory"
        );
        readonly_copy(&prepared, &manifest)?;
    }
    // Check every existing candidate before publishing any of the missing artifacts.
    for (name, bytes) in files {
        if let Some(existing) = read_artifact(&directory.join(name), name)? {
            ensure!(
                existing.as_slice() == bytes.as_slice(),
                "Interrupted secret-chat snapshot differs from the live generation"
            );
        }
    }
    for (name, bytes) in files {
        let path = directory.join(name);
        if !plain_file(&path)? {
            readonly_copy(&path, bytes)?;
        }
        let actual =
            read_artifact(&path, name)?.context("Secret-chat snapshot artifact disappeared")?;
        ensure!(
            actual.as_slice() == bytes.as_slice() && digests.get(name) == Some(&hash(&actual)),
            "Secret-chat snapshot copy could not be verified"
        );
    }
    readonly_copy(&directory.join(RECEIPT), &manifest)?;
    ensure!(
        verify(directory, binding, key)?.is_some(),
        "Secret-chat snapshot receipt disappeared"
    );
    Ok(())
}

fn snapshot_error(error: anyhow::Error) -> anyhow::Error {
    error.context(CustodyUpgradeRefusal::SnapshotUnverified)
}

pub(super) fn mark(
    directory: &Path,
    binding: &AuthorizationBinding,
    key: &[u8; 32],
    kind: Kind,
) -> Result<()> {
    let path = location(directory, binding);
    (|| {
        if let Some((saved, _)) = verify(&path, binding, key)? {
            ensure!(saved.kind == kind, "Conflicting secret-chat upgrade marker");
            return Ok(());
        }
        publish(&path, binding, key, kind, &Files::new())
    })()
    .map_err(snapshot_error)
}

pub(super) fn validate_sidecars(directory: &Path, label: &str) -> Result<()> {
    for suffix in SIDECARS {
        if let Some(raw) =
            read_independent_private(&directory.join(format!("{label}{suffix}")), limit(suffix))
                .context(CustodyUpgradeRefusal::InvalidLegacyMetadata)?
        {
            let raw = Zeroizing::new(raw);
            strict_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&raw)
                .context(CustodyUpgradeRefusal::InvalidLegacyMetadata)?;
        }
    }
    Ok(())
}

// The migration lock and FileStorage's stable lease cover the exact live generation.
pub(super) fn capture(
    directory: &Path,
    label: &str,
    binding: &AuthorizationBinding,
    key: &[u8; 32],
    original: Zeroizing<Vec<u8>>,
) -> Result<CustodyUpgrade> {
    let path = location(directory, binding);
    (|| {
        if let Some((saved, _)) = verify(&path, binding, key)? {
            return Ok(match saved.kind {
                Kind::Snapshot => CustodyUpgrade::Ready { snapshot: true },
                Kind::Fresh => CustodyUpgrade::Fresh,
                Kind::SourceMigration => CustodyUpgrade::Ready { snapshot: false },
            });
        }
        let mut files = Files::from([(STORE.to_owned(), original)]);
        for suffix in SIDECARS {
            if let Some(bytes) = read_independent_private(
                &directory.join(format!("{label}{suffix}")),
                limit(suffix),
            )? {
                files.insert(suffix.to_owned(), Zeroizing::new(bytes));
            }
        }
        let saved = files
            .get(".migration.json")
            .map(|raw| strict_json::from_slice::<super::Receipt>(raw))
            .transpose()?;
        if let Some(saved) = &saved {
            let original = super::receipts::backup_label(saved)?;
            if !saved.sha256.contains_key(&format!("{original}{CONSUMER}"))
                && let Some(bytes) = read_independent_private(
                    &directory.join(format!("{label}{CONSUMER}")),
                    MAX_BYTES,
                )?
            {
                files.insert(CONSUMER.to_owned(), Zeroizing::new(bytes));
            }
        }
        if let Some(prepared) = read_artifact(&path.join(PREPARED), PREPARED)? {
            let prepared = authenticate(&prepared, binding, key)?;
            if prepared.inventory.version == 1 && prepared.inventory.kind == Kind::Snapshot {
                recovery::require_complete_v1(directory, label, saved.as_ref())?;
            }
        }
        publish(&path, binding, key, Kind::Snapshot, &files)?;
        Ok(CustodyUpgrade::Ready { snapshot: true })
    })()
    .map_err(snapshot_error)
}
