use super::*;

fn launch(checkout: &Checkout, script: &str, args: &[&str], input: &str) -> Output {
    run(
        checkout
            .launcher_command(script)
            .env("NUMERA_TELEGRAM_MCP_BINARY", NATIVE)
            .args(args),
        input,
    )
}

#[test]
fn manager_launcher_executes_native_menu_with_relative_state_and_utf8() {
    let checkout = Checkout::new();
    let config = checkout.root().join("config with spaces.env");
    fs::write(&config, "TELEGRAM_SESSION_NAME_WORK=native\n").unwrap();
    fs::write(checkout.env_file(), "TELEGRAM_STATE_DIR='local state'\n").unwrap();
    let (text, _) = success(launch(
        &checkout,
        "Manage-Accounts.ps1",
        &["--config", "config with spaces.env"],
        "1\nexit\n",
    ));
    assert!(text.contains("Numera Telegram mcp account manager"));
    assert!(text.contains("1. work"));
    assert!(checkout.state().is_dir());
    let files = checkout.files("logs", "Manage-Accounts_");
    assert_eq!(files.len(), 1);
    let text = fs::read_to_string(&files[0]).unwrap();
    assert!(text.contains("UTC] [INFO] [accounts]"));
    assert!(text.contains("exit code 0"));
    assert!(!text.contains("=native"));
    assert_private(&files[0]);
}

#[test]
fn server_launcher_uses_dotenv_and_keeps_protocol_out_of_private_log() {
    let checkout = Checkout::new();
    fs::write(checkout.env_file(), "TELEGRAM_STATE_DIR=\"local state\"\n").unwrap();
    let (stdout, _stderr) = success(launch(&checkout, "start-mcp.ps1", &["--help"], ""));
    assert!(stdout.contains("Usage: Numera-Telegram-mcp.exe supervise"));
    let log_path =
        numera_telegram_mcp::supervisor::lock::prepare_log_file(&checkout.state().join("logs"))
            .unwrap();
    assert!(log_path.is_file());
    assert_private(&log_path);
}

#[test]
fn process_state_override_wins_and_both_logging_opt_outs_write_nothing() {
    for use_flag in [true, false] {
        let checkout = Checkout::new();
        fs::write(checkout.env_file(), "TELEGRAM_STATE_DIR='ignored state'\n").unwrap();
        let mut command = checkout.launcher_command("start-mcp.ps1");
        command
            .env("NUMERA_TELEGRAM_MCP_BINARY", NATIVE)
            .env("TELEGRAM_STATE_DIR", checkout.state());
        if use_flag {
            command.arg("-NoLogToFile");
        } else {
            command.env("NUMERA_TELEGRAM_MCP_LAUNCHER_LOG", "off");
        }
        let (stdout, _stderr) = success(run(command.arg("--help"), ""));
        assert!(stdout.contains("Usage: Numera-Telegram-mcp.exe supervise"));
        let reason = numera_telegram_mcp::supervisor::helpers::log_disabled_reason(
            use_flag,
            false,
            if use_flag { "" } else { "off" },
        );
        assert!(reason.is_some());
        assert!(checkout.files("local state/logs", "start-mcp_").is_empty());
        assert!(!checkout.root().join("ignored state").exists());
    }
}

#[test]
fn both_launchers_use_only_bin_or_a_validated_override() {
    let checkout = Checkout::new();
    fs::write(checkout.env_file(), "TELEGRAM_STATE_DIR='local state'\n").unwrap();
    let filename = "Numera-Telegram-mcp.exe";
    let release = checkout.root().join("target/release");
    fs::create_dir_all(&release).unwrap();
    fs::hard_link(NATIVE, release.join(filename))
        .or_else(|_| fs::copy(NATIVE, release.join(filename)).map(|_| ()))
        .unwrap();
    for (script, flags) in [
        ("Manage-Accounts.ps1", &[][..]),
        ("start-mcp.ps1", &["-NoLogToFile"][..]),
    ] {
        let output = run(
            checkout.launcher_command(script).args(flags).arg("--help"),
            "",
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("bin/Numera-Telegram-mcp.exe"));
    }
    let bin = checkout.root().join("bin");
    fs::create_dir(&bin).unwrap();
    fs::rename(release.join(filename), bin.join(filename)).unwrap();
    fs::write(release.join(filename), b"must not launch").unwrap();
    for (script, usage, flags) in [
        (
            "Manage-Accounts.ps1",
            "Usage: Numera-Telegram-mcp.exe manage",
            &[][..],
        ),
        (
            "start-mcp.ps1",
            "Usage: Numera-Telegram-mcp.exe supervise",
            &["-NoLogToFile"][..],
        ),
    ] {
        let (stdout, _) = success(run(
            checkout.launcher_command(script).args(flags).arg("--help"),
            "",
        ));
        assert!(stdout.contains(usage));
        for invalid in [checkout.root().join("missing.exe"), bin.clone()] {
            let output = run(
                checkout
                    .launcher_command(script)
                    .args(flags)
                    .env("NUMERA_TELEGRAM_MCP_BINARY", invalid),
                "",
            );
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("NUMERA_TELEGRAM_MCP_BINARY"));
        }
    }
}

#[test]
fn start_launcher_forwards_native_failure() {
    let checkout = Checkout::new();
    let output = launch(
        &checkout,
        "start-mcp.ps1",
        &["-NoLogToFile", "--not-a-server-option"],
        "",
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("--not-a-server-option")
    );
    assert!(
        checkout
            .files("xdg state/numera-telegram-mcp/logs", "start-mcp_")
            .is_empty()
    );
}

#[test]
fn generated_environment_and_backups_have_a_protected_owner_only_acl() {
    let checkout = Checkout::new();
    success(checkout.native(&["manage"], "\nexit\n"));
    assert_private(&checkout.env_file());
    fs::write(
        checkout.env_file(),
        "TELEGRAM_STATE_DIR='local state'\nTELEGRAM_SESSION_NAME_WORK=native\n",
    )
    .unwrap();
    let planted = run(
        checkout
            .command("icacls.exe")
            .arg(checkout.env_file())
            .args(["/grant", "*S-1-1-0:(R)"]),
        "",
    );
    assert!(planted.status.success());
    success(checkout.native(&["manage"], "4\n1\nsecond\n\nexit\n"));
    let backups = checkout.files(".", ".env.backup-");
    assert_eq!(backups.len(), 1);
    assert_private(&checkout.env_file());
    assert_private(&backups[0]);
}

#[test]
fn launcher_logs_prune_oldest_main_and_rotated_runs() {
    let checkout = Checkout::new();
    fs::write(checkout.env_file(), "TELEGRAM_STATE_DIR='local state'\n").unwrap();
    let logs = checkout.state().join("logs");
    fs::create_dir_all(&logs).unwrap();
    for day in 1..=15 {
        let name = format!("start-mcp_2000-01-{day:02}_00-00-00_UTC.log");
        fs::write(logs.join(&name), "old fixture").unwrap();
        fs::write(logs.join(format!("{name}.1")), "rotated fixture").unwrap();
    }
    let created = numera_telegram_mcp::supervisor::lock::prepare_log_file(&logs).unwrap();
    assert!(created.is_file());
    let files = checkout.files("local state/logs", "start-mcp_");
    let count = |suffix: &str| {
        files
            .iter()
            .filter(|path| path.to_string_lossy().ends_with(suffix))
            .count()
    };
    assert_eq!(count(".log"), 10);
    assert_eq!(count(".log.1"), 9);
    assert!(!logs.join("start-mcp_2000-01-06_00-00-00_UTC.log").exists());
    assert!(
        !logs
            .join("start-mcp_2000-01-06_00-00-00_UTC.log.1")
            .exists()
    );
}

#[test]
fn manager_restarts_only_its_checkout_after_success_and_failed_rename() {
    for occupied in [false, true] {
        let checkout = Checkout::new();
        let other = Checkout::new();
        for fixture in [&checkout, &other] {
            fs::write(
                fixture.env_file(),
                "TELEGRAM_STATE_DIR='local state'\nTELEGRAM_HTTP_BIND='127.0.0.1:0'\nTELEGRAM_SESSION_NAME_WORK=native\n",
            )
            .unwrap();
            fs::write(
                fixture.root().join("start-mcp.ps1"),
                "[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'ready'), 'ready')\nStart-Sleep -Seconds 120\n",
            )
            .unwrap();
        }
        if occupied {
            let path = checkout.state().join("secret-chats");
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("work-history.json"), b"source").unwrap();
            fs::write(path.join("second-history.json"), b"destination").unwrap();
        }
        let start = |fixture: &Checkout| {
            FixtureProcess(
                fixture
                    .command("pwsh.exe")
                    .args(["-NoProfile", "-NonInteractive", "-File"])
                    .arg(fixture.root().join("start-mcp.ps1"))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        };
        let mut own = start(&checkout);
        let mut foreign = start(&other);
        wait_for_file(&checkout.root().join("ready"));
        wait_for_file(&other.root().join("ready"));
        let (text, _) = success(checkout.native(&["manage"], "4\n1\nsecond\n\nexit\n"));
        assert!(text.contains(if occupied {
            "destination account already has stored files"
        } else {
            "Renamed 'work' to 'second'"
        }));
        assert!(own.0.try_wait().unwrap().is_some());
        assert!(foreign.0.try_wait().unwrap().is_none());
        let deadline = Instant::now() + Duration::from_secs(10);
        while checkout.files("local state/logs", "start-mcp_").is_empty()
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!checkout.files("local state/logs", "start-mcp_").is_empty());
        assert!(other.files("local state/logs", "start-mcp_").is_empty());
        let _ = numera_telegram_mcp::supervisor::process::stop_other_instances(checkout.root());
    }
}

#[test]
fn shipped_takeover_distinguishes_manual_and_automatic_starts() {
    let checkout = Checkout::new();
    let other = Checkout::new();
    let start = |fixture: &Checkout| {
        let script = fixture.root().join("start-mcp.ps1");
        fs::write(
            &script,
            "Set-Content -LiteralPath (Join-Path $PSScriptRoot 'ready') -Value 'ok'\nStart-Sleep -Seconds 120\n",
        )
        .unwrap();
        FixtureProcess(
            fixture
                .command("pwsh.exe")
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(&script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let mut own = start(&checkout);
    let mut foreign = start(&other);
    wait_for_file(&checkout.root().join("ready"));
    wait_for_file(&other.root().join("ready"));

    assert!(
        numera_telegram_mcp::supervisor::helpers::is_opened_by_person(
            &["pwsh".into(), "-File".into(), "x".into()],
            true
        )
    );
    assert!(
        !numera_telegram_mcp::supervisor::helpers::is_opened_by_person(
            &["pwsh".into(), "-File".into(), "x".into()],
            false
        )
    );
    assert!(
        !numera_telegram_mcp::supervisor::helpers::is_opened_by_person(
            &[
                "pwsh".into(),
                "-NonInteractive".into(),
                "-File".into(),
                "x".into()
            ],
            true
        )
    );

    let stopped =
        numera_telegram_mcp::supervisor::process::stop_other_instances(checkout.root()).unwrap();
    assert!(stopped);
    let deadline = Instant::now() + Duration::from_secs(5);
    while own.0.try_wait().unwrap().is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(own.0.try_wait().unwrap().is_some());
    assert!(foreign.0.try_wait().unwrap().is_none());
}

struct FixtureProcess(Child);

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            kill_tree(&mut self.0);
        }
    }
}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.is_file() {
        assert!(
            Instant::now() < deadline,
            "fixture did not create {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn assert_private(path: &Path) {
    let mut command = Command::new("pwsh.exe");
    let (text, _) = success(run(command.args(["-NoProfile", "-NonInteractive", "-Command", r#"
        $ErrorActionPreference = 'Stop'
        $acl = Get-Acl -LiteralPath $env:FIXTURE_ACL_PATH
        if (-not $acl.AreAccessRulesProtected) { throw 'Inherited access is enabled' }
        $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
        $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $rights = @($rules | ForEach-Object { $_.IdentityReference.Value } | Sort-Object)
        $approved = ($rights.Count -eq 1 -and $rights[0] -eq $me) -or
            (($rights -join ',') -eq 'S-1-3-4,S-1-5-18')
        if (-not $approved -or @($rules | Where-Object { $_.AccessControlType -ne 'Allow' }).Count) {
            throw 'The ACL grants access outside the owner and operating system'
        }
        'private'
    "#]).env("FIXTURE_ACL_PATH", path), ""));
    assert_eq!(text.trim(), "private");
}
