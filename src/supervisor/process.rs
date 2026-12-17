//! Checkout-scoped server process recognition and cross-platform takeover helpers.
#![forbid(unsafe_code)]

use crate::account_manager::interactive::server;
use anyhow::Result;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

fn same_path(left: &Path, right: &Path) -> bool {
    matches!(
        (std::fs::canonicalize(left), std::fs::canonicalize(right)),
        (Ok(a), Ok(b)) if a == b
    )
}

fn powershell_launcher_args<'a>(root: &Path, mut args: &'a [OsString]) -> Option<&'a [OsString]> {
    while let Some((option, rest)) = args.split_first() {
        match option.to_str()?.to_ascii_lowercase().as_str() {
            "-file" | "-f" | "-fi" | "-fil" => {
                let (script, forwarded) = rest.split_first()?;
                return same_path(Path::new(script), &root.join("start-mcp.ps1"))
                    .then_some(forwarded);
            }
            "-nologo" | "-nol" | "-noprofile" | "-nop" | "-noninteractive" | "-noni"
            | "-noexit" | "-noe" | "-interactive" | "-i" | "-sta" | "-mta" => args = rest,
            "-executionpolicy" | "-ep" | "-ex" | "-windowstyle" | "-w" | "-workingdirectory"
            | "-wd" | "-inputformat" | "-inp" | "-if" | "-outputformat" | "-o" | "-of" => {
                args = rest.get(1..)?;
            }
            _ => return None,
        }
    }
    None
}

fn posix_shell_launcher_args<'a>(root: &Path, mut args: &'a [OsString]) -> Option<&'a [OsString]> {
    let target = root.join("start-mcp.sh");
    while let Some((arg, rest)) = args.split_first() {
        let text = arg.to_str()?;
        if text == "-c" || text.starts_with("-c") {
            return None;
        }
        if text == "--" {
            let (script, forwarded) = rest.split_first()?;
            return same_path(Path::new(script), &target).then_some(forwarded);
        }
        if text.starts_with('-') && text.len() > 1 {
            args = rest;
            continue;
        }
        return same_path(Path::new(text), &target).then_some(rest);
    }
    None
}

/// Returns `Some(forwarded_args)` when `image` + `args` is a checkout-owned MCP server
/// (`Numera-Telegram-mcp serve|supervise`, `start-mcp.ps1`, or `start-mcp.sh`).
pub fn service_args<'a>(root: &Path, image: &Path, args: &'a [OsString]) -> Option<&'a [OsString]> {
    let raw_name = image.file_name()?;
    let name = raw_name.to_str()?.to_ascii_lowercase();
    let args = args.get(1..)?;
    match name.as_str() {
        "pwsh.exe" | "powershell.exe" | "pwsh" => powershell_launcher_args(root, args),
        "sh" | "bash" | "dash" | "zsh" => posix_shell_launcher_args(root, args),
        "numera-telegram-mcp.exe" | "numera-telegram-mcp" => {
            let command = match args.first()? {
                arg if arg == "--config" => args.get(2),
                arg if arg.as_encoded_bytes().starts_with(b"--config=") => args.get(1),
                arg => Some(arg),
            };
            (command
                .and_then(|c| c.to_str())
                .is_some_and(|c| matches!(c, "serve" | "supervise"))
                && ["", "bin", "target/release", "target/debug"]
                    .into_iter()
                    .any(|dir| same_path(&root.join(dir).join(raw_name), image)))
            .then_some(args)
        }
        _ => None,
    }
}

/// Extracts `--config <path>` or `--config=<path>` before `--`.
pub fn config_argument(args: &[OsString]) -> Option<PathBuf> {
    for (index, arg) in args.iter().enumerate() {
        if arg == "--" {
            break;
        }
        if arg == "--config" {
            return args.get(index + 1).map(PathBuf::from);
        }
        if let Some(value) = arg.to_str().and_then(|text| text.strip_prefix("--config=")) {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// Stops all other running checkout server/supervisor instances before taking over.
pub fn stop_other_instances(root: &Path) -> Result<bool> {
    Ok(server::stop(root)?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_native_serve_supervise_and_posix_or_ps_shims() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join(if cfg!(windows) {
            "Numera-Telegram-mcp.exe"
        } else {
            "Numera-Telegram-mcp"
        });
        std::fs::write(&exe, b"").unwrap();
        let sh = root.join("start-mcp.sh");
        std::fs::write(&sh, b"").unwrap();

        let sup: Vec<OsString> = ["Numera-Telegram-mcp", "--config", "a.env", "supervise"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(
            service_args(root, &exe, &sup).and_then(config_argument),
            Some(PathBuf::from("a.env"))
        );

        let sh_args: Vec<OsString> = [
            OsString::from("sh"),
            sh.as_os_str().to_os_string(),
            OsString::from("--config=b.env"),
        ]
        .to_vec();
        assert_eq!(
            service_args(root, Path::new("/bin/sh"), &sh_args).and_then(config_argument),
            Some(PathBuf::from("b.env"))
        );

        let foreign: Vec<OsString> = ["sh", "-c", sh.to_str().unwrap()]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert!(service_args(root, Path::new("/bin/sh"), &foreign).is_none());
    }
}
