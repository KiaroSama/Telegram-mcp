use super::*;
use numera_telegram_mcp::secret::{open_store_with_legacy, restore_pre_upgrade_v2_snapshot};

#[path = "v080/capture.rs"]
mod capture;
#[path = "v080/compatibility.rs"]
mod compatibility;
#[path = "v080/restore.rs"]
mod restore;

const STORE: &str = ".v1.enc";
const KEY: [u8; 32] = [71; 32];

struct V2 {
    root: tempfile::TempDir,
    custody: std::path::PathBuf,
}

impl V2 {
    fn empty() -> Self {
        let root = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let custody = root.path().join("secret-chats");
        fs::create_dir(&custody).unwrap();
        Self { root, custody }
    }

    fn existing() -> Self {
        let fixture = Self::empty();
        private_fixture_write(&fixture.live(".store.key"), &KEY);
        drop(EncryptedIngressStorage::open(fixture.live(STORE), KEY, binding(), 64 << 20).unwrap());
        fixture
    }

    fn snapshot_candidate_dir(&self) {
        let path = self.snapshot();
        fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    fn live(&self, suffix: &str) -> std::path::PathBuf {
        self.custody.join(format!("{LABEL}{suffix}"))
    }

    fn snapshot(&self) -> std::path::PathBuf {
        self.custody
            .join(format!("upgrade-v080-{}", binding().digest()))
    }

    fn open(&self, create: bool) -> anyhow::Result<Option<EncryptedIngressStorage>> {
        open_store_with_legacy(self.root.path(), LABEL, &binding(), None, create)
    }

    fn restore(&self, root: &Path) -> anyhow::Result<()> {
        restore_pre_upgrade_v2_snapshot(self.root.path(), LABEL, &binding(), root)
    }
}

fn bytes(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn lowercase_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn private_fixture_write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    clear_readonly(path);
}

fn clear_readonly(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = fs::metadata(path).unwrap().permissions();
        p.set_mode(0o600);
        fs::set_permissions(path, p).unwrap();
    }
    #[cfg(windows)]
    {
        let mut p = fs::metadata(path).unwrap().permissions();
        p.set_readonly(false);
        fs::set_permissions(path, p).unwrap();
    }
}

fn pending_consumer(message_id: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "version":1,"chats":{"13":{"0":{
            "seq_no":0,"committed_at":1700000000,
            "message":{"message_id":message_id,"text":"pending consumer history",
                "can_be_saved":true,"self_destructs_after_seconds":0},
            "media_reference":null
        }}}
    }))
    .unwrap()
}

fn imported_v2_fixture(pending: bool) -> V2 {
    let (root, _) = fixture(&json!({
        "chats":{"13":{
            "id":13,"access_hash":31,"peer_user_id":43,"is_outbound":true,
            "state":"ready","key":lowercase_hex(&[0x5a;256]),
            "in_seq_no":0,"out_seq_no":0
        }},
        "in":{},"out":{},"settings":{}
    }));
    let custody = root.path().join("secret-chats");
    let fixture = V2 { root, custody };
    private_fixture_write(
        &fixture.live("-history.json"),
        br#"{"13":[{"message_id":321,"text":"retained native history"}]}"#,
    );
    drop(fixture.open(false).unwrap().unwrap());
    for entry in fs::read_dir(fixture.snapshot()).unwrap() {
        clear_readonly(&entry.unwrap().path());
    }
    fs::remove_dir_all(fixture.snapshot()).unwrap();
    if pending {
        private_fixture_write(&fixture.live("-consumer.json"), &pending_consumer(501));
    }
    fixture
}

fn supply_recovery_key(fixture: &V2, recovery: &Path, label: &str) {
    let target = recovery
        .join("secret-chats")
        .join(format!("{label}.store.key"));
    assert!(
        !target.exists(),
        "Snapshot recovery must never copy the storage key"
    );
    private_fixture_write(
        &target,
        &bytes(&fixture.custody.join(format!("{label}.store.key"))),
    );
}

fn tree_fingerprint(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (Option<String>, bool)> {
    use sha2::{Digest, Sha256};
    fn visit(
        base: &Path,
        path: &Path,
        result: &mut std::collections::BTreeMap<std::path::PathBuf, (Option<String>, bool)>,
    ) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".lock"))
            {
                continue;
            }
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            assert!(!metadata.file_type().is_symlink());
            let digest = if metadata.is_dir() {
                visit(base, &path, result);
                None
            } else {
                assert!(metadata.is_file());
                Some(lowercase_hex(&Sha256::digest(bytes(&path))))
            };
            result.insert(
                path.strip_prefix(base).unwrap().to_owned(),
                (digest, metadata.permissions().readonly()),
            );
        }
    }
    let mut result = std::collections::BTreeMap::new();
    visit(root, root, &mut result);
    result
}

fn install_version_one_manifest(fixture: &V2, prepared_only: bool) {
    use hmac::{Hmac, KeyInit, Mac};
    #[derive(serde::Serialize)]
    struct VersionOneInventory {
        version: u32,
        authorization: String,
        kind: String,
        source_generation: Option<String>,
        files: std::collections::BTreeMap<String, String>,
    }
    #[derive(serde::Serialize)]
    struct VersionOneReceipt {
        inventory: VersionOneInventory,
        mac: Vec<u8>,
    }
    let path = fixture.snapshot();
    let saved: Value = serde_json::from_slice(&bytes(&path.join("receipt.json"))).unwrap();
    let mut files: std::collections::BTreeMap<String, String> =
        serde_json::from_value(saved["inventory"]["files"].clone()).unwrap();
    files.remove("-consumer.json");
    let pending = path.join("-consumer.json");
    if pending.exists() {
        clear_readonly(&pending);
        fs::remove_file(pending).unwrap();
    }
    let inventory = VersionOneInventory {
        version: 1,
        authorization: binding().digest(),
        kind: "snapshot".into(),
        source_generation: files.get(STORE).cloned(),
        files,
    };
    let key = bytes(&fixture.live(".store.key"));
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&key).unwrap();
    mac.update(b"telegram-mcp/custody-upgrade/v080\0");
    mac.update(&serde_json::to_vec(&inventory).unwrap());
    let manifest = serde_json::to_vec(&VersionOneReceipt {
        inventory,
        mac: mac.finalize().into_bytes().to_vec(),
    })
    .unwrap();
    for name in ["prepared.json", "receipt.json"] {
        let target = path.join(name);
        clear_readonly(&target);
        fs::write(&target, &manifest).unwrap();
        let mut permissions = fs::metadata(&target).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(target, permissions).unwrap();
    }
    if prepared_only {
        let receipt = path.join("receipt.json");
        clear_readonly(&receipt);
        fs::remove_file(receipt).unwrap();
    }
}

impl Drop for V2 {
    fn drop(&mut self) {
        fn writable_owned_files(directory: &Path) {
            let Ok(entries) = fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if metadata.file_type().is_symlink() {
                    continue;
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        continue;
                    }
                }
                if metadata.is_dir() {
                    writable_owned_files(&entry.path());
                } else if metadata.is_file() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ =
                            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
                    }
                    #[cfg(windows)]
                    {
                        let mut permissions = metadata.permissions();
                        permissions.set_readonly(false);
                        let _ = fs::set_permissions(entry.path(), permissions);
                    }
                }
            }
        }
        // Recovery now includes readonly backup files in nested fixture directories.
        // Only this temporary fixture is owned; never follow its link candidates.
        writable_owned_files(self.root.path());
    }
}
