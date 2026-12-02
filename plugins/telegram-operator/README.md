# Telegram Operator moved to repository root

Canonical workflows now live in `skills/` at the repository root.
Use the root `.claude-plugin`, `.codex-plugin` or `.cursor-plugin` entry points.
See [installation and setup](../../docs/operator-plugin.md) for all eight clients.
For standalone installation, use `telegram-mcp operator-plugin install`.
Do not install this legacy nested directory as a plugin.
