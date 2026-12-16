# Pending consumer backup preflight recheck — 2026-11-29

## Scope

This recheck starts at `3448001653e45be856e5e1f834fa981935224783`, after
PR #125 was merged with the owner's additional hard-link guard. It preserves
that guard and the previous migration repairs. It does not reopen the existing
live-store backup alias finding: that regression passes on the reviewed main.

The finite review covers the changed backup validation path, the adjacent
migration/recovery paths, the Rust 1.100.1 configuration change, current native
CI records, package provenance, and the documented upstream compatibility hold.

## Confirmed finding: a known invalid consumer backup is refused after rebinding

**Impact: medium, recoverable partial migration.** An account can have a valid
historical v1 encrypted store and receipt, plus consumer receipts that an older
native migration has not imported yet. If the expected consumer backup already
exists as a hard link to the live legacy consumer file, its bytes match the
source. `prepare_upgrade` previously accepted that candidate through
`read_private`.

`open_store_with_legacy` then authenticated and rebound the encrypted store,
retaining the exact v1 ciphertext backup. Only afterward did `apply_upgrade`
reach `retain_backup_file`, whose new independent-file check rejected the
consumer backup. The call failed with an encrypted v2 store, a v1 receipt, and a
new ciphertext backup. The pending consumer was not imported. No loss of
authenticated state or change to the live consumer's permissions was reproduced,
but a prerequisite known before migration was rejected after durable mutation.

### Practical baseline proof

The unmodified Linux x86_64 CI package for the reviewed main was downloaded from
[native run 46199617178](https://github.com/KiaroSama/Numera-Telegram-mcp/actions/runs/46199617178).
Its artifact ZIP SHA-256 is
`865c88110c9a9d67bb4cc8d652e0237ecb17c4a9f090d366f18946de26630849`;
the `Numera-Telegram-mcp` binary SHA-256 is
`b6701cd19874eb12d5d8ecaca1ff773a09f1b67082d087eb83b2bd1719b7964f`.
The embedded build manifest identifies the same commit, Rust 1.100.1, and
lockfile SHA-256
`db52b7996a3a2ab4e876993edf75dc0299888d8d30983b97800f3f4148022fd5`.

The probe used an actual MCP stdio process, entirely synthetic cached account
identity, an authenticated historical encrypted fixture, and only loopback
datacenter addresses. `get_me` triggered the local migration path. The invalid
consumer-backup case returned the independent-file error, changed the encrypted
binding, retained the old receipt binding, and created exactly one v1 ciphertext
backup. The original data remained decryptable.

Five adjacent controls were also exercised against that same binary:

| Existing candidate | Observed baseline behavior |
| --- | --- |
| Ciphertext backup linked to the live encrypted store | Refused with custody and backup inventory unchanged. |
| Independent writable consumer backup with matching bytes | Imported the consumer once and finalized the backup read-only. |
| Independent read-only consumer backup with matching bytes | Reused the backup and completed local migration. |
| Consumer backup with conflicting bytes | Refused before changing custody or backups. |
| Consumer backup that is a symbolic link | Refused before changing custody or backups. |

Successful local migrations subsequently reached the expected connection-proof
refusal for the synthetic loopback account. That is not a live Telegram test.
The local Rust test build was stopped by `SIGKILL` while compiling generated
`grammers-tl-types`, before any test executed; it is not reported as a test pass
or as a failing application regression. The official executable reproduction
establishes the baseline failure independently of that compilation limit.

## Repair and acceptance

`prepare_upgrade` now uses the existing `read_independent_private` reader for the
pending consumer backup. It checks an opened regular file's link count before
the caller can rebind custody. The byte comparison remains in place. The same
preparation is rebuilt under the authenticated store lease in `apply_upgrade`,
and `retain_backup_file` retains its independent final check.

No dependency, file format, backup naming, approval policy, tool schema, or
coverage threshold changes are required.

Two permanent portable regression identities are required in both operating
system inventories and in the account-state/filesystem verification categories:

- `binding_upgrade::v1_binding_upgrade_preflights_hard_linked_consumer_backup_before_mutation`
  exercises both `create` values, repeats the refusal, and compares the original
  ciphertext, key, receipt, source/sidecar bytes, read-only flags, and backup
  inventory. Removing only the invalid candidate must permit one-open recovery,
  preserve the live source, and produce independent read-only backups.
- `binding_upgrade::consumer_backup_recovery_preserves_native_state_and_resumes_once`
  exercises independent writable and read-only candidates, authenticated native
  state preservation, receipt checksums, retention of existing history, exactly
  one imported consumer message, and a byte-stable direct reopen.

The reviewed inventories increase from 2149 to 2151 cases on Linux and from
2141 to 2143 on Windows. These are expected identities, not execution claims.
The PR's latest-head CI and final verification comment must provide the actual
eight-leg outcomes, all required quality jobs, and the repaired package proof.
Full runtime attachment may re-encrypt unchanged state with a fresh nonce;
direct migration tests stop before attachment when asserting byte stability.

## Research and retained decisions

- [Rust 1.100.1 release](https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/): the
  existing toolchain update addresses an iterator-inference regression. The
  checked manifest, workflows, CI evidence fixture, and install instructions
  agree on that pin.
- [Unix file metadata](https://doc.rust-lang.org/std/os/unix/fs/trait.MetadataExt.html#tymethod.nlink)
  and [Windows handle metadata](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information)
  document the link-count checks used by the existing reader.
- [Grammers Secret Chat v0.6.1](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.6.1)
  includes additional durable-ingress readiness repairs. It does not remove the
  persisted-data and downgrade blockers already recorded in
  [the upstream adoption decision](../api-coverage.md#upstream-sync-2026-11-28-v350).
  The dependency remains explicitly pinned; this narrow repair does not claim
  those upstream changes are adopted or that the held version has no limitations.
- Daily Cargo, Actions, and Docker Dependabot configuration and the dynamic
  repository-tag badge already exist. No additional no-op workflow or manual
  version badge is introduced.

Only synthetic probe files, downloaded packages, temporary build products, and
other task-owned intermediates may be cleaned after verification. Runtime
ciphertext backups and storage keys are recovery data, not disposable caches.
