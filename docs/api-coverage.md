# Native API coverage

The native catalogue has 406 tools: 371 cloud tools and 35 secret-chat tools.
Before startup, the server checks that every advertised tool has a native dispatch
route. The Rust tests exercise requests, responses and failures. The route check
alone does not establish parity.

| Native domain | Catalogue tools |
| --- | --- |
| `advanced` | 96 |
| `documents and upload preparation` | 2 |
| `identity` | 154 |
| `local` | 25 |
| `messaging` | 86 |
| `visual` | 8 |
| [Secret chats](COMMANDS.md#secret-chat-tools) | 35 |

See [COMMANDS.md](COMMANDS.md) for exact tool names and the runtime schema for current
arguments/defaults. Telegram API layer 237 is pinned with grammers 0.12.0. Where grammers lacks a high-level helper, the native adapters validate raw
requests against the TL schema. The pinned grammers sender
requests missed updates on the existing account pool after a home-DC disconnect.
If a non-retryable channel or decoding error stops the update stream, ordinary RPCs
can still use the connection. Updates resume on the next connection. Session and
transport failures still retire the pool. Fixed warning messages distinguish retries,
connection retirement, and decode or non-auth RPC errors. They omit RPC codes,
RPC names and message text.
`transcribe_audio` uses an allowed local file and returns Whisper segment times in
seconds. It has no hosted-engine or Telegram fallback.

## General topic

Telegram uses topic ID `1` to scope General, but General has no ordinary message to use as a send root. `send_message`, `reply_to_message`, `send_gif` and forwards use the ordinary chat route; a reply still names the message it replies to. Typing and mark-read operations keep the explicit topic scope.

`get_messages`, `get_history`, `list_messages` and `search_messages` verify the forum, filter General locally and count only matching messages toward page offsets. `scan_limit_reached` means the scan could not finish; it does not prove that no further General messages exist. See the [Telegram forum reference](https://core.telegram.org/api/forum), [reader regressions](../tests/rust_messaging_branches/general_and_layer234.rs), and [send regressions](../tests/rust_messaging_branches/send.rs).

## Verification boundaries

- Protocol tests verify TL flags, integer widths, vector/bytes encoding, schema drift
  and refusal of malformed values.
- Domain tests use a mockable Telegram backend to verify real RPC method/argument
  construction, permission-sensitive branches, paging limits and explicit partial
  or unknown outcomes.
- Storage and approval tests exercise account isolation, valid UTF-8, atomic state
  updates, path containment, single-use owner grants and untrusted content handling.
- Media, visual and export tests distinguish actual bytes/rendered frames from
  structured metadata, and report platform/runtime restrictions explicitly.
- Native build, renderer and launcher CI jobs provide operating-system-specific proof.

The historical baseline is 6,117 collected Python cases across 302 suites plus four PowerShell
suites. Exact native test-count equality was explicitly waived. The native test inventory
is independently recorded so silent deletion remains detectable. Combined application-core
source-line coverage must reach 85%, with the full all-production metric published
separately and each scope decision recorded in `.github/coverage-scope.json`. Test counts and category labels do not substitute for
reviewing the assertions or for authorized live Telegram checks.

## Secret chats

[Grammers Secret Chat](https://github.com/KiaroSama/Grammers-Secret-Chat) (`grammers-secret-chat` v0.8.2) handles
native MTProto 2.0 secret chats over the existing account connection. The server
commits incoming encrypted updates to durable storage before acknowledging them.
On first open, it creates a read-only backup of a supported legacy secret-chat store
and migrates it after verifying authorization identity and before normal update
consumption. See the [migration notes](MIGRATION.md#secret-chat-store-migration)
and the [35 tools in six groups](COMMANDS.md#secret-chat-tools). The connected
backend automatically attempts the incoming handshake on `ChatRequested`.
`accept_secret_chat` is the owner-gated MCP tool for accepting a known pending
incoming chat by ID. Both routes use the same handshake and confirm readiness
before reporting success.
`export_secret_chat` does not support `peer_user` filtering. The runtime refuses a
nonempty filter instead of exporting an unfiltered chat.

## Restricted capabilities

Native window capture requires Windows. Optional TGS rendering requires a reviewed
rlottie shared library. Native export output is not necessarily byte-identical to
Telegram Desktop, Qt or mozjpeg output. See the [migration notes](MIGRATION.md) for
lifecycle and export limits.

Chat and forum-topic allowlists check source and destination and refuse operations
that cannot enforce the restricted scope. A newer Telegram layer does not make all
upstream Python behavior available.

Live Telegram sign-in, Premium-only features, administrator permissions, proxy routing
and server-side acceptance need real authorized credentials/inputs. Offline CI does not
claim those checks ran.

## Upstream sync

### Upstream sync (2026-12-17, v3.9.0)

- Advance [Lonami/grammers `24326e69044e`](https://codeberg.org/Lonami/grammers/commit/24326e69044e08bd66e6eb3175f65903be6d1a10) to Layer 237 and [Grammers Secret Chat v0.8.3](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.8.3) to allow initial `GetState` on pristine zero checkpoints (`date == 0`), avoid `channelDifferenceTooLong` panics, and log `DurableIngress` refusal stages.
- Adopt `chigwell/telegram-mcp` `#629`, `#631`, `#632`, `#633`, `#634`, `#635`, `#636`, and `#641`: `page`/`page_size >= 1`, `TELEGRAM_ALLOWED_FOLDERS` live refresh + `TELEGRAM_BLOCKED_CHAT_IDS`, filtered `export_contacts`, `send_scheduled_messages_now`, `edit_message_media` `force_document`, `list_stories`/`get_stories_feed`, `set_chat_username`, `get_post_comments`, and `set_discussion_group` unlinking, plus extended recurring schedules and 1-on-1 send-when-online (`0x7FFFFFFE`).

### Upstream sync (2026-12-16, v3.8.0)

- Keep [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) on Layer 234 and advance [Grammers Secret Chat v0.8.2 `1423c09dc062`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/1423c09dc062a3856a38984cf2dc7fe2132b3569) to recover cloud `pts` on monotonic `updates.differenceTooLong` while preserving the secret-chat `qts` frontier.
- Added profile saved music detection and download (`get_user_saved_music`, `download_user_saved_music`), paid Stars message requirement inspection and `allow_paid_stars` sends (`get_paid_message_requirement`), and Stars paid media inspection, purchase, and download (`inspect_paid_media`, `buy_paid_media`, `download_media`).

### Upstream sync (2026-12-14, v3.7.1)

- Keep [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) on Layer 234 and [Grammers Secret Chat v0.8.1 `c799051bbd40`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c799051bbd40ab1e34c660cc580de5ad9733ca61). Upstream `Lonami/grammers` moved to `24326e69044e` (Layer 237), which awaits coordinated `Grammers-Secret-Chat` alignment.
- Checked `chigwell/telegram-mcp` through [v3.5.22 `d12cf230e9fa`](https://github.com/chigwell/telegram-mcp/releases/tag/v3.5.22): [#626](https://github.com/chigwell/telegram-mcp/pull/626) and [#627](https://github.com/chigwell/telegram-mcp/pull/627) are Python-only refactors already unified in native Rust (`floodgate` and `access` policy); [#625](https://github.com/chigwell/telegram-mcp/pull/625) and open [#628](https://github.com/chigwell/telegram-mcp/pull/628) are deferred outside this health-probe patch.

### Upstream sync (2026-12-13, v3.7.0)

- Keep [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) on Layer 234 and [Grammers Secret Chat v0.8.1 `c799051bbd40`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c799051bbd40ab1e34c660cc580de5ad9733ca61). Both revisions were unchanged.
- The native adapters implement the 14 selected units (U01 through U14) from chigwell through [v3.5.18 `af3bb4ade921`](https://github.com/chigwell/telegram-mcp/commit/af3bb4ade921c5a89c3887ce72981054af79e8fd). They cover exposure and read-status controls, public links, message lookup and formatting, chat snapshots, communities, public-post quotas, transcription errors, rate limits and bulk writes. [#623](https://github.com/chigwell/telegram-mcp/pull/623) keeps deferred errors out of successful batch reads. [#624](https://github.com/chigwell/telegram-mcp/pull/624) adds `report_spam` for eligible chats, separate from reporting a false positive.
- [#615](https://github.com/chigwell/telegram-mcp/pull/615) concerns a webhook route with no native counterpart. The later [v3.5.19 `227af9d66c24`](https://github.com/chigwell/telegram-mcp/releases/tag/v3.5.19) adds the account's own reactions to engagement results ([#625](https://github.com/chigwell/telegram-mcp/pull/625)), outside this comparison. [v3.5.20 `47d4491bcc20`](https://github.com/chigwell/telegram-mcp/commit/47d4491bcc20b65b20708db7ac67a20710ca6514) adds caption removal and scheduled forwarding ([#617](https://github.com/chigwell/telegram-mcp/pull/617)). The native adapter already maps `drop_captions` and `when` to those Telegram fields.

### Upstream sync (2026-12-05, v3.6.2)

- Retain [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) for `grammers-mtproto` and `grammers-tl-types`. The upstream head and the pinned Telegram Layer 234 are unchanged.
- Retain [Grammers Secret Chat v0.8.1](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.8.1). Its latest release and main still match [`c799051bbd40`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c799051bbd40ab1e34c660cc580de5ad9733ca61), which also pins the Grammers client, sender and session crates.
- Reviewed [chigwell/telegram-mcp v3.3.59](https://github.com/chigwell/telegram-mcp/releases/tag/v3.3.59) at [`b2b386d94794`](https://github.com/chigwell/telegram-mcp/commit/b2b386d94794752fb212c97e0bc734c7c1b50125). [#448](https://github.com/chigwell/telegram-mcp/pull/448) changes only the Docker build cache configuration. [#449](https://github.com/chigwell/telegram-mcp/pull/449) handles numeric chat IDs supplied as strings; the native export resolver already accepts both numbers and strings.
- For [#450](https://github.com/chigwell/telegram-mcp/pull/450), native uploads already send large documents in parts using `inputFileBig`. No live upload was tested. The native resolver checks saved account aliases and, absent an alias match, treats digit-only input that parses as an integer as a peer ID. Upstream tries an unsigned numeric string as both a peer ID and a phone number and declines to save the alias if those lookups identify different peers. That lookup behavior differs and was not ported.

### Upstream sync (2026-12-02, v3.6.1)

- Kept [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) for `grammers-mtproto` and `grammers-tl-types`. Telegram Layer 234 is unchanged.
- Upgraded to [Grammers Secret Chat v0.8.1](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.8.1) at [`c799051bbd40`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c799051bbd40ab1e34c660cc580de5ad9733ca61). The backend, client, sender and session crates use the same revision.
- Reviewed [`chigwell/telegram-mcp` v3.3.52](https://github.com/chigwell/telegram-mcp/releases/tag/v3.3.52) at [`81b5d534ee65`](https://github.com/chigwell/telegram-mcp/commit/81b5d534ee65c82578c5223f9738fecb2a320002). We did not port [#442](https://github.com/chigwell/telegram-mcp/pull/442), which changes only CI, release tooling and docs. The [v3.3.53 follow-up](https://github.com/chigwell/telegram-mcp/releases/tag/v3.3.53), [#443](https://github.com/chigwell/telegram-mcp/pull/443), also changes only release tooling and docs.

- The CI repair recheck kept both Grammers revisions. [`chigwell/telegram-mcp` v3.3.56](https://github.com/chigwell/telegram-mcp/compare/v3.3.53...v3.3.56) at `8b1e4cdcd8db` required no port: #444 through #447 change documentation, CI, release tooling, or packaging.

### Upstream sync (2026-12-02, v3.6.0)

- Keep [Lonami/grammers `11e13a98`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) for `grammers-mtproto` and `grammers-tl-types` (Layer 234).
- Adopt [Grammers Secret Chat v0.8.0](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.8.0) at [`710c7d776ff9`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/710c7d776ff927652b3bcf0171a87fce2a7dd541). The renamed `grammers-secret-chat` runs without default features; `grammers-client`, `grammers-mtsender` and `grammers-session` use the same revision.

The upgrade addresses all three custody blockers: it verifies an independent, read-only pre-upgrade snapshot of the v2 store and its matching sidecars before the first write, with restore limited to offline recovery; it rejects two-key buffered gaps without key provenance; and it rejects duplicate JSON keys, numeric aliases, and migration locks that are nonempty or not regular files. Fresh stores are marked separately so they cannot be selected as pre-upgrade snapshots.

[Upstream `chigwell/telegram-mcp` v3.3.50](https://github.com/chigwell/telegram-mcp/releases/tag/v3.3.50), HEAD [`238fd1a1427d`](https://github.com/chigwell/telegram-mcp/commit/238fd1a1427db80ada4019e1da3315c446db83b2):

| Upstream PRs | Decision |
| --- | --- |
| [#430](https://github.com/chigwell/telegram-mcp/pull/430) | Already handles `STATS_MIGRATE` for channel statistics. |
| [#432](https://github.com/chigwell/telegram-mcp/pull/432), [#437](https://github.com/chigwell/telegram-mcp/pull/437) | Adapted exact-title fallback after username errors for non-`@` inputs. This addresses [issue #431](https://github.com/chigwell/telegram-mcp/issues/431) without widening the allowlist. |
| [#433](https://github.com/chigwell/telegram-mcp/pull/433), [#438](https://github.com/chigwell/telegram-mcp/pull/438) | Adapted topic and silent options for polls and contacts and exposed the topic selector for scheduled sends. |
| [#434](https://github.com/chigwell/telegram-mcp/pull/434), [#441](https://github.com/chigwell/telegram-mcp/pull/441) | Adapted explicit message-ID reads, topic and sender selection for forwards, and sanitized display filenames. Each result must pass access checks, and forward options remain bound to approval. The native forwarder already supports `drop_author`. |
| [#435](https://github.com/chigwell/telegram-mcp/pull/435) | Not applicable: Telethon's `:memory:` session behavior. |
| [#436](https://github.com/chigwell/telegram-mcp/pull/436) | Adapted message IDs for poll, contact, GIF and voice sends. The response includes an ID only when Telegram correlates it with the send's `random_id`. |
| [#439](https://github.com/chigwell/telegram-mcp/pull/439) | Already uses the native `SenderPool`. |
| [#440](https://github.com/chigwell/telegram-mcp/pull/440) | Not applicable: Telethon's reconnect loop. Keep the native keepalive and unknown-outcome handling. |

`list_peer_gifts` uses `payments.getSavedStarGifts` and can also request `payments.getStarGiftCollections`. `get_common_chats` keeps raw output by default and adds a summary format with pagination. Both tools enforce whole-peer access where applicable.

## Upstream sync (2026-11-28, v3.5.0)

- [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd): adopted for `grammers-mtproto` and `grammers-tl-types` alongside the unified vendored `grammers-client`, `grammers-mtsender`, and `grammers-session` tree (layer 234, `TCP_NODELAY`, and `Client::authorization_key_tag()`).
- [Grammers Secret Chat `v0.5.0`](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.5.0) ([`8af7500d8b26`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/8af7500d8b26dc5aa3b7209ced8a8173bef7ae61)): adopted across all 35 secret-chat tools with `AuthorizationBinding::v2` and automatic idempotent `v1` to `v2` `.v1.enc` custody migration (`binding_migration::migrate_v1_enc_store_to_v2`).
- The 2026-11-28 custody audit rechecked `Lonami/grammers` at `11e13a98`. Keep that pin at layer 234; the head change only sets `TCP_NODELAY`.
- [Grammers Secret Chat v0.6.0](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.6.0) (`935ed575244e`): defer and retain v0.5.0. Three persisted-data gaps block adoption:
  1. Historical encrypted stores and plaintext imports can contain buffered gaps and an old key without any record of which key authenticated each gap. Migration must not guess a key.
  2. The new version rejects duplicate keys, numeric aliases, and nonempty lock files. Safe recovery from those legacy inputs remains unproved; ambiguous data must not be silently normalized.
  3. v0.6.0 writes fields that v0.5.0 may reject. Downgrade requires a verified restore of pre-upgrade state. The v1 migration backup does not cover an already-v2 store before a dependency upgrade.
- [chigwell/telegram-mcp #429](https://github.com/chigwell/telegram-mcp/pull/429) (`039b8d7a6839`): `ALREADY_HAVE` for mixed-case HTTP header names and surrounding whitespace in protocol-version routing on the wire. This source comparison does not establish parity for duplicate version headers or values injected directly into the transport.
- [chigwell/telegram-mcp #428](https://github.com/chigwell/telegram-mcp/pull/428) (`view_video` demuxer restriction): `ALREADY_HAVE` (`-format_whitelist` already enforced on both `ffprobe` and `ffmpeg`).
- [chigwell/telegram-mcp #427](https://github.com/chigwell/telegram-mcp/pull/427) (duplicate/empty `Origin` headers): `ALREADY_HAVE` (case-insensitive `Origin` rejection and strict validation already enforced in `src/server/http.rs`).
- [chigwell/telegram-mcp #426](https://github.com/chigwell/telegram-mcp/pull/426) (`download_media` content protection): `ALREADY_HAVE` (`ttl_seconds` and channel `noforwards` checks already enforced).
- [chigwell/telegram-mcp #424](https://github.com/chigwell/telegram-mcp/pull/424) (`download_media` opt-in JSON metadata): deferred; the native tool already returns structured JSON metadata.

## Upstream sync (2026-11-28, v3.4.1)

- [Lonami/grammers `11e13a989a75`](https://codeberg.org/Lonami/grammers/commit/11e13a989a754f9cf01a798480a2e20ce9e5b1fd) uses Telegram API layer 234 and sets `TCP_NODELAY` on connections to Telegram. The local proxy tunnel already sets that option. Keep the protocol crates at `02367f9711ca` to match the pinned secret-chat backend.
- [Grammers Secret Chat](https://github.com/KiaroSama/Grammers-Secret-Chat) stays pinned at [`bf0fc26906f1`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/bf0fc26906f17b56ddb21634fa2b415d11de9126) for all 35 tools and existing `.v1.enc` stores. The review covered [v0.4.0](https://github.com/KiaroSama/Grammers-Secret-Chat/releases/tag/v0.4.0) and the subsequent [`aeb38f93`](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/aeb38f9311e144f18dbc07cffc501733d253cc15). An upgrade still needs compatible manager methods for media and service actions, the generated layer 202 secret-chat TL types, durable storage of incoming updates before acknowledgment, and a migration path for existing `.v1.enc` stores.
- [chigwell/telegram-mcp #423](https://github.com/chigwell/telegram-mcp/pull/423): defer `mark_messages_read`. The existing `mark_as_read` and `mark_topic_as_read` tools cover the current workflows.
- [chigwell/telegram-mcp #425](https://github.com/chigwell/telegram-mcp/pull/425): the Python HMAC fix for non-ASCII `?sig=` values does not apply. This Rust server exposes no equivalent signed media route.

## Upstream sync (2026-11-27)

| Upstream | Revision | Decision |
| --- | --- | --- |
| [Lonami/grammers](https://codeberg.org/Lonami/grammers/commit/02367f9711ca3589a8bbb02e4128aca1631c77c4) | `02367f9711ca` (HEAD `11e13a989a75` checked) | Retain pinned layer 234 revision `02367f9711ca` for v3.3.1. |
| [Grammers Secret Chat](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/bf0fc26906f1) | `bf0fc26906f1` | Adopt the layer 234 revision with refreshed export integrity hashes and the corrected synthetic layer 234 fixture. |
| [chigwell/telegram-mcp](https://github.com/chigwell/telegram-mcp/commit/519899cca9) | `519899cca9` (`v3.3.31`) | [#412](https://github.com/chigwell/telegram-mcp/pull/412) (`view_video`) and [#420](https://github.com/chigwell/telegram-mcp/pull/420) (explicit forum `topic_id`) are ported. Open PRs [#421](https://github.com/chigwell/telegram-mcp/pull/421) (webhook draft), [#422](https://github.com/chigwell/telegram-mcp/pull/422) (draft forum topic), and [#411](https://github.com/chigwell/telegram-mcp/pull/411) (Python test speed) are deferred or not applicable. |

## Upstream recheck for v3.4.0 (2026-11-27)

| Upstream | Revision | Decision |
| --- | --- | --- |
| [Lonami/grammers](https://codeberg.org/Lonami/grammers/commit/11e13a989a75) | `11e13a989a75` (pin `02367f9711ca`) | `TCP_NODELAY` adopted in `src/proxy/tunnel.rs`. `grammers-mtproto` and `grammers-tl-types` remain pinned to `02367f9711ca` (layer 234) so Cargo resolves a single `grammers` crate graph alongside `kiaro-secret-chat` `bf0fc26906f1`. |
| [Grammers Secret Chat](https://github.com/KiaroSama/Grammers-Secret-Chat/commit/c166c65) | `v0.3.1` (`c166c65`) | Evaluated, not bumped directly. `kiaro-secret-chat` stays on `bf0fc26906f1` so all 35 secret-chat tools and existing `.v1.enc` stores keep working, because `v0.3.1` narrowed the crate API and removed `StrongSecretChatManager` and `DurableIngress`. |
| [chigwell/telegram-mcp](https://github.com/chigwell/telegram-mcp/pull/421) | PR #421 (`752f375754c6`) | `ALREADY_HAVE` and `NOT_APPLICABLE`: incoming event feeds and authenticated HTTP bearer transport already exist, and inbound webhook endpoints were not requested. |
| [chigwell/telegram-mcp](https://github.com/chigwell/telegram-mcp/pull/422) | PR #422 | `ALREADY_HAVE`: `save_draft` and `clear_draft` already send forum `topic_id` as `top_msg_id`; added regression test `topic_draft_reply_defaults_to_the_topic_root`. |
