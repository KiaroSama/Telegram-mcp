#Requires -Version 7.0
param()

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
$OutputEncoding = $utf8

function Get-NativeBinary {
    if ($env:NUMERA_TELEGRAM_MCP_BINARY) {
        if (-not (Test-Path -LiteralPath $env:NUMERA_TELEGRAM_MCP_BINARY -PathType Leaf)) {
            throw 'NUMERA_TELEGRAM_MCP_BINARY does not name an existing native executable.'
        }
        return (Get-Item -LiteralPath $env:NUMERA_TELEGRAM_MCP_BINARY).FullName
    }
    $name = if ($IsWindows) { 'Numera-Telegram-mcp.exe' } else { 'Numera-Telegram-mcp' }
    $candidate = Join-Path $PSScriptRoot "bin/$name"
    if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    throw "Cannot find bin/$name. Install the signed release or set NUMERA_TELEGRAM_MCP_BINARY."
}

try {
    $native = Get-NativeBinary
    Push-Location -LiteralPath $PSScriptRoot
    try {
        # The native command loads .env, resolves private state, and writes its launcher log.
        & $native manage @args
        $code = $LASTEXITCODE
    }
    finally { Pop-Location }
    exit $code
}
catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
