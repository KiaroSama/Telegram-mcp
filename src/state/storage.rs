use super::State;
use anyhow::{Context, Result, bail};
use fs2::FileExt;
use rand::RngExt;
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};

const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;

/// Replacement succeeded, but its directory durability could not be confirmed.
/// Callers must fence use of a potentially different on-disk authorization.
#[derive(Debug)]
pub(crate) struct DurabilityUncertain;

impl std::fmt::Display for DurabilityUncertain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Private state replacement completed but durability is uncertain")
    }
}

impl std::error::Error for DurabilityUncertain {}

/// A failed append may still be present because truncation or its sync failed.
#[derive(Debug)]
pub(crate) struct AppendUncertain;
impl std::fmt::Display for AppendUncertain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Event append outcome is uncertain; inspect the feed before retrying")
    }
}
impl std::error::Error for AppendUncertain {}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    if path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        bail!("Private state directory must not be a symlink");
    }
    std::fs::create_dir_all(path).context("Cannot create private state directory")?;
    restrict(path, true)
}

pub(crate) fn restrict(path: &Path, directory: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(if directory { 0o700 } else { 0o600 }),
        )
        .context("Cannot restrict private state permissions")?;
    }
    #[cfg(target_os = "macos")]
    restrict_macos_acl(path)?;
    #[cfg(windows)]
    windows_acl::restrict(path, directory)?;
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, directory);
        bail!("Private state is unsupported on this operating system");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn restrict_macos_acl(path: &Path) -> Result<()> {
    use std::{
        ffi::{CString, c_char, c_int, c_void},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" {
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_set_file(path: *const c_char, kind: c_int, acl: *mut c_void) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    // Darwin ACL grants precede mode bits. Install an empty extended ACL,
    // removing both inherited grants and directory inheritance flags.
    // SAFETY: the path is NUL-terminated; the owned ACL is freed once after use.
    unsafe {
        let acl = acl_init(0);
        if acl.is_null() {
            return Err(std::io::Error::last_os_error())
                .context("Cannot construct a private macOS ACL");
        }
        let result = acl_set_file(path.as_ptr(), 0x100, acl);
        let error = std::io::Error::last_os_error();
        acl_free(acl);
        if result != 0 {
            return Err(error)
                .context("Cannot remove inherited macOS ACL grants from private state");
        }
    }
    Ok(())
}

pub(crate) fn ensure_independent_regular_file(file: &File) -> Result<()> {
    #[cfg(any(unix, windows))]
    const HARD_LINK: &str =
        "Existing secret-chat backup must be an independent file, not a hard link";

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file
            .metadata()
            .context("Cannot inspect secret-chat backup metadata")?;
        anyhow::ensure!(meta.is_file(), "Secret-chat path is not a regular file");
        anyhow::ensure!(meta.nlink() == 1, HARD_LINK);
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            GetFileInformationByHandle,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: file owns a live handle and info points to writable storage.
        let result = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
        anyhow::ensure!(result != 0, "Cannot inspect secret-chat backup metadata");
        // SAFETY: The call initialized info when it returned success.
        let info = unsafe { info.assume_init() };
        anyhow::ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Secret-chat path contains a reparse point"
        );
        anyhow::ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0,
            "Secret-chat path is not a regular file"
        );
        anyhow::ensure!(info.nNumberOfLinks == 1, HARD_LINK);
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        bail!("Independent backup verification is unsupported on this operating system")
    }
}

fn options(read: bool, write: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(read).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT opens the link itself, never its target.
        options.custom_flags(0x0020_0000);
    }
    options
}

impl State {
    pub(crate) fn touch_event_feed(&self) -> Result<std::path::PathBuf> {
        let _lock = self.state_lock()?;
        let path = self.resolved_event_feed_path()?;
        if let Some(parent) = path.parent()
            && !parent.exists()
        {
            private_directory(parent)?;
        }
        if let Ok(meta) = path.symlink_metadata()
            && (!meta.is_file() || meta.file_type().is_symlink())
        {
            bail!("Event feed path is not a regular file");
        }
        let file = options(true, true)
            .create(true)
            .truncate(false)
            .open(&path)
            .context("Cannot create event feed file")?;
        if !file.metadata()?.is_file() {
            bail!("Event feed path is not a regular file");
        }
        restrict(&path, false)?;
        Ok(path)
    }

    pub(crate) fn read_json_path_unlocked(&self, path: &Path, default: Value) -> Result<Value> {
        let mut file = match options(true, false).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(default),
            Err(_) => bail!("Cannot read private state record; existing data was preserved"),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_STATE_BYTES {
            bail!("Private state record is invalid or exceeds its byte budget");
        }
        let mut bytes = Vec::new();
        std::io::Read::take(&mut file, MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            bail!("Private state record exceeds its byte budget");
        }
        let text = std::str::from_utf8(&bytes)
            .context("Private state record must be UTF-8; existing bytes were preserved")?;
        serde_json::from_str(text)
            .context("Private state record is corrupt; existing bytes were preserved")
    }

    pub(crate) fn write_json_path_unlocked(&self, path: &Path, value: &Value) -> Result<()> {
        let parent = path
            .parent()
            .context("Private state record has no parent directory")?;
        if !parent.exists() {
            private_directory(parent)?;
        }
        if let Ok(meta) = path.symlink_metadata()
            && (!meta.is_file() || meta.file_type().is_symlink())
        {
            bail!("Private state target is not a regular file");
        }
        let bytes = serde_json::to_vec_pretty(value)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            bail!("Private state record exceeds its byte budget");
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        restrict(temp.path(), false)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        let temp_path = temp.into_temp_path();
        let outcome = replace_and_sync(&temp_path, path, || {
            #[cfg(all(test, unix))]
            if self.take_directory_sync_failure_for_test() {
                return Err(std::io::Error::other(
                    "Simulated parent directory sync failure",
                ));
            }
            sync_directory(parent)
        });
        if outcome.is_ok() {
            std::mem::forget(temp_path);
        }
        outcome
    }

    pub(crate) fn append_event_line(&self, value: &Value) -> Result<()> {
        let _lock = self.state_lock()?;
        let mut value = value.clone();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        value
            .as_object_mut()
            .context("An event summary must be an object")?
            .insert("ts".to_owned(), serde_json::json!(now));
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() > 65_536 {
            bail!("Event summary exceeds the byte budget");
        }
        let max_bytes = super::events::positive_limit("TELEGRAM_EVENT_FEED_MAX_BYTES", 8_388_608);
        let max_age = super::events::positive_limit("TELEGRAM_EVENT_FEED_MAX_AGE_SECONDS", 604_800);
        if bytes.len() as u64 + 1 > max_bytes {
            bail!("Event summary exceeds the configured feed byte budget");
        }
        let path = self.resolved_event_feed_path()?;
        let rotated = rotated_feed_path(&path);
        if let Ok(meta) = rotated.symlink_metadata() {
            if !meta.is_file() || meta.file_type().is_symlink() {
                bail!("Rotated event feed is not a regular file");
            }
            repair_feed_tail(&rotated)?;
            if feed_expired(&rotated, max_age)? {
                std::fs::remove_file(&rotated)?;
            }
        }
        if let Ok(meta) = path.symlink_metadata() {
            if !meta.is_file() || meta.file_type().is_symlink() {
                bail!("Event feed is not a regular file");
            }
            let committed_length = repair_feed_tail(&path)?;
            if committed_length + bytes.len() as u64 + 1 > max_bytes
                || feed_expired(&path, max_age)?
            {
                if rotated.exists() {
                    std::fs::remove_file(&rotated)?;
                }
                std::fs::rename(&path, &rotated)?;
            }
        }
        let mut file = options(true, true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        if !file.metadata()?.is_file() {
            bail!("Event feed is not a regular file");
        }
        restrict(&path, false)?;
        append_transaction(&mut file, |file| {
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_data()
        })
    }

    pub(crate) fn maintain_event_feed(&self) -> Result<()> {
        let _lock = self.state_lock()?;
        let max_age = super::events::positive_limit("TELEGRAM_EVENT_FEED_MAX_AGE_SECONDS", 604_800);
        let path = self.resolved_event_feed_path()?;
        let rotated = rotated_feed_path(&path);
        for target in [path, rotated] {
            if target.exists() {
                repair_feed_tail(&target)?;
                if feed_expired(&target, max_age)? {
                    std::fs::remove_file(target)?;
                }
            }
        }
        Ok(())
    }
    fn local_path(&self, name: &str) -> Result<std::path::PathBuf> {
        let path = Path::new(name);
        if path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
            || path.components().count() != 1
        {
            bail!("A state record must have a single local filename");
        }
        Ok(self.root.join(path))
    }

    pub(crate) fn read_json_unlocked(&self, name: &str, default: Value) -> Result<Value> {
        let path = self.local_path(name)?;
        let mut file = match options(true, false).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(default),
            Err(_) => bail!("Cannot read private state record; existing data was preserved"),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            bail!("Invalid or oversized private state record");
        }
        restrict(&path, false)?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            bail!("Private state record exceeded its byte limit");
        }
        let text = std::str::from_utf8(&bytes).context("Private state record is not UTF-8")?;
        serde_json::from_str(text)
            .context("Private state record is invalid JSON; existing data was preserved")
    }

    pub(crate) fn state_lock(&self) -> Result<File> {
        let path = self.local_path("state.lock")?;
        let lock = options(true, true)
            .create(true)
            .truncate(false)
            .open(&path)
            .context("Cannot open private state lock")?;
        if !lock.metadata()?.is_file() {
            bail!("Private state lock is not a regular file");
        }
        restrict(&path, false)?;
        // Session persistence and local metadata share a short critical section.
        // Retry contention instead of turning an unrelated alias update into an
        // authorization storage failure. No await or network work holds this lock.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match FileExt::try_lock_exclusive(&lock) {
                Ok(()) => break,
                Err(error)
                    if error.raw_os_error().is_some_and(|code| {
                        fs2::lock_contended_error().raw_os_error() == Some(code)
                    }) && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(_) => bail!("Private state is busy; retry the operation"),
            }
        }
        Ok(lock)
    }

    pub fn read_json(&self, name: &str, default: Value) -> Result<Value> {
        let _lock = self.state_lock()?;
        self.read_json_unlocked(name, default)
    }

    pub fn write_json(&self, name: &str, value: &Value) -> Result<()> {
        let _lock = self.state_lock()?;
        self.write_json_unlocked(name, value)
    }

    pub fn update_json<T>(
        &self,
        name: &str,
        default: Value,
        update: impl FnOnce(&mut Value) -> Result<T>,
    ) -> Result<T> {
        let _lock = self.state_lock()?;
        let mut value = self.read_json_unlocked(name, default)?;
        let result = update(&mut value)?;
        self.write_json_unlocked(name, &value)?;
        Ok(result)
    }

    pub(crate) fn write_json_unlocked(&self, name: &str, value: &Value) -> Result<()> {
        match self
            .root
            .join("account-rename-transaction.json")
            .symlink_metadata()
        {
            Ok(_) => {
                if !crate::account_manager::cleanup_completed_rename_locked(self)? {
                    bail!("Account rename recovery is pending; private state writes are paused");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                bail!("Cannot verify the account rename journal; private state writes are paused")
            }
        }
        self.write_json_transaction_unlocked(name, value)
    }

    /// Trusted transaction apply/recovery only, while the caller holds state_lock.
    /// Ordinary mutation paths must use the fenced writer above.
    pub(crate) fn write_json_transaction_unlocked(&self, name: &str, value: &Value) -> Result<()> {
        let destination = self.local_path(name)?;
        if destination
            .symlink_metadata()
            .is_ok_and(|meta| !meta.is_file() || meta.file_type().is_symlink())
        {
            bail!("Refusing to replace a nonregular private state record");
        }
        let mut bytes = serde_json::to_vec_pretty(value)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_STATE_BYTES {
            bail!("Private state record exceeds its byte limit");
        }
        // Refuse an unsupported volume before a new journal or record exists.
        // Repeating the same real barrier after replacement confirms publication.
        #[cfg(windows)]
        sync_directory(&self.root)
            .context("Private state requires an accessible NTFS directory on Windows")?;
        let temporary = self
            .root
            .join(format!(".pending-{:016x}.tmp", rand::rng().random::<u64>()));
        let result = (|| -> Result<()> {
            let mut file = options(false, true).create_new(true).open(&temporary)?;
            restrict(&temporary, false)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            replace_and_sync(&temporary, &destination, || {
                #[cfg(test)]
                if self.take_directory_sync_failure_for_test() {
                    return Err(std::io::Error::other(
                        "Synthetic post-replacement directory sync failure",
                    ));
                }
                sync_directory(&self.root)
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

/// Confirm directory-entry metadata independently of file-content flushing.
/// Files must be flushed before replacement. Windows MS-FSA 2.1.5.7 specifies
/// DirectoryStream persistence, but Appendix A footnote 80 limits it to NTFS:
/// other filesystems may report success while performing no directory flush.
pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    let directory = File::open(path)?;
    #[cfg(windows)]
    let directory = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        // FlushFileBuffers requires GENERIC_WRITE. BACKUP_SEMANTICS admits an
        // owned directory; no volume handle or privilege enabling is requested.
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
    };
    if !directory.metadata()?.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "The durability barrier requires a directory",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
        let mut file_system = [0u16; 256];
        // SAFETY: this owned handle stays open; the name buffer is writable for
        // its stated capacity and all omitted optional outputs are null.
        if unsafe {
            GetVolumeInformationByHandleW(
                directory.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                file_system.as_mut_ptr(),
                file_system.len() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let end = file_system
            .iter()
            .position(|unit| *unit == 0)
            .ok_or_else(|| std::io::Error::other("Filesystem name was not terminated"))?;
        if !String::from_utf16_lossy(&file_system[..end]).eq_ignore_ascii_case("NTFS") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Durable Windows directory transactions require NTFS",
            ));
        }
    }
    directory.sync_all()
}

pub(super) fn replace_and_sync(
    temporary: &Path,
    destination: &Path,
    sync: impl FnOnce() -> std::io::Result<()>,
) -> Result<()> {
    std::fs::rename(temporary, destination)
        .context("Cannot atomically replace private state record")?;
    sync().context(DurabilityUncertain)
}

/// The state lock serializes writers. A failed append must not poison the next
/// expiry check, including failures after a prefix or after the final newline.
pub(super) fn append_transaction(
    file: &mut File,
    append: impl FnOnce(&mut File) -> std::io::Result<()>,
) -> Result<()> {
    let committed_length = file.seek(SeekFrom::End(0))?;
    if let Err(error) = append(file) {
        file.set_len(committed_length)
            .and_then(|()| file.sync_data())
            .context(AppendUncertain)?;
        return Err(error).context("Event append failed; previous records were restored");
    }
    Ok(())
}

/// Recover only the uncommitted, bounded tail left by an interrupted append.
/// Newline-terminated records are never rewritten, even if corrupt. A complete
/// final JSON object is preserved by adding its missing separator.
fn rotated_feed_path(path: &Path) -> std::path::PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    std::path::PathBuf::from(os)
}

fn repair_feed_tail(path: &Path) -> Result<u64> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        bail!("Event feed is not a regular file");
    }
    let mut file = options(true, true).open(path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(65_537);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    Read::by_ref(&mut file)
        .take(65_538)
        .read_to_end(&mut tail)?;
    if file.metadata()?.len() != length || tail.len() as u64 != length - start {
        bail!("Event feed changed during recovery; existing bytes were preserved");
    }
    if tail.is_empty() || tail.last() == Some(&b'\n') {
        return Ok(length);
    }
    let after_separator = match tail.iter().rposition(|byte| *byte == b'\n') {
        Some(index) => index + 1,
        None if start == 0 => 0,
        None => bail!("Event feed tail exceeds its byte budget; existing bytes were preserved"),
    };
    let fragment = &tail[after_separator..];
    if fragment.len() > 65_536 {
        bail!("Event feed tail exceeds its byte budget; existing bytes were preserved");
    }
    if serde_json::from_slice::<Value>(fragment).is_ok_and(|value| value.is_object()) {
        append_transaction(&mut file, |file| {
            file.write_all(b"\n")?;
            file.sync_data()
        })?;
        Ok(length + 1)
    } else {
        let committed_length = start + after_separator as u64;
        file.set_len(committed_length)?;
        file.sync_data()?;
        Ok(committed_length)
    }
}

fn feed_expired(path: &Path, max_age: u64) -> Result<bool> {
    let file = options(true, false).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("Event feed is not a regular file");
    }
    let mut first = String::new();
    BufReader::new(file).take(65_537).read_line(&mut first)?;
    if first.trim_end_matches('\n').len() > 65_536 {
        bail!("Event feed record exceeds its byte budget");
    }
    if first.trim().is_empty() {
        return Ok(metadata.modified()?.elapsed().unwrap_or_default().as_secs() > max_age);
    }
    let record: Value = serde_json::from_str(&first)
        .context("Event feed first record is invalid; existing bytes were preserved")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    Ok(record["ts"]
        .as_f64()
        .filter(|value| value.is_finite())
        .map(|timestamp| now - timestamp > max_age as f64)
        .unwrap_or(metadata.modified()?.elapsed().unwrap_or_default().as_secs() > max_age))
}

#[cfg(windows)]
mod windows_acl {
    use anyhow::{Result, bail};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn SetFileSecurityW(path: *const u16, information: u32, descriptor: *const c_void) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    pub fn restrict(path: &Path, directory: bool) -> Result<()> {
        // A protected DACL grants access to the object's owner and SYSTEM only.
        // Owner Rights avoids trusting an environment-provided username or shell.
        let sddl = if directory {
            "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)"
        } else {
            "D:P(A;;FA;;;OW)(A;;FA;;;SY)"
        };
        let text: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: strings are nul-terminated UTF-16; out-pointer is writable. The
        // descriptor is freed exactly once after SetFileSecurityW finishes.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0
            {
                bail!("Cannot construct a private Windows security descriptor");
            }
            let ok = SetFileSecurityW(wide.as_ptr(), 0x8000_0004, descriptor);
            LocalFree(descriptor);
            if ok == 0 {
                bail!("Cannot restrict private Windows state permissions");
            }
        }
        Ok(())
    }
}
