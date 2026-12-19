//! End-to-end native helper checks: explicit source, destination, exit and private log.
use std::{fs, path::Path, process::Command};

fn temporary_root() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_Numera-Telegram-mcp"));
    let files = root.join("files");
    fs::create_dir_all(&files).unwrap();
    command
        .arg("operator-plugin")
        .current_dir(root)
        .env_remove("TELEGRAM_ENV_FILE")
        .env_remove("NUMERA_TELEGRAM_MCP_LOG_FILE")
        .env_remove("NUMERA_TELEGRAM_MCP_LOG_MAX_BYTES")
        .env("TELEGRAM_STATE_DIR", root.join("private-state"))
        .env(
            "TELEGRAM_FILE_ROOTS",
            serde_json::to_string(&[files]).unwrap(),
        )
        .arg("--source")
        .arg(env!("CARGO_MANIFEST_DIR"));
    command
}

#[test]
fn native_installer_cli_uses_explicit_source_and_preserves_collision() {
    let root = temporary_root();
    let project = root.path().join("target workspace");
    let skills = project.join(".opencode/skills");
    fs::create_dir_all(&skills).unwrap();
    let stale = skills.join(".mcp.json");
    fs::write(
        &stale,
        br#"{"mcpServers":{"Numera-Telegram-mcp":{"command":"Numera-Telegram-mcp","args":[]}}}"#,
    )
    .unwrap();
    let run = command(root.path())
        .args(["install", "--client", "opencode", "--project"])
        .arg(&project)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        String::from_utf8(run.stdout)
            .unwrap()
            .contains("Installed six complete skills")
    );
    assert!(!stale.exists());
    assert_eq!(fs::read_dir(&skills).unwrap().count(), 6);
    let again = command(root.path())
        .args(["install", "--client", "opencode", "--project"])
        .arg(&project)
        .output()
        .unwrap();
    assert!(!again.status.success());
    assert!(
        String::from_utf8(again.stderr)
            .unwrap()
            .contains("not overwritten")
    );
    assert_eq!(
        fs::read_dir(project.join(".opencode/skills"))
            .unwrap()
            .count(),
        6
    );
    let log = fs::read_to_string(root.path().join("private-state/mcp.log")).unwrap();
    assert!(log.contains("Operator guidance operation completed"));
    assert!(log.contains("Operator helper refused or failed"));
}

#[test]
fn native_packager_cli_creates_a_real_archive_without_runtime_state() {
    let root = temporary_root();
    fs::write(root.path().join(".env"), [0xff, 0xfe]).unwrap();
    let output = root.path().join("operator.zip");
    let run = command(root.path())
        .args(["package", "--client", "portable", "--output"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let mut archive = zip::ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
    assert_eq!(archive.len(), 36);
    for name in [
        ".agents/plugins/marketplace.json",
        ".cursor-plugin/marketplace.json",
        ".antigravity-plugin/plugin.json",
        ".copilot-plugin/plugin.json",
        ".devin-plugin/plugin.json",
        ".hermes-plugin/INSTALL.md",
        ".hermes-plugin/plugin.yaml",
        ".kimi-plugin/plugin.json",
        ".muse-plugin/marketplace.json",
        ".muse-plugin/plugin.json",
        ".opencode/INSTALL.md",
        ".opencode/opencode.json",
        ".pi/extensions/INSTALL.md",
        "dev.kiro/INSTRUCTIONS.md",
        "gemini-extension.json",
        "package.json",
    ] {
        archive
            .by_name(&format!("numera-telegram-operator/{name}"))
            .unwrap();
    }
    for name in archive.file_names() {
        let name = name.unwrap();
        assert!(
            !name.ends_with(".env")
                && !name.contains("private-state")
                && !name.ends_with(".session")
        );
        assert!(!matches!(
            name.rsplit('/').next(),
            Some("mcp.json" | ".mcp.json" | "mcp_config.json")
        ));
    }
}

#[test]
fn native_installer_cli_routes_new_project_clients_without_registering_plugins() {
    let root = temporary_root();
    for (client, target) in [
        ("copilot", ".github/skills"),
        ("vscode", ".github/skills"),
        ("pi", ".agents/skills"),
        ("gemini", ".agents/skills"),
        ("openclaw", "skills"),
    ] {
        let project = root.path().join(client);
        let run = command(root.path())
            .args(["install", "--client", client, "--project"])
            .arg(&project)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{client}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let skills = project.join(target);
        assert_eq!(fs::read_dir(&skills).unwrap().count(), 6, "{client}");
        assert!(skills.join("bot-clone/SKILL.md").is_file(), "{client}");
        assert!(!project.join("plugin.json").exists(), "{client}");
    }
    let project = root.path().join("unknown client");
    let run = command(root.path())
        .args(["install", "--client", "invalid", "--project"])
        .arg(&project)
        .output()
        .unwrap();
    assert!(!run.status.success());
    assert!(!project.exists());
}

#[test]
fn native_installer_cli_requires_an_explicit_destination() {
    let root = temporary_root();
    let run = command(root.path()).arg("install").output().unwrap();
    assert!(!run.status.success());
    assert!(
        String::from_utf8(run.stderr)
            .unwrap()
            .contains("Choose --project")
    );
    assert!(!root.path().join(".agents").exists());
}
