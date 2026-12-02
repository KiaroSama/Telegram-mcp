# Updating the native secret-chat backend

The server uses the `grammers-secret-chat` v0.8.1 crate from
[Grammers Secret Chat](https://github.com/KiaroSama/Grammers-Secret-Chat), pinned at
[`c799051bbd40`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c799051bbd40ab1e34c660cc580de5ad9733ca61).
See the [upstream review](api-coverage.md#upstream-sync-2026-12-02-v361) before
a new upgrade. `Cargo.toml` pins the backend and its matching
`grammers-client`, `grammers-mtsender` and `grammers-session` crates to the same exact
repository revision. The upstream protocol crates retain their separate explicit
Codeberg revision. Review both `Cargo.toml` and `Cargo.lock` when changing this graph.

## Integration boundaries

`src/secret/runtime.rs` prepares authorization-bound storage and durable ingress,
then attaches the backend to the account's shared sender. `src/backend/startup.rs`
verifies an imported authorization's Telegram self identity when it is missing from
the local session, using a bounded request that suppresses updates. Normal update
consumption must not start until custody is ready. Disabling exposed secret-chat
tools alone cannot protect encrypted updates from an ordinary difference request.
The `ChatRequested` handler and the owner-gated `accept_secret_chat` tool share
one handshake path. Keep the check for confirmed readiness and test that the
automatic and explicit routes do not start duplicate handshakes.

`src/secret/migration.rs` handles supported legacy stores, private backup copies and
migration receipts. `src/secret/history.rs` owns local history and media references;
`src/secret/export.rs` owns local export formats. The tool routing and approval
boundaries are in `src/tools/secret.rs` and the shared server safeguards. The current
[secret-chat command catalogue](COMMANDS.md#secret-chat-tools) documents the exposed
operations; an old tool name is not proof that a new backend preserves its behavior.

## Review a backend update

1. Read the candidate backend's source, release notes and tests. Check changes to
   authorization binding, store formats, key and sequence-counter custody, ingress
   checkpoints, bounded queues, recovery, send cancellation and unknown outcomes.
2. Update the compatible fork crates together, resolve `Cargo.lock`, and inspect the
   resulting source revisions and protocol layer. Do not mix an unreviewed sender or
   session implementation into the custody path.
3. Run the native secret-chat migration, custody, tool and local-history tests with
   synthetic data, then the full checks in [CONTRIBUTING.md](../CONTRIBUTING.md).
   Add behavior tests for any changed migration or protocol boundary, and update the
   reviewed native case inventory for added or renamed tests.
4. Verify the required native CI jobs on the actual commit. Offline tests establish
   local requests, storage and refusal behavior; real Telegram interoperability
   requires separate authorized accounts and explicit live inputs.

Keep every existing private store, counter, pending receipt and archive intact during
an upgrade. Supported legacy data is backed up before migration, and an incompatible
or conflicting store must refuse startup rather than be reset. See
[secret-chat store migration](MIGRATION.md#secret-chat-store-migration) for the supported
path. A grammers authorization session or a message-content export cannot regenerate
lost chat keys or one-time media keys.
