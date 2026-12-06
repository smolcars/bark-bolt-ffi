# RoundState input VTXO IDs (v0.13.0) — 2026-12-06

Task 35. Exposes `input_vtxo_ids: Vec<String>` (`inputVtxoIds` in Swift and
Kotlin) on `types::RoundState`, populated from `rs.state().participation().inputs`
so downstream wallets can identify VTXOs queued in every pending round—including
`DelegatedPending` rounds whose inputs remain `Spendable` in Bark 0.9.0 and are
omitted from `pending_round_input_vtxos()`.

- Rust checks: `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  and `cargo test --locked` (106 unit tests, including multi-input
  `DelegatedPending` and empty-input `Pending` `RoundState` conversions).
- Tooling and API parity: `python3 scripts/swift-artifact.py`,
  `python3 -m unittest discover -s tests/python -v` (13/13),
  `shellcheck scripts/ark-dev.sh tests/shell/ark-dev.sh`,
  `bash tests/shell/ark-dev.sh`, and `python3 scripts/check-api.py`
  (170 exports, 71 records, 25 enums, 2 callbacks; `RoundState.inputVtxoIds`
  enforced in both Swift and Kotlin).
- Local host tests: `swift test --package-path tests/swift` (11 passed, 7 live
  RegTest skipped, 0 failed) and `./gradlew --no-daemon :sdk:jvm:compileTestKotlin`.

## Review

`review-loop` Round 1 with GPT-6.2 Sol (`reasoningEffort: high`) and Gemini 4
Neon (`thought_level: high`). Both approved `5e96f6d` and `17c4fb1` with no P1
or P2 findings (`S-1` optional nit declined; `S-2` recorded in
`docs/production-migration-todo.md`).

## Hosted CI and release staging

[PR #15](https://github.com/smolcars/bark-bolt-ffi/pull/15) passed all jobs in
[run 47667905881](https://github.com/smolcars/bark-bolt-ffi/actions/runs/47667905881)
and merged as `e27d2e2e`. The Apple, Rust, Android build and Android runtime
jobs also passed on that exact merge commit in
[main CI run 47671751233](https://github.com/smolcars/bark-bolt-ffi/actions/runs/47671751233).
Main CI verified Swift contracts, iOS app tests, Android emulator tests, and
live RegTest Rust (`live_delegated_refresh_round_state_exposes_input_vtxo_ids`)
and Kotlin JVM contracts.

The release reuses the verified Apple and Android job outputs. Actions archive
SHA-256 checks passed for artifacts `15997622722` (`be4301d567503d5961ec2eb50c0806da571dc98489df7970e147e20e5c024978`)
and `15998595650` (`8dd202257b746cb77d09cdae92244b19f3b4a7b79dc4d8b2c76d767088d9d2e9`).
All five Apple slices (`aarch64-apple-ios`, `aarch64-apple-ios-sim`,
`x86_64-apple-ios`, `aarch64-apple-darwin`, `x86_64-apple-darwin`) and
deployment targets (`<= 16.0` iOS, `<= 13.0` macOS) verified, and
`scripts/swift-artifact.py --check-source` passed. SwiftPM computed the
XCFramework checksum
`af02a870258ec20ab69c411b22a83b7c4d8aafa9e0eb7af435b6c5c109f3851d`. The AAR
contains all three Android ABIs (`arm64-v8a`, `armeabi-v7a`, `x86_64`) with
16 KiB (`0x4000`) ELF `PT_LOAD` alignment. Both POMs match `0.13.0` coordinates
and the JVM JAR contains `linux-x86_64/libbark_bolt_ffi_jni.so` and
`RoundState.getInputVtxoIds()`.

## Published release

[v0.13.0](https://github.com/smolcars/bark-bolt-ffi/releases/tag/v0.13.0) tags
`7d94a64501662f74140ddfc58621c38ef8127ccb`. All nine public assets were
downloaded without credentials (`curl -fsSL`). `SHA256SUMS` matched the upload
byte-for-byte and all eight listed files verified.

A clean SwiftPM consumer pinned to `exact: "0.13.0"` resolved the release
commit, downloaded `BarkBoltFFI.xcframework.zip`, verified its checksum, and
built and ran against `BarkBoltFFI` (`generateMnemonic`, `validateMnemonic`,
and `RoundState.inputVtxoIds`).
