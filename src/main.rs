use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use numera_telegram_mcp::emoji;

mod cli;

#[derive(Parser)]
#[command(version, about = "Native Rust Numera Telegram mcp server")]
struct Cli {
    /// Read one explicit UTF-8 configuration file (process values take precedence).
    #[arg(long, global = true, env = "TELEGRAM_ENV_FILE")]
    config: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Connect a stdio client to the existing shared HTTP service.
    Bridge,
    /// Serve MCP over stdin/stdout or an authenticated HTTP/TLS endpoint.
    Serve {
        #[arg(long)]
        http: Option<std::net::SocketAddr>,
    },
    /// Supervise the MCP server with private log rotation and interactive takeover.
    Supervise {
        #[arg(long)]
        http: Option<std::net::SocketAddr>,
        /// Disable writing runtime diagnostics to a private launcher log file.
        #[arg(long)]
        no_log_to_file: bool,
        /// Force writing runtime diagnostics to a private launcher log file.
        #[arg(long)]
        log_to_file: bool,
        /// Skip interactive takeover of existing checkout server processes.
        #[arg(long)]
        no_takeover: bool,
    },
    /// Authorize a Telegram account using an interactive terminal.
    Login {
        #[arg(long, default_value = "default")]
        account: String,
        #[arg(long)]
        env_file: Option<std::path::PathBuf>,
        #[arg(long)]
        replace_key: Option<String>,
        #[arg(long)]
        expected_user_id: Option<i64>,
        #[arg(long)]
        expected_config_digest: Option<String>,
        #[arg(long)]
        no_echo: bool,
    },
    /// Validate a legacy session read from stdin without connecting or saving it.
    SessionValidate,
    /// Check authorization through the existing shared service.
    SessionHealth {
        /// Probe Telegram even if the shared service has not opened this account.
        #[arg(long)]
        probe: bool,
        #[arg(long)]
        env_file: Option<std::path::PathBuf>,
        #[arg(long)]
        key: String,
        #[arg(long)]
        json: bool,
    },
    /// Rename private account records as one recoverable local transaction.
    RenameAccount {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        #[arg(long, requires = "key")]
        env_file: Option<std::path::PathBuf>,
        #[arg(long, requires = "env_file")]
        key: Option<String>,
        #[arg(long)]
        state_dir: Option<std::path::PathBuf>,
    },
    /// Archive private account records and remove their exact configuration key.
    RemoveAccount {
        #[arg(long)]
        account: String,
        #[arg(long)]
        env_file: Option<std::path::PathBuf>,
        #[arg(long)]
        key: String,
        #[arg(long)]
        state_dir: Option<std::path::PathBuf>,
    },
    /// Open the interactive account manager.
    #[command(visible_alias = "account-manager")]
    Manage,
    /// Report configured accounts without revealing credentials.
    Accounts {
        #[arg(long)]
        json: bool,
    },
    /// Approve one pending operation in a genuine human terminal.
    Approve { fingerprint: String },
    /// Report local service readiness.
    Health {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        account: Option<String>,
    },
    /// Print the directory holding private persistent state.
    StatePath,
    /// Print the resolved shared-service address from the selected configuration.
    BindAddress,
    /// Choose custom emoji from their images and compose UTF-16-safe messages.
    #[command(version)]
    EmojiStudio(emoji::cli::Cli),
    /// Install or package the Numera Telegram operator skills.
    #[command(version)]
    OperatorPlugin(cli::operator::Cli),
}
fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|value| value == "__document-worker")
    {
        return numera_telegram_mcp::documents::worker_entry();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|value| value == "__capture-worker")
    {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                numera_telegram_mcp::tools::visual::capture::worker_entry().await?;
                Ok(())
            });
    }
    let mut cli = Cli::parse();
    // Helpers use their own options and must not load server configuration.
    cli.command = match cli.command {
        Some(Command::EmojiStudio(args)) => {
            return tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(emoji::cli::run(args));
        }
        Some(Command::OperatorPlugin(args)) => {
            cli::operator::run(args);
            return Ok(());
        }
        command => command,
    };
    let explicit = match &cli.command {
        Some(Command::Login { env_file, .. })
        | Some(Command::SessionHealth { env_file, .. })
        | Some(Command::RemoveAccount { env_file, .. }) => env_file.clone(),
        Some(Command::RenameAccount { env_file, .. }) => env_file.clone(),
        _ => None,
    };
    let env_file = explicit
        .or_else(|| cli.config.clone())
        .unwrap_or_else(|| std::path::PathBuf::from(".env"));
    match cli.command.as_mut() {
        Some(Command::Login {
            env_file: selected, ..
        })
        | Some(Command::SessionHealth {
            env_file: selected, ..
        })
        | Some(Command::RemoveAccount {
            env_file: selected, ..
        }) => *selected = Some(env_file.clone()),
        _ => {}
    }
    numera_telegram_mcp::account_manager::select_source(&env_file)?;
    numera_telegram_mcp::account_manager::capture_process_config();
    let mut snapshot = numera_telegram_mcp::account_manager::read_config(&env_file)?;
    if matches!(
        &cli.command,
        Some(
            Command::Manage
                | Command::Serve { .. }
                | Command::Supervise { .. }
                | Command::StatePath
                | Command::Approve { .. }
        ) | None
    ) && !snapshot.values.contains_key("TELEGRAM_STATE_DIR")
        && std::env::var_os("TELEGRAM_STATE_DIR").is_none()
        && let Some(value) =
            numera_telegram_mcp::account_manager::interactive::checkout_state_dir(&env_file)?
    {
        snapshot
            .values
            .insert("TELEGRAM_STATE_DIR".to_owned(), value);
    }
    let mut loaded_env = Vec::new();
    for (key, value) in snapshot.values {
        if std::env::var_os(&key).is_none() {
            if matches!(&cli.command, Some(Command::Manage)) {
                loaded_env.push(key.clone());
            }
            // SAFETY: startup is synchronous. No worker, logging or network
            // threads exist until the Tokio runtime is constructed below.
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }
    let mut command = cli.command.unwrap_or(Command::Serve { http: None });
    if let Command::Serve { http } | Command::Supervise { http, .. } = &mut command
        && http.is_none()
    {
        match std::env::var("MCP_TRANSPORT")
            .unwrap_or_else(|_| "stdio".into())
            .as_str()
        {
            "stdio" => {}
            "http" | "streamable-http" => {
                *http = Some(numera_telegram_mcp::account_manager::bind_address()?);
            }
            _ => anyhow::bail!("MCP_TRANSPORT must be stdio or http"),
        }
    }
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let prepared_supervision = match &command {
        Command::Supervise {
            no_log_to_file,
            log_to_file,
            no_takeover,
            ..
        } => {
            let cwd = std::env::current_dir().ok();
            let prepared = numera_telegram_mcp::supervisor::prepare(
                &numera_telegram_mcp::supervisor::SuperviseOptions {
                    no_log_to_file: *no_log_to_file,
                    log_to_file: *log_to_file,
                    no_takeover: *no_takeover,
                },
                &raw_args,
                cwd.as_deref(),
            )?;
            if let Some(value) = &prepared.log_env_value {
                // SAFETY: startup is still single-threaded prior to building the Tokio runtime.
                unsafe {
                    std::env::set_var("NUMERA_TELEGRAM_MCP_LOG_FILE", value);
                }
            }
            Some(prepared)
        }
        _ => None,
    };
    let reads_mcp_stdin = matches!(
        command,
        Command::Serve { http: None } | Command::Supervise { http: None, .. } | Command::Bridge
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(command, &env_file, &loaded_env, prepared_supervision));
    if reads_mcp_stdin {
        // The service has drained. On terminals and redirected streams, Tokio's
        // fallback stdin reader may still be blocked until the client closes it.
        runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    }
    result
}
async fn run(
    command: Command,
    env_file: &std::path::Path,
    loaded_env: &[String],
    prepared_supervision: Option<numera_telegram_mcp::supervisor::PreparedSupervision>,
) -> Result<()> {
    match command {
        Command::EmojiStudio(_) | Command::OperatorPlugin(_) => {
            anyhow::bail!("Helper commands must run before server configuration");
        }
        Command::Manage => {
            numera_telegram_mcp::account_manager::interactive::run_with_loaded_env(
                env_file, loaded_env,
            )
            .await?
        }
        Command::Bridge => numera_telegram_mcp::server::bridge::run().await?,
        Command::StatePath => {
            println!(
                "{}",
                numera_telegram_mcp::state::State::global()?
                    .root()
                    .display()
            )
        }
        Command::BindAddress => {
            println!("{}", numera_telegram_mcp::account_manager::bind_address()?)
        }
        Command::Accounts { .. } => {
            println!(
                "{}",
                numera_telegram_mcp::backend::public_configuration_json()?
            )
        }
        Command::Login {
            account,
            env_file,
            replace_key,
            expected_user_id,
            expected_config_digest,
            ..
        } => {
            let result = numera_telegram_mcp::backend::login_transaction(
                &account,
                &env_file.context("The selected configuration file is missing")?,
                replace_key.as_deref(),
                expected_config_digest.as_deref(),
                expected_user_id,
            )
            .await?;
            println!("{result}");
        }
        Command::SessionValidate => {
            use std::io::Read;
            let mut value = String::new();
            std::io::stdin().take(4097).read_to_string(&mut value)?;
            println!(
                "{}",
                if value.len() > 4096 {
                    "invalid"
                } else {
                    numera_telegram_mcp::account_manager::session_validate(&value)
                }
            );
        }
        Command::SessionHealth {
            env_file,
            key,
            probe,
            ..
        } => {
            let path = env_file.context("The selected configuration file is missing")?;
            let answer = if probe {
                numera_telegram_mcp::account_manager::session_health_probe(&path, &key).await?
            } else {
                numera_telegram_mcp::account_manager::session_health(&path, &key).await?
            };
            println!("{answer}");
        }
        Command::RenameAccount {
            from,
            to,
            env_file,
            key,
            state_dir,
        } => {
            let state = if let Some(root) = state_dir {
                std::sync::Arc::new(numera_telegram_mcp::state::State::at(root, Vec::new())?)
            } else {
                numera_telegram_mcp::state::State::global()?
            };
            let moved = match (env_file, key) {
                (Some(file), Some(key)) => {
                    numera_telegram_mcp::account_manager::rename_configured_account(
                        &state, &from, &to, &file, &key,
                    )?
                }
                (None, None) => {
                    numera_telegram_mcp::account_manager::rename_account(&state, &from, &to)?
                }
                _ => anyhow::bail!("Configured rename requires both --env-file and --key"),
            };
            println!(
                "{}",
                serde_json::json!({"renamed":true,"from":from,"to":to,"moved":moved})
            );
        }
        Command::RemoveAccount {
            account,
            env_file,
            key,
            state_dir,
        } => {
            let state = if let Some(root) = state_dir {
                std::sync::Arc::new(numera_telegram_mcp::state::State::at(root, Vec::new())?)
            } else {
                numera_telegram_mcp::state::State::global()?
            };
            let report = numera_telegram_mcp::account_manager::removal_report(
                &state,
                &account,
                &env_file.context("The selected configuration file is missing")?,
                &key,
            )?;
            println!("{}", serde_json::to_string(&report)?);
        }
        Command::Approve { fingerprint } => numera_telegram_mcp::safeguard::approve_from_terminal(
            numera_telegram_mcp::state::State::global()?,
            &fingerprint,
        )?,
        Command::Health { account, .. } => {
            println!(
                "{}",
                numera_telegram_mcp::backend::health(account.as_deref())?
            )
        }
        Command::Serve { http } => numera_telegram_mcp::server::serve(http).await?,
        Command::Supervise { http, .. } => {
            let prepared = prepared_supervision
                .context("Supervise preparation must run before Tokio startup")?;
            numera_telegram_mcp::supervisor::run(prepared, http).await?
        }
    }
    Ok(())
}
