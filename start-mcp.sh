#!/usr/bin/env sh
set -eu

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
if [ -n "${NUMERA_TELEGRAM_MCP_BINARY:-}" ]; then
    if [ ! -f "$NUMERA_TELEGRAM_MCP_BINARY" ] || [ -d "$NUMERA_TELEGRAM_MCP_BINARY" ]; then
        printf '%s\n' 'NUMERA_TELEGRAM_MCP_BINARY does not name an existing native executable.' >&2
        exit 1
    fi
    native=$NUMERA_TELEGRAM_MCP_BINARY
else
    native="$script_dir/bin/Numera-Telegram-mcp"
    if [ ! -f "$native" ]; then
        printf '%s\n' 'Cannot find bin/Numera-Telegram-mcp. Install the signed release or set NUMERA_TELEGRAM_MCP_BINARY.' >&2
        exit 1
    fi
fi

cd -- "$script_dir"
exec "$native" supervise "$@"
