# v3.6.0 recovery and archive-status recheck — 2026-12-02

## Scope and baseline

This recheck starts at `21d6559a0a10dcfd8856999b74d5ad3802e1f29b`, after the
owner merged PR #126 and adopted Grammers Secret Chat v0.8.0. The earlier consumer
backup preflight repair remains in place. The new review covers the v0.8.0 snapshot
and runtime integration, the changed tool behaviors, the single executable CLI,
package provenance, and the current native CI evidence.

The baseline [native run 46808865796](https://github.com/KiaroSama/Numera-Telegram-mcp/actions/runs/46808865796)
completed all eight Linux/Windows, x64/arm64, base/renderer legs: 2187 cases per
Linux leg and 2179 per Windows leg, or 17,464 successful executions. Existing green
tests did not establish that the application could reopen a restored snapshot.

The baseline Linux x64 package was authenticated against its GitHub artifact
digest and `build.json`. Its executable SHA-256 was
`0a951a8d411cb86addbf94844b86e98100c8e1244a28e5ee180057e3248f9ce8`.
An offline executable probe passed 29 help/version process checks, two operator
package constructions, a six-skill installation, and two actual MCP stdio sessions.
The latter advertised 392 tools normally and 148 in read-only mode, listed no
accounts, and exited cleanly on input EOF. Those checks used no live credentials.
The application version is 3.6.0; operator plugin 1.7.0 has its own version.

## R1 — a successful restore did not provide an application-reopenable state

**Impact: medium, blocked recovery with an adjacent history-preservation gap.**

`restore_pre_upgrade_v2_snapshot` copied the encrypted store and native sidecars,
including `.migration.json`, but omitted `legacy-backups/<receipt.backup>/`.
That receipt requires its original files and checksums during normal migration
preflight. Opening only `EncryptedIngressStorage` inside restore succeeded;
opening the recovered directory through `open_store_with_legacy` failed with
`Secret-chat backup directory is unavailable`.

There is also an adjacent pending-consumer case. Capture runs before a pending
legacy consumer input is imported. An old receipt and the native history therefore
do not yet include that input. Copying only the missing backup directory would
make recovery reopen while silently omitting the pending history.

### Repair contract

- Authenticate the snapshot against the retained key and current authorization,
  then use its migration receipt to copy exactly the referenced immutable original
  backups. Preserve a historical receipt's authorization for the normal legacy-proof
  check during application reopen. Validate receipt naming,
  file integrity, independence, privacy, and read-only state before publication.
  Keep original backup entry names when the account label has changed.
- Capture a pending `-consumer.json` in a version 2 authenticated inventory.
  Restore the captured bytes, never a later live replacement. An absent entry in
  this inventory proves no consumer input was pending at the capture boundary,
  even if an already-imported, receipt-recorded source still exists.
- Preserve complete version 1 manifests without rewriting their authentication.
  Resume an unchanged version 1 preparation only when its input set is complete.
  Refuse an old snapshot when available evidence shows an uncaptured consumer
  input; do not invent history or silently discard it.
- Authenticate the recovered ciphertext and validate all retained inputs in
  owned staging before publishing the separate recovery directory. Prepublication
  refusals preserve the live store, source inputs, and snapshot artifacts, and
  leave the destination unpublished.
  Recovery never copies the key or rolls back the live account.
- Prove actual application reopen, full authenticated state preservation, native
  plus consumer history retention, exactly-once import, and a byte-stable second
  direct reopen. A raw encrypted-storage open alone is insufficient.

The snapshot is a private recovery set with retained-source dependencies, not a
self-contained export. Keep the original key and referenced legacy backups.
The current-library fixtures establish pre-adoption binding-v2 recovery; they do
not establish execution by a v0.5 backend. A downgrade needs separate compatibility
verification with the intended older executable.

## R2 — backend status replaced persisted auto-save state with null

**Impact: low, incorrect status and suppressed archive-read errors.**

The v3.6.0 status projection returned `auto_save_folder: null` unconditionally even
though start/stop operations still persisted the setting. This affected
`get_secret_backend_status`, `secret_chat_status` without a chat ID, and the
`configure_secret_backend` response. An unreadable archive configuration was also
reported as an ordinary null setting.

The shared fallible projection reads `SecretHistory::auto_save_folder()` again.
All three callers propagate failures while keeping custody-upgrade information.
Tests use real temporary history files: disabled, enabled, changed, reopened, and
disabled-again states, plus malformed archive configuration. The projection is
parameterized by its actual dependencies so these cases do not need a live
Telegram transport or a mocked history implementation.

## Observed regression failure and required completion evidence

The test-first commit `687f0b0d5bd54cf6e5355c7fa7f48b204a951cad` in
[PR #131](https://github.com/KiaroSama/Numera-Telegram-mcp/pull/131) intentionally preserved
both defective production behaviors. On
[Linux x64](https://github.com/KiaroSama/Numera-Telegram-mcp/actions/runs/46874733440/job/143437823677)
and [Linux arm64](https://github.com/KiaroSama/Numera-Telegram-mcp/actions/runs/46874733440/job/143437823303),
2190 cases ran: 2186 passed and exactly four failed, with no skipped tests or
compilation failure. Both application recovery tests reported the missing backup
directory. The status tests observed null instead of the configured folder and
the missing expected read error.

The permanent recovery matrix also covers a store without a legacy receipt,
account-label rename, missing/tampered/hard-linked original backups, old completed
and interrupted inventories, uncaptured old consumer input, and source changes
after capture. Refusal checks repeat and compare owned-tree contents and
read-only flags. A filesystem test verifies cleanup of unpublished read-only
staging without changing retained originals. Successful cases keep the original
storage key separate. If a directory durability operation fails after the final
rename, recovery reports the error and retains the published directory for
inspection; it does not erase that recovery set or claim the destination is empty.

The reviewed inventories are 2197 Linux and 2189 Windows cases. These are expected
identities, not a claim that a future revision passed. Completion requires all
eight latest-head native records, 15 behavior categories, the unchanged 85%
application-core coverage floor, quality and package gates, and the repaired
executable probe. The PR's verification comment must record the actual final head,
run, results, provenance, and limits. Builds, Clippy, and native tests run in
GitHub Actions as required by CONTRIBUTING; local checks are formatting and
whitespace checks.

## Retained decisions and research

- [Pinned Grammers Secret Chat source](https://github.com/KiaroSama/Grammers-Secret-Chat/tree/710c7d776ff927652b3bcf0171a87fce2a7dd541)
  and [the earlier pinned source](https://github.com/KiaroSama/Grammers-Secret-Chat/tree/8af7500d8b26dc5aa3b7209ced8a8173bef7ae61)
  define the actual storage schema boundary. No dependency update is required.
- Telegram's [common-chat method](https://core.telegram.org/method/messages.getCommonChats),
  [pagination rules](https://core.telegram.org/api/offsets),
  [saved gifts](https://core.telegram.org/method/payments.getSavedStarGifts), and
  [saved-gift constructor](https://core.telegram.org/constructor/savedStarGift)
  were compared with the changed adapters and their behavioral tests.
- [GitHub's latest-commit check requirements](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks)
  support verifying the final head rather than reusing an ancestor's green run.
- Cargo, Actions, and Docker Dependabot configuration and the dynamic tag badge
  already exist. Preserve them; do not add a redundant workflow or static badge.
- The configured advisory gate retains its explicit
  [chrono informational exception](https://rustsec.org/advisories/RUSTSEC-2026-0543.html).
  Passing that policy does not mean there are no known advisories. Baseline
  CodeQL likewise retains its documented fingerprint warning and a Windows-only
  unit-fixture macro extraction diagnostic; do not label it perfect coverage.

Live Telegram sign-in, message delivery, server acceptance, and a real older-backend
downgrade were not exercised. They are not inferred from offline test counts.
Cleanup applies to owned probe/download/cache artifacts; private keys, runtime
snapshots, immutable migration backups, and permanent regression tests are not
disposable leftovers.
