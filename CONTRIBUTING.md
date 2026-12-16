# Contributing

The service and its tooling use Rust 2024, with the checked-in Rust toolchain and
`Cargo.lock`. Windows launcher scripts are the explicit PowerShell exception.
Contributions are GPL-3.0-or-later; retain the notices for adapted upstream work.

## Work on the native implementation

Change the source module that owns a behavior,
including its tool schema, validation, output, tests and documentation. Tools depend
on the mockable `backend::Telegram` interface; tests must prove request construction,
refusals, pagination and outcomes without using a real account.

Keep RPC results and user-controlled content out of diagnostics. Never log session
strings, auth keys, login codes, passwords, Mini App launch credentials, raw MCP
arguments or incoming Telegram content. Use explicit UTF-8 for text artifacts and
preserve entity offsets in UTF-16 code units.

## Local checks and hosted CI

```bash
cargo fmt --all --check
git diff --check
```

Run builds, Clippy and the native test suite in GitHub Actions. CI creates private
fixture directories under `RUNNER_TEMP` for each leg. Tests must not share live
account state. Nextest runs each case in its own process so subprocess tests do not
inherit a sibling test's open file lease. Tests that launch children must prove that
those children exit on success and failure.

Approval Bot API tests must distinguish an observed HTTP request from a consumed,
validated delivery acknowledgment. Exercise partial delivery with one owner's
response held, and keep owner, private-chat and message bindings enforced. For
approval-deadline assertions, use controlled Tokio time with an owned blocking gate
to prevent automatic advancement during real loopback I/O, plus an independent
wall-clock watchdog that releases on completion or unwinding. Poll the actual
operation at the boundary; preserve the semantic approval budget and verify the
decision, dispatch count, persisted grants, pending state and terminal prompt edits.

Secret-chat binding migrations must be tested with an authenticated historical v1
ciphertext fixture, not only an already-v2 reopen. Assert one-open recovery,
preservation of native keys/counters/ingress checkpoints, preflight refusals with
unchanged original files, a byte-identical read-only ciphertext backup before
replacement, and interrupted v2-store/v1-receipt recovery. Exercise backup resumption
and conflicts on both Windows and Linux; a Windows flush needs a write-capable
handle even when the retained file is made read-only before flushing.

## Preserve verification types

`resources/migration-baseline.json` records the pre-migration commit, suite inventory
and actual collected parameterized cases. The owner explicitly waived exact test-count
parity: replace language-specific tests with meaningful Rust behavior tests. Do not
inflate the count with repeated names, no-op tests or metadata-only assertions.

`.github/native-verification.json` names real executed tests for each critical behavior
category. `ci parity` checks their JUnit evidence. The catalogue dispatch test verifies
every ordinary-chat tool has a native route; domain tests must separately prove actual
requests, refusals and outcomes. Category membership and counts cannot establish
semantic equivalence, so reviewers must inspect assertions and known gaps.

Every base/renderer leg must match its reviewed operating-system inventory. Rust cfg
cases may differ across platforms; those differences must remain explicit. OS records
contain the tested commit, actual CPU architecture/native compiler host, lock digest,
case identities and outcomes.
`.github/expected-native-legs.json` declares the exact Linux/Windows base and
renderer set for both architectures. `.github/expected-native-tests.json` maps each OS to its reviewed native
case identities so deletion on all systems cannot silently pass. Update it when adding
or deliberately renaming tests. Missing records and unreviewed changes fail.

`tests/rust_launchers.rs` exercises the native account manager and the retained
PowerShell launchers. Its portable cases run with the native suite; Windows-only
cases in `tests/rust_launchers/windows.rs` run on both Windows architectures, including
the separate launcher jobs. Check those jobs after launcher changes. These tests invoke the actual compiled Rust executable where
native behavior is required and use a synthetic child for protocol/exit forwarding.
The four historical PowerShell suites remain recorded in the migration baseline;
they are not files executed by the current workflow. Release jobs use the same `Numera-Telegram-mcp` executable to check top-level help,
`emoji-studio --help` and `operator-plugin --help` on each supported architecture.

## CI and coverage

After every push, dispatch the native tests, Rust lint and Docker workflows for the
pushed branch before advancing it again. This includes a PR head and the eventual
merge commit on `main`. Each dispatch checks out the commit GitHub resolved for that
run. Confirm that its `headSha` matches your pushed commit and wait for every job.
For a branch you have just pushed, run these commands at its checked-out head.

```bash
set -euo pipefail
branch=$(git branch --show-current)
sha=$(git rev-parse HEAD)
for workflow in tests.yml rust-lint-format.yml docker-build.yml; do
  remote=$(git ls-remote --exit-code origin "refs/heads/$branch" | cut -f1)
  test "$remote" = "$sha"
  gh workflow run "$workflow" --ref "$branch"
done
gh run list --commit "$sha" --json name,headSha,status,conclusion,url
```

The native workflow builds release binaries for ARM64 and x86_64 on Linux and Windows
before evaluating behavioral parity. Gitleaks still runs on every push. To publish
a signed release, dispatch `release.yml` from the verified release tag after CI passes.
 Tests, formatting, Clippy, advisory audit, CodeQL,
privacy, Gitleaks current-tree/introduction scans, container replacement and Compose checks remain separate evidence.
The gated native coverage metric is executable application-core source lines: the
union of base and real-renderer reports from all four OS/architecture combinations must reach
85%. `.github/coverage-scope.json` records every source path and its original measurement
basis, including deterministic helpers now located inside tool modules. CI separately
publishes all-production coverage, including API adapters and development/skill helpers.
Scope changes require explicit review; new unclassified source fails the gate. This is
a different measurement from Python's former line/branch collector and must not be
presented as an unchanged numeric result.
Generated third-party protocol code is a dependency, not evidence of application tests.

Before instrumentation, CI runs `cargo llvm-cov clean --workspace` to remove stale
workspace objects/profiles while retaining dependencies. Coverage DA lines outside the
current reviewed source file are rejected.

The status reporter checks the actual run, attempt, job identities and head SHA before
publishing commit statuses. Push and pull-request contexts are distinct, so one
trigger cannot overwrite the other trigger's pending/final result. Do not replace a failing, skipped or missing job with an
unrelated successful workflow. Changes to job names must update
`.github/ci-status-jobs.json` in the same commit.

## Dependency updates and reproduction

After changing `Cargo.toml`, resolve and review `Cargo.lock`; do not use an unlocked CI
build to hide drift. grammers' Codeberg source revision is explicit. Read current
release notes and source before updating it or its Telegram layer; protocol-codec and
adapter tests must follow schema changes together. Dependabot watches Cargo, Actions
and Docker. The advisory job runs `cargo audit --deny warnings` against `Cargo.lock`
without exceptions.

The always-run Gitleaks gate scans every regular tracked source file and the exact
PR/push introduction range, including merge diffs. A separate manual historical audit
scans all fetched refs and can report inherited findings without rewriting history.
The custom reachable-blob shape scanner retains its original bounded-buffer and
exact verified synthetic-Qt-blob exception; it never exempts a path or rule family.

The manual reproduction workflow archives tracked source, a Git bundle and vendored
locked Rust dependencies, then proves an offline rebuild with an empty Cargo cache.
It does not export home directories, local configuration, sessions, environment dumps
or logs. A compatible Rust toolchain, native linker and system libraries are still
required; the artifact is not an operating-system image.
