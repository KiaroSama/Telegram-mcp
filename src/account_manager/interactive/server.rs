use std::path::PathBuf;
#[cfg(not(any(windows, unix)))]
use {anyhow::Result, std::path::Path};

pub(crate) struct StoppedService {
    pub(crate) config: Option<PathBuf>,
}

#[cfg(windows)]
#[path = "server_windows.rs"]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{running, start, stop};

#[cfg(unix)]
#[path = "server_unix.rs"]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{running, start, stop};

#[cfg(not(any(windows, unix)))]
pub(crate) fn running(_: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn stop(_: &Path) -> Result<Option<StoppedService>> {
    Ok(None)
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn start(_: &Path, _: &Path, _: &[String]) -> Result<u32> {
    anyhow::bail!("Process supervision is not supported on this platform")
}
