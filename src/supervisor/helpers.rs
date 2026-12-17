//! Pure helper logic for `supervise`, matching the `rust-anything` validated spec.
#![forbid(unsafe_code)]

use anyhow::{Result, bail};

fn ps_eq_ignore_case(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
}

/// Returns the reason launcher file logging is disabled, or `None` if enabled.
pub fn log_disabled_reason(
    no_log_flag: bool,
    log_to_file_flag: bool,
    env_value: &str,
) -> Option<&'static str> {
    if no_log_flag {
        return Some("disabled by --no-log-to-file");
    }
    if log_to_file_flag {
        return None;
    }
    if ["0", "false", "no", "off"]
        .iter()
        .any(|v| ps_eq_ignore_case(env_value, v))
    {
        return Some("disabled by NUMERA_TELEGRAM_MCP_LAUNCHER_LOG");
    }
    None
}

/// Resolves `--config <path>` / `--config=<path>` from raw arguments, falling back to `fallback_env`.
pub fn config_selector(arguments: &[String], fallback_env: &str) -> Result<String> {
    let mut selector = String::new();
    let mut index = 0usize;
    while index < arguments.len() {
        let arg = &arguments[index];
        if ps_eq_ignore_case(arg, "--config") {
            if index + 1 >= arguments.len() {
                bail!("--config requires a configuration path.");
            }
            index += 1;
            selector = arguments[index].clone();
        } else if arg
            .as_bytes()
            .get(..9)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"--config="))
        {
            selector = arg[9..].to_string();
        }
        index += 1;
    }
    if selector.trim().is_empty() {
        selector = fallback_env.to_owned();
    }
    Ok(selector)
}

/// Returns `true` only when the process is run interactively by a human (never non-interactive/redirected).
pub fn is_opened_by_person(args: &[String], stdin_is_terminal: bool) -> bool {
    if !stdin_is_terminal {
        return false;
    }
    for item in args {
        let lower = item.to_lowercase();
        if lower.starts_with("-noni")
            || lower.starts_with("/noni")
            || lower == "--non-interactive"
            || lower == "--no-takeover"
        {
            return false;
        }
    }
    true
}

/// Selects oldest log filenames to prune while keeping `latest_name` and the newest `keep` total entries.
pub fn select_stale_log_names(names: &[String], keep: usize, latest_name: &str) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let mut ordered = names.to_vec();
    ordered.sort_by(|a, b| {
        let a_latest = ps_eq_ignore_case(a, latest_name);
        let b_latest = ps_eq_ignore_case(b, latest_name);
        a_latest
            .cmp(&b_latest)
            .then_with(|| a.encode_utf16().cmp(b.encode_utf16()))
    });
    let drop_count = ordered.len().saturating_sub(keep);
    ordered.into_iter().take(drop_count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_preserve_config_and_retention_rules() {
        assert_eq!(
            log_disabled_reason(true, false, ""),
            Some("disabled by --no-log-to-file")
        );
        assert_eq!(log_disabled_reason(false, true, "off"), None);
        assert_eq!(
            log_disabled_reason(false, false, "OFF"),
            Some("disabled by NUMERA_TELEGRAM_MCP_LAUNCHER_LOG")
        );
        assert_eq!(
            config_selector(&["--config=custom.env".into()], ".env").unwrap(),
            "custom.env"
        );
        assert!(config_selector(&["--config".into()], ".env").is_err());
        assert!(is_opened_by_person(
            &["--config".into(), ".env".into()],
            true
        ));
        assert!(!is_opened_by_person(&["-NonInteractive".into()], true));
        assert!(!is_opened_by_person(&[], false));
        let names = (1..=12)
            .map(|d| format!("start-mcp_2000-01-{d:02}_00-00-00_UTC.log"))
            .collect::<Vec<_>>();
        let stale = select_stale_log_names(&names, 10, &names[0]);
        assert_eq!(stale.len(), 2);
        assert!(!stale.contains(&names[0]));
    }
}
