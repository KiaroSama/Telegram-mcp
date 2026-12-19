# Native Rust installation

The native Numera Telegram mcp server supports Windows and Linux on x64 and arm64. If you are replacing a Python installation, read the [migration notes](MIGRATION.md) before moving any account state. Keep existing private account and encryption stores intact.

## Build or obtain a native artifact

Choose the archive for your operating system and CPU on [GitHub Releases](https://github.com/KiaroSama/Numera-Telegram-mcp/releases). Replace `VERSION` below with the version in the release tag, without the leading `v`.

| System | Architecture | Archive |
| --- | --- | --- |
| Windows | x64 | `Numera-Telegram-mcp-vVERSION-windows-x64.zip` |
| Windows | arm64 | `Numera-Telegram-mcp-vVERSION-windows-arm64.zip` |
| Linux | x64 | `Numera-Telegram-mcp-vVERSION-linux-x64.tar.gz` |
| Linux | arm64 | `Numera-Telegram-mcp-vVERSION-linux-arm64.tar.gz` |

Each release includes a `.sha256` checksum and a detached `.sig` for each archive, along with `SHA256SUMS`, `SHA256SUMS.sig`, `publisher-cert.pem` and `publisher-key.pem`. Check the certificate and public key against [the pinned publisher metadata](signing/publisher.json) from a trusted copy of the repository. Before extracting, use the pinned public key to verify the archive's `.sig`, or verify `SHA256SUMS.sig` and compare the archive's hash with its entry in `SHA256SUMS`. To calculate the hash, use `Get-FileHash -Algorithm SHA256` on Windows or `sha256sum` on Linux, followed by the archive path. On Windows, verify the Authenticode signature on `bin/Numera-Telegram-mcp.exe` against the pinned certificate. To check GitHub build provenance, run `gh attestation verify <archive> --repo KiaroSama/Numera-Telegram-mcp`.

Each archive has one executable: `bin/Numera-Telegram-mcp.exe` on Windows or `bin/Numera-Telegram-mcp` on Linux. All helpers and supervisors are subcommands of that binary: `emoji-studio`, `operator-plugin`, `manage`, and `supervise`. The Windows archive includes the thin PowerShell 7 shim `Manage-Accounts.ps1`, and the Linux archive includes the matching POSIX shell shim `manage-accounts.sh`. If extraction drops Linux executable permissions, run `chmod +x bin/Numera-Telegram-mcp manage-accounts.sh`.

When upgrading, preserve your private configuration and state and keep the previous verified archive for rollback. Run `.\bin\Numera-Telegram-mcp.exe --version` in PowerShell or `./bin/Numera-Telegram-mcp --version` on Linux and compare the result with the signed release tag (for example, `v3.9.3` reports `Numera-Telegram-mcp 3.9.3`). Confirm that your client can connect before retiring the rollback archive. The executable archive does not include the skill source; see [Numera Telegram Operator setup](operator-plugin.md) for the matching source revision.

For the commands below, add the `bin/` directory to `PATH` or use the full path to the executable. The server does not require Python. The launchers use `bin/` by default; to use a different executable, set `NUMERA_TELEGRAM_MCP_BINARY` to its full path. See [CONTRIBUTING.md](../CONTRIBUTING.md) for hosted build and test details.

### Optional media tools

For video and animation decoding or audio/video metadata, put native `ffmpeg` and `ffprobe` on `PATH`. Install your distribution's `ffmpeg` package on Linux. On Windows, choose a build for your CPU from [FFmpeg's download page](https://ffmpeg.org/download.html) or the [reviewed arm64 build](https://github.com/tordona/ffmpeg-win-arm64). CI checks the pinned Windows archives by SHA-256 and checks executable format, version and codec support, including VP9 and Opus. PDF, text and ordinary image inspection use the Rust pipeline. Optional native rendering needs the rlottie shared library; see [visual access](visual-structured-access.md). Local Whisper needs a configured native `whisper-cli` and model. The server does not download the model.

Hosted transcription requires HTTPS for remote services and all API keys. Credential-free HTTP is accepted only for literal loopback endpoints such as `http://127.0.0.1:8080/v1`; `localhost` aliases are not trusted as loopback destinations.
Local HTTP transcription connects directly and bypasses inherited system proxies.
HTTPS services retain normal proxy support and certificate validation.

Proxy URLs support SOCKS4, SOCKS5, HTTP CONNECT, verified HTTPS CONNECT and MTProxy. Use `https://proxy.example:443` and private username/password settings for authenticated remote HTTP proxies; HTTPS checks the hostname and operating system trust store. Authenticated plaintext HTTP/SOCKS is accepted only when the actual connected socket is loopback, for an owner-managed local tunnel. Anonymous remote HTTP/SOCKS routes remain available.

PDF parsing runs in a separate process with a 25 MiB input budget, bounded decompression and output, a 20-second CPU limit and a 40-second parent deadline. Linux applies a 512 MiB address-space limit. Windows applies a 512 MiB process memory limit. The watchdog terminates only its own parser process.

## Configure credentials and authorize an account

Copy `.env.example` from the source tree at your selected release tag to a private `.env` in the directory where you run setup. The binary archives do not include the example. Set `TELEGRAM_API_ID` and `TELEGRAM_API_HASH` to your application credentials from [my.telegram.org/apps](https://my.telegram.org/apps). Process environment variables take precedence over the selected file.
`--config /absolute/path/to/private.env` (or `TELEGRAM_ENV_FILE`) selects an explicit
file for headless clients; without it ordinary commands use `.env` from their working
directory. Login and account-manager flows also provide `--env-file` for their selected
transaction source.

```bash
Numera-Telegram-mcp --config .env login --account default
Numera-Telegram-mcp --config .env accounts --json
Numera-Telegram-mcp --config .env health --json
```

Use another explicit label with `login --account work` for a second account. Select the
intended label in tool arguments; never infer that one account's aliases, event feed or
permission state belongs to another. Login prompts are interactive. Keep the phone,
login code and two-factor password in the genuine local terminal; do not give them to
an MCP client or paste them into chat.

The server uses a native grammers session store. Secret chats are handled by the separate `Grammers-Secret-Chat` project and can be disabled with `TELEGRAM_SECRET_CHAT_ENABLED=false` (default `true`); secret-chat startup or runtime failures never block standard Telegram tools. If you configure a legacy SQLite
session (schema 7 or 8) or a StringSession value, the server validates it and imports
the authorization into its private store. It opens SQLite input read-only and leaves
the original file unchanged. Import stops if another process owns the session, the
schema is unsupported, WAL data is pending, the source changes during import or
the authorization conflicts with native state.

On the first open of an account with a supported legacy secret-chat store, the
server makes a read-only backup of the original files, then migrates the store
before connecting. If backup, migration or custody initialization fails, the
server refuses to connect. Keep the original files and the backup private. Do
not delete them to bypass an error. See [secret-chat store migration](MIGRATION.md#secret-chat-store-migration).
Once connected, the backend automatically attempts incoming `ChatRequested`
handshakes. The `accept_secret_chat` MCP tool can accept a known pending request
by chat ID, subject to owner approval.

When `TELEGRAM_ALLOWED_CHAT_IDS` is set, add `secret/123` to allow the secret
chat with wire ID `123`. A bare `123` authorizes only the cloud peer. Copying
into a secret chat requires permission for the cloud source and the secret
chat destination. Account-wide secret-chat tools are unavailable under an
allowlist.

The account manager uses staged login transactions bound to the selected configuration
key/digest and expected account identity. A failed or mismatched login preserves the
original authorization. `login --env-file PATH` selects its actual private configuration;
repair/replacement arguments are intended for the manager’s verified transaction flow,
not a reason to guess identity or replace an active session.
An explicit subcommand `--env-file` takes precedence over `--config` and
`TELEGRAM_ENV_FILE`. Process configuration values continue to override file values.

To retire an account, use
`Numera-Telegram-mcp remove-account --account LABEL --env-file FILE --key KEY`. This archives its private records and removes only that exact file-owned
key. Original authorizations and encryption custody remain preserved. The command
refuses active accounts and process-owned or ambiguous configuration sources.

`Numera-Telegram-mcp --config FILE bind-address` prints the same resolved address used by
the shared service. Set `NUMERA_TELEGRAM_MCP_LOG_FILE=off` for stderr-only runtime logging;
this explicit sentinel also works in PowerShell versions that remove empty values.

For the approval bot setup and its `/accounts`, `/bypass` and `/language` commands, see
[Owner approvals](../README.md#owner-approvals). Bypass can skip approval prompts
but cannot override hard refusals.

## Persistent private state

`Numera-Telegram-mcp state-path` prints the actual private state directory without revealing
its contents. Resolution follows:

1. `TELEGRAM_STATE_DIR`, when explicitly configured;
2. `XDG_STATE_HOME/Numera-Telegram-mcp`;
3. All operating systems: `$HOME/.local/state/Numera-Telegram-mcp`, falling back to
   `%USERPROFILE%/.local/state/Numera-Telegram-mcp` when `HOME` is unavailable.

The service stores authorization sessions, account-scoped data, pending approvals and
logs there. Keep the directory private to the owner. Back it up only through a reviewed
local process that protects authorization credentials; a content export is a separate
artifact. Do not delete locks or private stores to solve a second-instance error.

On Windows, keep private state and editable account configuration on NTFS, with
directory write access for the account running the service. Transactions check this
capability before publishing recovery intent or moving account files. Other file
systems cannot provide the directory durability guarantee used by this backend.

`TELEGRAM_FILE_ROOTS` defines the local directories tools may access. Prefer a JSON
array for an unambiguous cross-platform value, for example `["/path/to/telegram/files"]`.
Platform path-list syntax is also supported. The directories must already exist.
Without an override, the service creates a private `files` directory under its working
directory. Private state, credentials and repository metadata remain protected even
when a broad ancestor is allowed. See [personal data](personal-data.md).

## Stdio MCP clients

Use the absolute path to the executable in `bin/`. Pass `serve` in the client's arguments. For example:

```json
{
  "mcpServers": {
    "Numera-Telegram-mcp": {
      "command": "/absolute/path/to/Numera-Telegram-mcp/bin/Numera-Telegram-mcp",
      "args": ["--config", "/absolute/path/to/private.env", "serve"]
    }
  }
}
```

On Windows, use a path such as `C:/path/to/Numera-Telegram-mcp/bin/Numera-Telegram-mcp.exe`.
Replace the example path with the one on your machine. Use an explicit private configuration path or your client's supported secret environment
configuration. Do not assume a client starts in the repository's working directory or
discovers the repository's `.env`. Process values retain precedence over file values.

For a server shared by several MCP clients, use the authenticated HTTP service and
transport-only bridge described below. Avoid starting multiple authenticated services
against the same account store.

## Authenticated shared HTTP service

Start the service locally:

```bash
Numera-Telegram-mcp --config .env serve --http 127.0.0.1:8765
```

The MCP endpoint is `/mcp`. Configure the same private bearer token on clients. A
private per-installation token protects the service; an explicit `TELEGRAM_HTTP_TOKEN`
can select it. A non-loopback listener requires an explicitly configured token of at
least 32 characters, together with `TELEGRAM_HTTP_TLS_CERT` and
`TELEGRAM_HTTP_TLS_KEY`. Both PEM files must form a matching certificate/key pair;
malformed, mismatched or incomplete configuration fails before the listener opens.
There is no plaintext fallback. The server must not be published as an
unauthenticated Telegram account-control endpoint.

For TLS, obtain a server certificate from a CA trusted by the clients and include
the DNS name or IP address clients will use in its subject alternative names.
Set the two TLS variables to the PEM certificate-chain and private-key files,
then configure clients with `https://host:port/mcp` and their private bearer header.
For a remote hostname, set `TELEGRAM_HTTP_ALLOWED_HOSTS` to the exact hostname or
`host:port` authorities clients use, separated by commas. The default MCP Host
allowlist accepts loopback hosts only.
For a private CA, install that CA in each client's trust store. Do not disable
certificate verification. Keep private keys outside the repository and restrict
their filesystem access to the service operator.

The native bridge accepts loopback HTTP and HTTPS. For HTTPS it validates the
hostname and operating-system trust roots, plus the certificate chain published
by its privately owned service discovery. The certificate must cover the
loopback address or exact `localhost` name used by discovery. Existing TLS
services are never downgraded, and certificate verification cannot be disabled.

Local discovery uses a fresh credential for each service generation, separate
from the configured external bearer. Health checks authenticate the service
without sending either raw credential. Restart an older shared service when
upgrading its native clients so both use the same authenticated health protocol.

The native `bridge` command attaches stdio clients to the local HTTP shared service. If no verified
service exists, that explicit command can start the same native executable using the
selected private configuration. Startup is serialized with an owner lock, bounded by
a timeout and checked against the published PID, executable, creation identity and
authenticated health response. An occupied port or unverified process is refused.
Other shared API clients attach to an existing service; they do not implicitly start
one. The bridge does not replay failed mutations.

HTTP clients such as Gemini or Antigravity must use their supported private header/token
configuration. Repository examples show endpoint shape only and do not embed tokens.
A successful TCP/HTTP response establishes transport reachability, not Telegram account
connectivity. Verify actual MCP initialize and tools/list plus the intended account.

## Windows and Linux launchers

From PowerShell 7 on Windows or POSIX `sh` on Linux in an extracted archive or source checkout:

```powershell
pwsh -NoProfile -File .\Manage-Accounts.ps1
.\bin\Numera-Telegram-mcp.exe supervise
```

```bash
./manage-accounts.sh
./bin/Numera-Telegram-mcp supervise
```

`Manage-Accounts.ps1` / `manage-accounts.sh` forward to `Numera-Telegram-mcp manage`, and `Numera-Telegram-mcp supervise` runs the native supervisor directly using the `.env` in the working directory. Set `NUMERA_TELEGRAM_MCP_BINARY` to the full executable path when using a binary stored elsewhere.

## Docker

The Docker image builds the locked Rust application, then copies the compiled server
into a non-root Debian runtime with native FFmpeg/FFprobe. Persistent state resolves
under `/data/state`.

```bash
docker build --tag Numera-Telegram-mcp:local .
docker run --rm -i --env-file .env --volume Numera-Telegram-mcp-state:/data Numera-Telegram-mcp:local serve
```

For the shared HTTPS service, replace `TELEGRAM_HTTP_TOKEN` in private `.env` with
a fresh random token of at least 32 characters. Set `TELEGRAM_HTTP_TLS_CERT` and
`TELEGRAM_HTTP_TLS_KEY` to absolute host paths for the matching PEM files, then run
`docker compose up --build -d`. Compose mounts both files read-only and refuses
nonexistent source paths. The container's non-root service user must have read access
to the certificate and key; grant only that user access through ownership or a host
ACL, and keep the private key outside the repository. Clients must trust the issuer
and use a server name or IP listed in the certificate.
Compose binds inside the container to `0.0.0.0:8765`, requires TLS and the explicit
token, and publishes only `127.0.0.1:8765` on the host. The `telegram-state` volume persists
account state across replacement. Do not use `docker compose down --volumes` unless
you intentionally want to delete that state.

## Verify the installed revision

```bash
Numera-Telegram-mcp --version
Numera-Telegram-mcp --config .env state-path
Numera-Telegram-mcp --config .env accounts --json
Numera-Telegram-mcp --config .env health --json
```

Then verify MCP initialize, tools/list and an authorized read-only call on the selected
account. CI uses synthetic data and mock Telegram transports; it does not sign in to
real accounts or prove live Premium/admin/server-side behavior. Review the exact head
commit's complete job results and [migration notes](MIGRATION.md) before deployment.
