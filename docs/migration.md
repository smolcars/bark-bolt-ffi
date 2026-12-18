# Installing and migrating

SDK v0.14.0 uses [Bark 0.9.3](https://gitlab.com/ark-bitcoin/bark/-/tags/lib-0.9.3)
(`cc63468c0fb84af6cceb68cfea2e2903dc55eeef`) through BoltFFI 0.31.1.
The API and ABI have changed since v0.13.0. Install matching bindings
and native libraries for [Swift](#swift) or [Kotlin](#kotlin).

## Bark 0.9.3 (v0.14.0)

**Check the provider before boarding.** The new board protocol requires
a server running 0.9.1 or later with watchmand. The SDK uses the provider's
existing public endpoint. The Compose services in this repository are only
for isolated RegTest verification.

Back up the wallet before first open.
Bark migrates existing SQLite databases in place, adding `bark_board` (44)
and `bark_htlc_preimage` (45). Pending legacy boards keep their original
funding transaction. Downgrading a migrated database is untested.
The [validation record](validation/bark-093-2026-12-18.md) covers a
pending board carried across the upgrade and a self-signed refresh.

### Swift and Kotlin changes since v0.13.0

| Previous use | Updated app code |
| --- | --- |
| `wallet.refreshServer()` | Use `wallet.reconnectServer()` to replace the validated server connection. |
| `wallet.maintenanceDelegated()` | Set `Config.autoRefreshStrategy` to Swift `.delegated` or Kotlin `AutoRefreshStrategy.DELEGATED` when opening the wallet, then call `maintenance()`. |
| `Config.serverAccessToken` | Remove the argument. Prefer named arguments for the updated config record. |
| `refreshVtxos(…)` returning a debug string | Handle an optional `RoundStatus`. Confirmed and unconfirmed carry `fundingTxid`. Failed carries `error`. Pending and canceled have no payload. |
| `maintenanceRefresh()` returning a debug string | Handle an optional `MaintenanceRefresh`. Self-signed carries `status` and delegated carries `roundStateId`. An absent result means no refresh was submitted. |
| Reading server capabilities | `ArkInfo` adds `maxBoardAmountSats`, `maxRoundAmountSats`, `maxRoundParticipationInputs`, `maxOffboardInputs` and `tosLink`. The SDK already exposed `mailboxPubkey`. |
| Finding a Lightning send after settlement | `wallet.lightningSendMovementId(paymentHash)` reads the latest attempt's local movement ID, or nil/null if none was recorded. In Swift use the `paymentHash:` argument label. |
| Reading a VTXO | `userPubkey` can be absent. Use `htlcPolicy` for a two-user contract. Use `hasScriptArkoorGenesis` on a full encoded VTXO to check its ancestry. |
| Creating Lightning invoices | Read `expiresAt` as absolute Unix seconds. `bolt11Invoice` and `bolt11InvoiceForAddress` take an optional final `expirySecs` duration. |

Use `decodeBolt11Invoice` to inspect an invoice without a wallet. It returns
the payment hash, optional millisatoshis and rounded-up sats, description
or description hash, payee public key, and creation and expiry times in
Unix seconds. Check expiry before paying. Use the paying wallet's
`parsePaymentRequest` for network validation.

`extractTxFromPsbt` and custom wallet signing callbacks require a final
scriptSig or witness on every input. P2WPKH, P2WSH and P2TR require a
nonempty final witness. For P2SH, the final scriptSig must supply the
matching redeem script. If it wraps P2WPKH or P2WSH, include the final
witness too. The SDK checks finalization without verifying signatures.

### Wallet inspection and recovery

Pass a filesystem path or a local `file:` URL to both wallet constructors.
Percent-encode literal `?` and `#` characters in URLs. `readDatadirInfo`
returns the SQLite path, network and fingerprint without opening a migrating
connection. `walletExists` checks for an initialized identity. Missing or
uninitialized wallets return nil/null and false. Unreadable databases throw.

Use `balanceSummary()` for spendable, needs-refresh, pending and total sats.
Use `pendingArkoorReceives()` to distinguish missing registration from
rejected or lost inputs. `syncPendingArkoorReceives()` and
`syncPendingRecovery()` drive those parts of a sync separately.
`entireWalletExitVtxos()` previews eligible inputs. Bark can omit VTXOs
whose full records are unreadable. In that case `startExitForEntireWallet()`
fails before starting any exits.
`listLiveExits` and `listFinishedExits` filter the exit history and accept
the same detail flags as `listAllExits`.

### User-to-user HTLCs

**Back up the wallet database.** A seed restore alone cannot find these
contracts. Keep the preimage and full package private. Reuse of a preimage
can expose another payment. See [Bark's recovery notes](https://gitlab.com/ark-bitcoin/bark/-/blob/lib-0.9.3/bark/src/htlc.rs).

1. The recipient calls `generatePreimage()`, `paymentHashForPreimage` and
   `deriveStoreNextKeypair()`. Share only the hash and the stored public key
   with the payer. Agree on the amount and absolute expiry height.
2. The payer checks `tipHeight()` and calls `createHtlc` with the amount in
   sats, claim key, hash and absolute block height. Send **all** returned hex
   strings to the recipient over a private channel. A payment can have
   multiple VTXOs.
3. The recipient uses `decodeVtxo` to verify each `htlcPolicy`, including the
   key, hash and contract expiry. Check there is enough time to claim. The
   VTXO's own expiry is different. Call `claimHtlc` once with the full list,
   preimage and independently agreed `expectedAmountSats`. The SDK rejects
   duplicates and wrong totals before Bark handles the claim. Bark can
   skip outputs that were already refunded and claim the rest. Sum
   `amountSats` on the returned VTXOs before crediting the full payment.
4. Both wallets continue syncing. A failed call may already have stored an
   action. Check `pendingHtlcSends()`, `pendingHtlcReceives()` and
   `htlcVtxos()` before retrying. Use `vtxoEncoded` on the stored contract
   IDs to re-export a package. `syncPendingHtlcs()` resumes actions, learns
   the preimage after settlement and attempts refunds after expiry. The payer
   can retrieve the preimage with `htlcPreimage`. Monitor exits if the
   server cannot cosign. Manual unlock cannot release HTLCs.

### Boarding safely

Use `boardWithExpiry` for a selected amount or the whole onchain balance,
or `boardFundingAddressWithExpiry` for an externally funded board. Both take
an absolute block height within the server's lifetime limit.
`legacyBoardFundingAddress` reproduces a historical address from its stored
key index and expiry. Reserve it for recovering old boards.


1. Call `boardFundingAddress()` once per proposed external transaction.
   Retain the **entire** `BoardFundingAddress`, including `session`. Its
   `BoardCosignSession` contains the ephemeral server public key and public
   nonce in hex. Only legacy addresses omit it.
2. Have the funding wallet build a PSBT paying the address. **Do not
   broadcast it yet.** Pass the PSBT and unchanged record to `boardPsbt`
   promptly. The default session lifetime is ten minutes. Until it succeeds
   there is no signed exit transaction. Never change the transaction ID
   after cosigning.
3. A changed transaction or consumed session requires a new address and
   PSBT. For prepared boards, `prepareBoard` opens the session without a
   wallet write. After a `notAttempted` cosign failure, discard the proposal
   and prepare again. For an uncertain outcome, check pending boards and
   history before taking any further action. Retry a durable board only with
   its original bytes. See [prepared boarding](#prepared-boarding-and-stored-exits-v050).
4. Continue syncing until registration completes. The server's trust threshold
   and watchmand processing both affect when funds become spendable.

### Refresh and payment behavior

A sync can now schedule a delegated refresh for each spendable VTXO. A future
participation can appear in `pendingRoundStates()` while its inputs remain
spendable. An earlier schedule survives a later request. Check the returned
height and input IDs. Explicit refresh can include other due VTXOs, and
`getVtxosToRefresh()` returns at most one participation. Bark 0.9.3 cannot
cancel a pending delegated participation.

- Use `interactiveRefreshSet` to include due VTXOs and
  `vtxosWithinParticipationLimits` to preview a single participation.
  `joinNextRoundRefresh` registers without waiting. Use the daemon or
  `progressPendingRounds` to advance it. `requestDelegatedRefresh` returns
  every covering round, with an optional height for future scheduling.
- Call `runRefreshManager()` for automatic scheduling when the daemon is
  off or `daemonManualSync` is true. The manual-sync daemon runs a heartbeat
  and leaves standalone workers running. The automatic daemon takes over
  both scheduling and mailbox processing. `shutdownRefreshManager()`
  drains the standalone worker and publishes a final report. It leaves the
  daemon alone. For manual control use `flushRefreshSchedule()` or
  `flushRefreshScheduleIfDue()`. The latter returns nil/null if already current.
- Subscribe with `refreshManager()` before starting work. `nextChange()`
  waits for a new generation and `nextReport()` for a new published flush.
  Updates coalesce. Call `stop()` on the subscription to end both waits.
  This leaves the worker running. Read `latestRefreshReport()` for the
  most recent publication. Check failures, stale rounds and unrefreshable
  VTXOs even after a successful flush. `refreshGeneration()`,
  `refreshFlushDue` and `vtxoRefreshScheduleFreeze()` expose scheduling state.

`autoRefreshStrategy` controls early refresh. Self-signed is the default.
Disabled still permits scheduled delegated refreshes. The inclusive
`vtxoRefreshExpiryThreshold` rises from 144 to 216 blocks on mainnet and
from 12 to 36 elsewhere. Review any hard-coded thresholds. The SDK makes
`vtxoRefreshScheduleMargin`, `vtxoRefreshParticipationDelta` and
`vtxoRefreshScheduleGrace` optional, so omitted values use Bark's network
defaults. The margin must be at least 12 and below the threshold. Threshold
minus margin must cover the exit margin plus schedule grace or opening fails.

An incoming Ark transfer can remain pending until server registration.
New outgoing Ark movements include `destination_vtxos` in their metadata.
`parsePaymentRequest` also handles supported Money Badger merchant QR codes.
Movement timestamps remain RFC 3339 strings, now in UTC. Numeric timestamps
remain Unix seconds.

The daemon resumes interrupted seed recovery during sync. Bark also persists
delegated round outputs before sending forfeits, reconciles rounds that the
server finished while the wallet was offline, and rejects duplicate VTXOs
in Lightning receives.

### Upstream release scope

The [Bark changelog](https://gitlab.com/ark-bitcoin/bark/-/blob/lib-0.9.3/CHANGELOG.md)
covers all three releases. Most wallet changes come from 0.9.1 and 0.9.2.
The 0.9.3 hotfix addresses a first-TLS-connection panic in upstream binaries.
The SDK retains flat daemon settings and the `BoardFundingAddress` name.
Bark handles persistence, including loading old `Redelegating` rounds as
canceled. CLI, REST and admin commands remain upstream.

## Swift

Add `https://github.com/smolcars/bark-bolt-ffi` in Xcode's package dependencies,
select version 0.14.0 and link the `BarkBoltFFI` product. To pin SwiftPM to
the release, use the following entries in your package manifest.

```swift
.package(url: "https://github.com/smolcars/bark-bolt-ffi.git", exact: "0.14.0")
// Target dependency:
.product(name: "BarkBoltFFI", package: "bark-bolt-ffi")
```

Import `BarkBoltFFI`. The root manifest downloads the release XCFramework and
checks its SHA256. Generated Swift/C sources and build provenance are committed
under `sdk/swift`. No Rust build is needed by a released Swift consumer.
Local examples instead consume `dist/apple` produced by `scripts/build-sdk.sh`.

## Kotlin

Build Android AAR and the current host's JVM JAR with:

```sh
scripts/install-boltffi.sh
BOLTFFI="$PWD/target/tools/boltffi" scripts/build-sdk.sh android --release
./gradlew :sdk:android:assembleRelease :sdk:jvm:jar :sdk:jvm:testPackaged
./gradlew :sdk:android:publishToMavenLocal :sdk:jvm:publishToMavenLocal
```

Use `mavenLocal()` with `io.github.niteshbalusu11:bark-bolt-ffi-android:0.14.0`,
or the host-specific `bark-bolt-ffi-jvm-darwin-arm64` / `bark-bolt-ffi-jvm-linux-x86_64`
artifact. Import `io.github.niteshbalusu11.bark.*`. The Maven POM supplies the
coroutines dependency. The Android AAR embeds all three JNI ABIs and consumer
R8 rules. JVM JARs contain the native library for the build host; choose a JAR
matching the deployment OS/architecture. Linux CI builds on Ubuntu24.04; rebuild
locally when targeting an older libc. Maven Central publication is separate.
GitHub releases attach versioned AAR/JAR/POM files. Verify the
[v0.14.0 assets](https://github.com/smolcars/bark-bolt-ffi/releases/tag/v0.14.0)
against `SHA256SUMS`. The release includes the Linux x86_64 JVM JAR.
Build the Darwin JVM JAR from source. Use matching v0.14.0 bindings and native binaries,
including on Swift. 0.7.0 changed the ABI of `BarkError`, `ExitProgressStatus`, `EmergencyExitFeeEstimate` and `BroadcastOutcome`; 0.7.1, 0.7.2 and 0.7.3 do not change it further, 0.8.0 only adds two `Wallet` methods, 0.9.0 only adds `Wallet.nextUnusedAddress()` and `OnchainWallet.nextUnusedAddress()`, 0.10.0 only adds `Wallet.trustAndAdoptServerVtxoStatus()` with its `ServerStatusAdoption` and `VtxoInFlightState` enums, and 0.11.0 only adds `Wallet.presignEmergencyExit()`, `Wallet.remainingExitTransactions()` and `Wallet.bolt11InvoiceWith()` with their records and `PresignedExitStatus` enum. 0.12.0 breaks the API for Bark 0.9.0: see [its section](#bark-090-v0120). 0.13.0 adds `RoundState.inputVtxoIds` (ABI change on `RoundState`; see [CHANGELOG.md](../CHANGELOG.md#0130)). GitHub Actions also uploads artifacts and
example APKs. To use a downloaded AAR or JVM JAR directly, include it as a local
file dependency and declare `org.jetbrains.kotlinx:kotlinx-coroutines-core:1.10.2`
explicitly; local file dependencies do not resolve the attached Maven POM.

## Breaking API and ownership changes

| Area | New contract |
| --- | --- |
| Swift module | `BarkBoltFFI` |
| Kotlin namespace | `io.github.niteshbalusu11.bark` |
| Errors | `BarkError.code` classifies supported failures and `message` retains the complete Rust error chain; update catches that matched the old UniFFI enum. Unexpected callback exceptions are converted to this error. |
| Factories | BoltFFI uses concrete object factories. Swift `Wallet.openWithOnchain(...)`, Kotlin `Wallet.openWithOnchain(...)` construct a wallet with an existing onchain handle. |
| Open arguments | `WalletOpenArgs` contains values only. Pass the onchain object separately to `openWithOnchain`; `open` supports wallets without one. |
| User agent | Set `Config.userAgent` explicitly to send a custom value. BoltFFI does not infer a Swift/Kotlin user-agent from build-time language variables. |
| Defaults | Optional config fields use nil/null defaults. Check generated declarations for unsigned integer and enum spellings. |
| Kotlin resources | Object wrappers implement `close()`. Keep them alive while needed and close notification/onchain/wallet wrappers during teardown. In-flight native work retains its own references. Calling a closed wrapper fails. |
| Swift resources | ARC releases native handles. The separate concurrency adapter marks synchronized native object wrappers Sendable for Swift 6 actor crossing. |
| Callbacks | Implement all methods of `CustomOnchainWalletCallbacks` or `BarkLogger`. Native workers can call them off the UI thread; synchronize mutable state. Native ownership retains callbacks until their owner/logger registration is released. |
| Notifications | One pending receive per holder. Explicit cancellation or host-task cancellation releases that wait; reuse is supported. Concurrent waits return an error. |
| Recovery outcome | `open` mirrors upstream best-effort recovery. Inspect `recoveryStatus()` and the report's `isComplete` before declaring seed recovery successful. An `inProgress` recovery resumes on every sync; `pendingRecovery()` returns its report until it is done. |
| Cancellation | Cancelling a foreign await does not roll back a submitted wallet operation. Tokio work already submitted may finish; sync/reconcile the wallet before retrying a payment. |
| Daemon | Stop with `stopDaemonWait()` before replacing a wallet. Dropping the last native wallet also stops its daemon. |
| Mailbox processor | Opt-in for `runDaemon: false` wallets. `stopMailboxProcessor()` waits until it has stopped; closing or dropping the wallet also stops it. It stays off while the daemon runs. |

All128 original callable exports, 40 records, 14 enums and both callback traits
are tracked in `api-baseline.json` and checked against strict host generation.
v0.3.0 brings the checked inventory to 150 exports, 50 records and 15 enums.
Generated files are never patched; the Swift concurrency adapter is handwritten
in `sdk/swift-support`. There is no UniFFI runtime, JNA or browser product.

SQLite uses `db.sqlite`, with compatibility for the older `bark.sqlite` filename. Open an existing wallet with
its original seed/network/datadir; do not silently create a replacement seed.
The apps keep seeds in device-only Keychain or Keystore-encrypted private
storage. A recovered seed can recover funds into a new database while historic
movement metadata may be absent. The example recovery path scans onchain from
height0. See each `WalletModel` for the actual open/shutdown/recovery sequence.

## Platform and verification scope

| Product | Minimum | Packaged architectures | Runtime evidence |
| --- | --- | --- | --- |
| iOS | 16 | device arm64; simulator arm64/x86_64 | iOS27 ARM64 simulator |
| macOS | 13 | arm64/x86_64 | macOS ARM64 Swift contracts |
| Android | API 24 | arm64-v8a/armeabi-v7a/x86_64 | API 35 ARM64 locally and x86_64 in CI |
| Kotlin/JVM | Java17 | build-host native JAR | macOS ARM64 and Linux x86_64 contracts |

Main/tag CI builds the full packaged matrix above for release preparation.
PR CI sets `BARK_PR_BUILD=1`: `scripts/build-sdk.sh` selects `boltffi.pr.toml`,
building Android arm64-v8a/x86_64 and ARM64 iOS device, simulator and macOS slices.
Package checks and example Android ABI filters follow the same PR selection.
Release staging always requires the full Apple matrix. The local RegTest overlay
remains ARM64-only. CI runs formatting, Clippy and tests; cargo audit is omitted.

Minimum OS versions and the other packaged ABIs are compile targets; this does
not claim physical-device or every-OS runtime testing. The example apps are
RegTest tools with debug-only local HTTP networking and test command bridges.
They are not store-distributed wallet products.

Live acceptance covers boarding, two-way Ark transfers, BOLT11 send/receive,
notifications, refresh, offboarding, unilateral exits/claims, restart and funded
seed recovery. LNURL/LNAddress and BOLT12 exports remain available and retain
upstream validation, but no external provider acceptance fixture was run.
See [v0.3.0 validation](validation/2026-10-19-v030.md) for full-balance/opening contracts and release hashes,
`validation/2026-10-19-noah.md` for previous Noah parity results and CI links,
and `validation/2026-10-19-master.md` for the previous master release;
`validation/2026-10-18.md` retains prior release 0.7.1 evidence.

## Developing and preparing a release

The root SwiftPM package and `sdk/swift` describe the last published release.
Development source changes build fresh SDKs in `dist/`; normal PR/main CI checks
the integrity of the committed release files without requiring them to match
the newer Rust source. Tag CI additionally checks source/version provenance.

For a new release, bump `[package].version` in Cargo.toml first; Gradle reads that
version for SDK publications and the Android example. Build the full optimized
Apple SDK, then run `python3 scripts/swift-artifact.py --stage-release` and
`python3 scripts/swift-artifact.py --check-source`. Staging checks local/remote
tags and refuses an already-published version before writing anything. The ZIP
uses fixed timestamps/permissions, so unchanged input bytes produce the same
archive despite file mtime changes. Publish the new archive at its versioned URL
and run the clean Git consumer. Never replace a published version's binary.

Both example restore paths scan onchain from height 0. Each automated restore
uses a new database and checks a completed recovery report. Re-entering the
same phrase is allowed; a different phrase cannot replace an existing seed.
Seeds stay persisted before wallet opening so a failed open can retry safely.
iOS wallet directories and Android wallet files/encrypted seed preferences are
excluded from backup/device transfer because their seed protection is bound to
the original device. See [Android's backup behavior](https://developer.android.com/about/versions/12/behavior-changes-12#backup-restore).

## Current-master changes

Upstream master adds `CustomOnchainWalletCallbacks.signPsbt`: sign/finalize the
PSBT without storing it. `finishPsbt` still signs and stores; implement both.
Unsigned transaction inputs/outputs are validated across either callback.
`ExitState`/`ExitStateKind` add VtxoSwept, preserving its spent outpoints. The
emergency fee estimate removes the obsolete `fundable` field and accepts an
optional finite non-negative fee margin; upstream defaults to1.2. Heights remain
unsigned32-bit at the FFI; relative block deltas above65535 return a typed error.

RegTest uses the digest-pinned Bark CLI and captaind images from
`nightly-2026-12-18` (`38860ed8`). Their server code matches the 0.9.3
release. The watchmand binary comes from the checksum-pinned
`server-0.9.3` release. Docker needs amd64 emulation on ARM hosts.

Android consumers should restrict `defaultConfig.ndk.abiFilters` to
`arm64-v8a`, `armeabi-v7a`, and `x86_64`, as the example does. This prevents a
transitive dependency's x86 library from advertising an ABI without Bark JNI.

## Noah native migration (Nitro Ark v0.0.144)

Amounts are unsigned 64-bit satoshis. Fee rates use these explicit units:

| API | Unit |
| --- | --- |
| `Config.fallbackFeeRate` | sat/kwu; Nitro sat/kvB `10000` becomes `2500` |
| `OnchainWallet.feeRates()` (`fast`, `regular`, `slow`) | sat/kwu |
| Onchain `send`, `drain`, custom-wallet transaction callbacks | sat/vB |
| Emergency-exit estimates and `progressExits` | sat/vB |

To open an **existing** Noah wallet, use its original mnemonic, network and
folder with `OnchainWallet.openExisting(network:mnemonic:config:datadir:)` in
Swift, or `OnchainWallet.openExisting(network, mnemonic, config, datadir)` in
Kotlin. Then call `Wallet.openWithOnchain` with `createIfNotExists = false`.
Both existing-wallet paths validate `bark_properties`, network and Bark's seed
fingerprint before opening a migrating SQLite connection or creating BDK tables.
Missing, empty, foreign, wrong-network and wrong-mnemonic databases fail without
changing database bytes, tables or directory entries. Schema 42 remains supported;
normal migration/BDK loading happens after identity validation. `Wallet.open`
without an onchain handle applies the same preflight when creation is disabled.

`OnchainWallet.default` remains the creation-capable factory. Use it when creating
or recovering into a new directory; calling it before the existing-wallet opener
would already allow writes. `createIfNotExists = true` retains its creation
behavior. Older `bark.sqlite` files retain compatibility filename selection.
Noah's application-level read-only check can remain as defence in depth.
The SDK never recovers a hot rollback journal or creates a missing WAL index
during preflight: files requiring that recovery fail before any writes. Existing
WAL/index pairs, including zero-length WALs, are read with SQLite's read-only connection; closed WAL databases use
an immutable connection to avoid creating sidecars. Serialize inspection and
open calls against external writers, including the last writer closing, and
against file replacement. If the last writer closes between the file checks
and the read, SQLite can recreate the WAL sidecars.

## Wallet balance in v0.3.0

`Wallet.balance()` exposes all nine non-overlapping Bark buckets, in satoshis.
Show `spendableSats` as available to pay and `totalSats` as the offchain wallet's
full balance. `pendingSats` and `totalSats` come directly from Bark's `pending()`
and `total()` methods. `totalSats = spendableSats + needsRefreshSats + pendingSats`.
Do not construct the total using the six fields exposed before v0.3.0.

| Field | Meaning |
| --- | --- |
| `spendableSats` | VTXOs available to spend now. |
| `needsRefreshSats` | Unlocked VTXOs that have expired or reached the server's exit-depth limit. Kept out of spendable until refreshed; still part of total. Bark may offboard or exit them. This differs from the proactive maintenance refresh-expiry threshold. |
| `pendingLightningSendSats` | Locked outgoing Lightning inputs until settlement or failure. |
| `claimableLightningReceiveSats` | Incoming HTLC VTXOs whose preimage has been revealed but whose payment has not yet been swapped into spendable VTXOs. Included in pending. Still-cancellable incoming payments are not counted. |
| `pendingInRoundSats` | Inputs locked by an active round. A participation waiting without a lock remains spendable. |
| `pendingExitSats` | Exits committed onchain but not yet claimed into the onchain wallet. Cancellable exits are not counted here. |
| `pendingBoardSats` | Broadcast board VTXOs awaiting enough confirmations for registration. Unbroadcast boards are not counted. |
| `pendingArkoorSendSats` | Whole inputs locked in an outgoing Ark send, including change until finalization. |
| `pendingOffboardSats` | Whole inputs locked before offboard broadcast, including change. After broadcast, those funds belong to the onchain wallet. |

`pendingSats` includes all seven operation buckets; it excludes spendable and
needs-refresh funds. Each VTXO is counted once. When the daemon is disabled,
sync before querying balances. All prior field names remain available; regenerate
consumers against the v0.3.0 SDK because the native record layout has changed.

Wallet `peekPublicKey`, `deriveStoreNextKeypair` and `signMessage` use Bark's
`m/350'/0'/index` keychain. Peeking/signing an unstored index fails. Deriving the
next key persists it and returns only its compressed public key and index.
Top-level `derivePublicKeyFromMnemonic` and `signMessageWithMnemonic` work offline
and use Nitro's separate `m/350/index` path with an empty BIP39 passphrase. These
keys deliberately differ from wallet keys. For either path, `u32` indices with
bit 31 set become hardened children: `2147483648` means `0'`, `4294967295` means
`2147483647'`. The purpose `350` in the offline path is never hardened.
Signatures are deterministic ECDSA over Bitcoin's `signed_msg_hash(message)`,
encoded as lowercase DER hex. `verifyMessage` returns false for mismatched valid
signatures, and throws for malformed DER/public-key hex. No API exports private
keys. The same public keys/signatures result on all supported networks.

`createSnapshot(destinationPath)` exports plaintext SQLite suitable as the
`db.sqlite` member of a Noah v2 backup. It serializes creation process-wide,
uses SQLite Online Backup (128 pages/step, 10ms pause, 30s continuous-busy limit),
checks integrity/foreign keys, fsyncs and atomically publishes without overwrite.
The SHA256 is lowercase hex over the plaintext database; `mailboxPubkey` is the
server mailbox key. Encrypt/package the resulting file in the app's backup flow.
Top-level `validateWalletSnapshot(path, expected)` works without an open wallet,
rejects live DB aliases, reads the input into a private temporary copy beside it,
checks schema/integrity/FKs, migrates that copy and loads typed Bark/BDK state.
It supports Nitro's schema 42. The input directory must be writable for temporary
validation files. The input bytes remain unchanged; expected identity is optional
and explicit. The API validates an extracted database, not a `.noahbackup` ZIP.
The input must be self-contained: nonempty `-wal` or `-journal` sidecars are
rejected rather than silently omitted or recovered by mutating the input.
Export with `createSnapshot` before packaging a live database. The 30s timeout
counts continuous busy/locked time, not total elapsed backup time.

`wallet.stateChanges()` returns an independent `StateChangeSubscription`. Receive
with `nextChange()` in a loop; reasons match Nitro: `initial`, `databaseChanged`,
`resyncRequired`, with monotonic sequence numbers. It polls `PRAGMA data_version`
on an independent read-only connection every 750ms, so commits can coalesce and
rollbacks do not emit changes. Temporary SQLite busy/locked polls retry on the
next tick. Treat `resyncRequired` as a request for a full
state refresh and resubscribe. Only one pending wait per holder is allowed;
`cancelNextChangeWait()` returns nil/null for that wait and permits reuse. Host
task cancellation also releases the wait. `stop()` permanently stops observation,
unblocks receivers and sets `isActive()` false. Events already queued still drain
before nil/null, matching Nitro; close Kotlin holders on teardown.
Use these notifications to schedule backups after any committed state change.

Noah P1 API changes:

- Movement `sentToAddresses` / `receivedOnAddresses` now contain
  `MovementDestination { paymentMethod: { methodType, value }, amountSats }`.
  Sum `amountSats` directly; payment methods are no longer JSON strings.
  `updateHistoryMetadata(movementId, patchJson)` accepts a JSON object up to
  16KiB in UTF-8 and delegates merging to Bark.
- `OnchainWallet.isMine(address)` checks ownership. `drain(address, feeRateSatPerVb?)`
  drains through BDK and returns the txid. Omit the sat/vB rate to use
  the regular estimate. Both this path and `feeRates()` fetch fresh estimates
  when the cache expires. If the backend has no estimate, they use
  `fallbackFeeRate` or Bark's network default. Drain validates the
  configured address network.
  `isMine` accepts any valid address network and queries its script, as in Nitro. Custom
  callback backends support ownership via scriptPubkey but have no configured
  network and do not implement `drain`.
- `decodeVtxo(hexOrBase64)` is pure. All VTXOs expose `serverPubkey`, `exitDelta`
  (blocks), `anchorPoint` and `point` (structured txid/vout). Pure decoding sets
  state to `Unknown` and registered to false because these local DB facts are
  not encoded. `dangerousDropVtxo(id)` deliberately invokes Bark's destructive
  recovery operation; use it only when forgetting that VTXO is intended.
- `syncPendingRounds()` advances pending rounds and reports `PendingRoundStatus`
  sorted by round ID, including the `RoundOutcome`, funding txid, error,
  `isFinal` and `isSuccess`. On this Bark revision `unsignedFundingTxids` is
  empty: the upstream status enum does not carry unsigned funding transactions.
  Capture terminal results before they disappear from pending-round listings.
- `boardAmount` / `boardAll` return `PendingBoard.vtxoIds`, containing every
  created VTXO ID. The singular `vtxoId` field is removed.
- `getExitStatus(..., includeTransactions: true)` now returns transaction
  packages, with parent/child txids and raw hex, child origin, and the tracked
  `ExitTxStatus` while the current state is `Processing`. Outside Processing,
  package status is absent; use the enclosing exit state. Omit transactions for
  a lightweight status; its transaction list is empty.
- `mailboxAuthorization(authorizationExpiry: Int64/Long)` is a handwritten host
  overload for an **absolute Unix timestamp in seconds**. It calls generated
  `mailboxAuthorizationAt`, returning `{ mailboxId, expiry, encoded }` with the
  actual absolute expiry and hex-encoded authorization. The existing
  `mailboxAuthorization(expirySecs: UInt32/UInt)` keeps its relative-seconds
  contract and returns encoded hex. Kotlin consumers import the overload from
  `io.github.niteshbalusu11.bark` (the wildcard import includes it).
- `ArkInfo.mailboxPubkey` is the server mailbox public key.
  `parseArkAddress(address)` returns user pubkey, Ark ID and test-network flag
  without network access. In-progress Lightning sends/receives expose HTLC IDs
  and movement ID when Bark has created them, alongside invoice and amount.
  Settled receives retain invoice/amount but their upstream fact table does not
  retain HTLC IDs/movement ID; consult history for those. A settled send's
  upstream fact contains only payment hash and preimage, as before.

P2 trusted/untrusted pending balances and BOLT11 payment-secret exposure remain
subject to a product decision.


## Prepared onchain sends (v0.4.0)

Call `OnchainWallet.prepareSend(address, amount, feeRateSatPerVb, confirmedOnly)`
with `OnchainSendAmount.Amount(amountSats)` or `DrainAll` (use the generated
Swift/Kotlin case spelling). Show the returned `amountSats`, `feeSats`, `vsize`
and `inputs` for review. The fee comes from the signed transaction's actual
selected inputs. Preparation does not persist or broadcast a transaction.

`broadcastPrepared(id)` records and submits those exact signed bytes, returning
`BroadcastResult { txid, broadcast }`. `accepted` means the chain source accepted
submission; `failed(reason)` means submission returned an error and the stored
transaction remains eligible for sync retry. A failed RPC may have reached the
node before its response was lost. `notAttempted(reason)` means persistence
failed before submission; no transaction was inserted into the live graph.
Retry uses the same bytes and checks for competing spends/reservations again.

`discardPrepared(id)` releases an unbroadcast preparation. After a broadcast
attempt it only forgets the handle; it cannot cancel the stored spend or its
future sync retries. IDs/reservations are process-local and survive while any
SDK handle or attached daemon retains the shared onchain wallet; prepare again
after restart. Cancelled preparation waits discard an unclaimed result.
Broadcast waits retain the existing submitted-payment cancellation semantics.
Callback-backed onchain wallets return `unsupportedOperation` for this API.

Reservations exclude inputs from legacy sends, drains, boarding and exit CPFP.
Whole boarding calls serialize with preparation; pending board checkpoints from
all attached Ark databases exclude their funding inputs. Opening another SDK
handle for the same canonical SQLite path shares reservations and validates
network/mnemonic identity. Confirmed-only selection also applies to drains.

`BarkError.code` exposes typed invalid-address/amount/fee-rate, dust,
insufficient-funds, unavailable-input and unknown-preparation failures. The
message retains the complete cause. Unclassified upstream errors use `other`;
existing message-only constructors default to that code.

`Wallet.pendingLightningSends()` already supplies each checkpoint's
`paymentHash`, `amountSats`, `feeSats`, invoice and HTLC details. Before resuming
with `checkLightningPayment`, match by payment hash and compare `amountSats`
(and the fee presented) with the reviewed payment. A matching hash alone does
not establish that an amountless invoice checkpoint has the reviewed amount.

## Prepared boarding and stored exits (v0.5.0)

Call `Wallet.prepareBoard(amount, feeRateSatPerVb, confirmedOnly)` with the same
`OnchainSendAmount` used by prepared sends. An explicit amount is the **gross
funding output**, so the Ark balance receives `netSats = grossSats - arkFeeSats`;
`onchainFeeSats` is paid in addition for a fixed amount, or deducted from the
eligible onchain balance for `DrainAll`. The fee and `vsize` come from the signed
funding transaction, including every selected input. No key, movement, checkpoint
or transaction is stored during preparation. If the server advertises new
board terms, call `reconnectServer()` and prepare again. The funding script
needs an ephemeral key from a short-lived server session. A preview can
therefore use a session even if coin selection fails. The server signs at
submission, when the SDK returns the resulting VTXO IDs.

`submitPreparedBoard(id)` validates the inputs and board parameters, then
submits the exact PSBT through Bark's durable board action. Its `BoardResult`
contains the txid, VTXO IDs and a broadcast outcome.

- `accepted` means the chain source saw the funding transaction in the
  mempool or a block.
- `failed(reason)` means funding was still absent when checked or the local
  funding cache write failed. You can see this outcome without a backend
  rejection if another sync is handling the same board and Bark skips the
  attempt. Check `transactionStatus(txid)` before retrying.
- `notAttempted(reason)` means setup failed before Bark's initial broadcast.
- For `uncertain(reason)`, sync and inspect pending boards and history.

Retrying a submitted ID never creates a second movement. The SDK checks
inputs first. A competing spend or missing parent can cause
`preparedInputsUnavailable` before the deadline check. If funding is absent,
the SDK returns `preparedBoardChanged` once the tip plus `vtxoExitMargin`
reaches expiry or the board is no longer pending. Otherwise, a retry for
missing funding runs Bark's pending board sync, which can advance other boards.
A rollback cannot revive a failed board. Sync to let Bark finish the failed
board, then discard its ID to release any remaining unspent inputs.

Sync or retry the same ID to record published funding, even after the
deadline. Until then, discard reports `persistence`. Reopening the same
Ark directory with a retained onchain wallet recognizes the original
proposal's reservation and still rejects unrelated input locks.

BDK `boardPsbt` submissions that overlap a pending board are also refused with
`preparedInputsUnavailable`. Resume accepted boards with sync (or retry their
prepared ID while it is alive); discard cannot replace a durable board. The
external-PSBT replacement workflow requires a separate reservation-aware API.
`discardPreparedBoard(id)` releases unsubmitted or failed reservations.
For recorded funding it forgets the ID and leaves Bark's durable board intact.
Other handles for the same onchain database share reservations.
Preparation requires a BDK onchain wallet. Callback wallets return
`unsupportedOperation`. A wallet created offline must sync once to pin both
server identity keys before preparation. Otherwise preparation returns
`unsupportedOperation` without writing those keys.

Preparation can also return `belowMinimumBoardAmount` or `tooManyInputs`.
If inputs or parameters change before submission, discard the proposal
and prepare again. Prepared IDs expire on process restart. Use
`pendingBoards()` and history to find previously submitted boards.

`Wallet.transactionStatus(txid)` and BDK `OnchainWallet.transactionStatus(txid)`
query the configured chain source without wallet sync. They return `notFound`,
`inMempool`, or `confirmed(height)`; malformed IDs and network failures remain
errors. `notFound` means this chain source does not currently know the txid.

`Wallet.listAllExits(includeHistory, includeTransactions)` reads Bark's persisted
live **and terminal** exits, including canceled/claimed rows after reopen. Each
`ExitTransactionStatus` includes the exact `amountSats`, typed state, optional
history and optional transaction packages. `getExitVtxos()` remains the active
in-memory listing. Destructively dropping a VTXO can also remove data needed by
the persisted exit queries; preserve wallet data when using history.

Prepared offboards / Ark `sendOnchain` and atomic durable operation keys are
**not included**. Their upstream requirements and the unsafe wrapper alternatives
are recorded in [the feasibility plan](plans/23-noah-prepared-boarding.md).

## Bark 0.8.0, payment requests and Lightning send options (v0.6.0)

Existing wallet databases open unchanged: Bark 0.8.0 adds no SQLite migration.
Bark changes between bfbe6b7 and 0.8.0 are listed in
[the plan](plans/24-bark-0.8.0-payments.md).

Breaking changes:

- `payLightningInvoice`, `payLightningOffer`, `payLightningAddress` and
  `payLnurl` take `options: LightningSendOptions? = nil` instead of `wait`.
  `LightningSendOptions(wait: true)` replaces `wait: true`. `retryForSecs` sets
  how long the server keeps trying to pay. The server caps it at its maximum
  (5 minutes by default); `0` makes a single attempt; `nil` uses the server's
  own retry time.
- `sendArkoorPayment` returns the `Movement` id of the payment.
- `sendOnchain` returns `OffboardResult` instead of a txid string.
  `OffboardResult` (also returned by `offboardAll` and `offboardVtxos`) adds
  `movementId`. Use these ids to attach notes to the right history entry with
  `updateHistoryMetadata` instead of matching amounts and times.

New:

- `parsePaymentRequest(input)` accepts BIP 321 and `lightning:` URIs, BOLT11
  invoices, BOLT12 offers, Lightning Addresses, LNURL-pay links, Ark addresses,
  bitcoin addresses and hex output scripts. It returns the URI amount, label and
  message plus one `PaymentOption` per destination. An option's typed `errors`
  (`networkMismatch`, `invalidArkAddress(ArkAddressError)`,
  `amountMismatch(expectedSats, gotSats)`, `invalidAmount`, `unsupported`)
  explain why it cannot be used; `requiresAmount` and `supportsComment` tell the
  UI what to ask for. `defaultOption` is Bark's pick: the first error-free Ark,
  then Lightning, then onchain option. Input that is no payment request or has
  no supported destination fails with `BarkErrorCode.invalidPaymentRequest`.
  Since 0.11.0 a BOLT12 offer priced in a fiat currency parses with
  `amountSats` nil (Swift) or null (Kotlin); earlier versions rejected it.
- `sendPayment(method, amountSats, comment, options)` pays one option and
  returns `PaymentResult.onchain(txid, movementId)`, `.lightning(status)` or
  `.ark(movementId)`. Output scripts and custom methods are rejected, as in Bark.
  Pass `amountSats` only when the option's `requiresAmount` is set, and prefer
  the request's own `amountSats`: Bark accepts up to twice an invoice's amount
  when one is passed for an invoice that already has an amount.
- `estimatePaymentFee(method, amountSats)` and `estimatePaymentFees(request,
  amountSats)` (cheapest first) use Bark's per-method estimators. The plural
  call fails when any option cannot be estimated, as in Bark; estimate options
  one by one to skip those.
- `bip321Uri(options)` builds a receive URI with a new Ark address, an address
  from the attached onchain wallet and, when `amountSats` is set, a BOLT11
  invoice. Options that leave no destination are rejected. Each generated destination is returned next to the URI. The invoice
  is an ordinary pending Lightning receive; cancel it with
  `cancelLightningReceive` if the request is abandoned. Without an onchain
  wallet the onchain destination is omitted. On non-mainnet networks Bark puts
  the onchain address in a `tb` parameter, per BIP 321.
- `debugInfo()` returns the network, mailbox id and VTXO xpub for support
  requests. The xpub reveals every VTXO public key of the wallet; share it only
  with support.

Lightning and Lightning Address sends through `sendPayment` behave like the
corresponding `pay*` methods. Bark logs, but does not return, the server's
Lightning failure reason.

Known Bark behavior, unchanged in this release: an interactive refresh that
starts in the last moments of a round's submit window joins that round. When
the server closes the round empty, the call fails with `round N failed by
server`. Nothing is spent; retry the refresh. Apps that open a wallet and
refresh immediately hit this more often.

## Noah exit, board and preparation fixes (v0.7.0)

Bark stays at lib-0.8.0; databases open unchanged. Full notes, with a
migration step per change, are in [the changelog](../CHANGELOG.md); the plan is
[here](plans/26-noah-ffi-fixes.md).

Breaking changes:

- Exit calls classify Bark's `ExitError`: 13 new `BarkErrorCode.exit*` cases
  split never-exitable VTXOs (`exitNonStandardVtxo`, `exitDustLimit`,
  `exitVtxoAlreadySpent`, `exitVtxoAlreadyExited`, `exitVtxoSwept`,
  `exitUnknownVtxo`, `exitCyclicTransactions`, `exitMissingAnchorOutput`) from
  chain-source failures worth retrying (`exitTransactionRetrievalFailure`,
  `exitTipRetrievalFailure`, `exitBlockRetrievalFailure`,
  `exitAncestorRetrievalFailure`) and `exitInsufficientConfirmedFunds`.
  `BarkError` adds optional `vtxoId`, `neededSats` and `availableSats`.
  `ExitProgressStatus.error` is now `BarkError?` instead of `String?`.
- `EmergencyExitFeeEstimate.excludedVtxos: [ExcludedExitVtxo]` lists VTXOs a
  whole-wallet estimate skipped because Bark would not exit them.
- `BroadcastOutcome.uncertain(reason:)`: a board submit failed after Bark may
  have recorded it. Do not resubmit; sync and inspect `pendingBoards()` and
  history first.

New and changed behaviour:

- `prepareBoard(..., excludedOutpoints: [OutPoint]? = nil)` never spends the
  given coins; malformed or foreign outpoints are ignored.
- Confirmed-only board and send preparations re-check that their parents are
  still confirmed on first submit, and throw `preparedInputsUnavailable` after a
  reorg (or an error when the chain source is unreachable).

## Bark 0.9.0 (v0.12.0)

Breaking. Externally funded boards keep Bark's `BoardFundingAddress` instead of
a key index and expiry height:

```swift
let funding = try await wallet.boardFundingAddress()   // keep the full record
// Another wallet builds the PSBT without broadcasting it.
let board = try await wallet.boardPsbt(psbtBase64: psbt, funding: funding)
```

```kotlin
val funding = wallet.boardFundingAddress()
val board = wallet.boardPsbt(psbt, funding)
```

Only for a legacy board created before the 0.9.3 migration, reconstruct the record as
`BoardFundingAddress(address, userPubkey: peekPublicKey(keypairIndex), expiryHeight)`.
`boardPsbt` refuses one with `vtxoExitMargin` plus the server's required board
confirmations or fewer blocks left, so board outstanding funding addresses
near expiry before upgrading. Boards now default to `Config.boardLifetime` blocks
(432 on mainnet). `ExitTxStatus.confirmed` only carries `block`.
`RecoveryStatus` adds `inProgress(report)` and `RecoveryReport` adds
`abandoned`. Callback onchain wallets read the exact `CpfpParams.effectiveFeeRateSatPerKwu`
(was the rounded-up `effectiveFeeRateSatPerVb`), and `replacedFeeSats`,
`replacedFeeRateSatPerKwu`, `incrementalRelayFeeSatPerKwu` and
`parentInMempool` for `Rbf`. Update apps before servers move to 0.9.0. See
[CHANGELOG.md](../CHANGELOG.md#0120).

## Presigned emergency exits and invoice expiry (v0.11.0)

`presignEmergencyExit` signs the CPFP children of an emergency exit up front,
so the exit can be broadcast later without this wallet, for example from cold
storage or by someone else. Run the plan wave by wave and wait for each wave
to confirm:

```swift
let plan = try await wallet.presignEmergencyExit(vtxoIds: ids, feeRateSatPerVb: nil)
for wave in plan.waves {
    // Submit each package as [exit.txHex, child.txHex] (bitcoind submitpackage),
    // then wait until the wave and wave.inMempool confirm.
}
```

```kotlin
val plan = wallet.presignEmergencyExit(ids, null)
for (wave in plan.waves) {
    // Submit each package as [exit.txHex, child.txHex], then wait for confirmation.
}
```

`remainingExitTransactions(vtxoIds)` lists the same transactions without
signing anything. `bolt11InvoiceWith(amountSats, Bolt11InvoiceOptions(expirySecs: 600))`
sets an invoice expiry up to the server's limit. See
[CHANGELOG.md](../CHANGELOG.md#0110) for details.

## Checking VTXOs after a restore (v0.10.0)

A restored backup can list VTXOs as spendable that were spent after it was
taken, and `sync()` doesn't ask the server about those. After restoring, call
`trustAndAdoptServerVtxoStatus` once for each spendable VTXO. A VTXO the server
reports spent is then marked spent; nothing else changes the wallet. It returns
nil (Swift) or null (Kotlin) for a locked VTXO, which isn't checked.

```swift
for vtxo in try await wallet.spendableVtxos() {
    // .spent: now spent here. .spendable, .inFlight(state:) or nil (locked): unchanged.
    let status = try await wallet.trustAndAdoptServerVtxoStatus(vtxoId: vtxo.id)
}
```

```kotlin
for (vtxo in wallet.spendableVtxos()) {
    // Spent: now spent here. Spendable, InFlight(state) or null (locked): unchanged.
    val status = wallet.trustAndAdoptServerVtxoStatus(vtxo.id)
}
```

It trusts the server, and the spend adds no history entry. See
[CHANGELOG.md](../CHANGELOG.md#0100) for details.

## Next unused addresses (v0.9.0)

`OnchainWallet.nextUnusedAddress()` and `Wallet.nextUnusedAddress()` return the
same receive address until the wallet has seen a payment to it. Use them for a
Receive screen instead of `newAddress()`, which still derives a new address on
every call. Onchain, every revealed address joins every later sync.

```swift
let onchainAddress = try await onchain.nextUnusedAddress()
let ark = try await wallet.nextUnusedAddress()   // ark.address, ark.index
```

```kotlin
val onchainAddress = onchain.nextUnusedAddress()
val ark = wallet.nextUnusedAddress()
```

"Used" is as of the last `sync()` (onchain) and mailbox sync (Ark). The onchain
wallet sends change to its lowest unused address, so a send can use up the shown
address. The Ark key can be one Lightning, boarding or change also used. See
[CHANGELOG.md](../CHANGELOG.md#090) for details.

## Live mailbox processor (v0.8.0)

Without the daemon, incoming arkoor payments used to reach the wallet, and its
`notifications()` stream, only on the next `sync()`. `startMailboxProcessor()`
keeps a mailbox subscription open on the SDK runtime so they arrive as soon as
the server delivers them. For each new message it runs Bark's `sync_mailbox`,
the mailbox step of `sync()`, and it never joins a round. See the
[changelog](../CHANGELOG.md) for what it processes and how it reconnects.

Swift:

```swift
let wallet = try await Wallet.open(network: .bitcoin, mnemonicOrSeed: seed, config: config,
                                   args: WalletOpenArgs(runDaemon: false, datadir: path))
try await wallet.startMailboxProcessor()   // foreground; a second call does nothing
// ... wallet.notifications() delivers the bark.arkoor receive movement
try await wallet.stopMailboxProcessor()    // background; returns once stopped
```

Kotlin:

```kotlin
val wallet = Wallet.open(Network.BITCOIN, seed, config, WalletOpenArgs(runDaemon = false, datadir = path))
wallet.startMailboxProcessor()   // foreground; a second call does nothing
// ... wallet.notifications() delivers the bark.arkoor receive movement
wallet.stopMailboxProcessor()    // background; returns once stopped
wallet.close()                   // also stops it, without waiting
```

`stopMailboxProcessor()` interrupts connecting and waiting at once and lets a
mailbox sync in progress finish, so it returns about as fast as a `sync()`
would reach the server. The processor does not replace `sync()`.
