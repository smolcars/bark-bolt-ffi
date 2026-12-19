# Task 37 — Parallel Blacksmith CI builds (10x speedup at lower cost)

## Engineering plan

### Baseline measurements

Recent hosted CI runs on `smolcars/bark-bolt-ffi`:

- Main push `50405064015` (Dec 18): **28.0 min** wall time (~$2.25/run):
  - `apple` (`blacksmith-6vcpu-macos-15`): 27.4 min ($2.19) — throttled by global
    `CARGO_BUILD_JOBS: 2`, 0% cache hit due to 7-day Blacksmith cache eviction +
    `save-if: main`, 5 targets compiled sequentially (23.8 min).
  - `android-build` (`linux-blixt-europe` VPS): 17.1 min (5.6m Android ABIs, 4.0m
    Linux desktop Rust linking unused `cdylib` with GNU `ld.bfd`, 4.0m Gradle
    `--no-daemon`, 2.5m single-threaded Python gzip).
  - `android` (`blacksmith-4vcpu-ubuntu-2404`): 8.1 min ($0.06) — 2.3m artifact
    download, 41s Docker RegTest startup, 103s serial Rust tests, 152s serial
    emulator + two JVM passes + redundant `setup-everything`, 21s `down --volumes`.
- PR `50401435620` (Dec 18, warm VPS): **23.4 min** (~$1.41/run); PR `50379441565`
  (cold VPS): **41.6 min** (~$1.53/run).

Local Apple M4 measurements of `bark-bolt-ffi`:
- Cold release build (1 target, `JOBS=6`): 134.4s (vs ~285s at `JOBS=2`).
- Warm leaf rebuild: 64.4s (`JOBS=2`, default) → 33.7s (`JOBS=6`, `staticlib` only)
  → 32.6s (`JOBS=10`, `staticlib` only).

### Affected paths

- `Cargo.toml`: remove unused `"cdylib"` from `[lib] crate-type` (`["lib", "staticlib"]`).
  BoltFFI v0.31.1 links Apple, Android `jniLibs`, and Desktop JVM from `staticlib`
  (`libbark_bolt_ffi.a`), and Rust tests use `lib`.
- `scripts/ci-build-parallel.py`: parallel target build, packaging, and parallel
  RegTest runner for CI:
  - `apple`: builds all Apple targets concurrently in isolated `target-slices/<triple>`
    directories (with `CARGO_CACHE_AUTO_CLEAN_FREQUENCY=never`, upfront `cargo fetch --locked`,
    and worker `CARGO_NET_OFFLINE=true` to eliminate Cargo's `.package-cache-mutate` lock
    serialization) while warming `target/boltffi-metadata` via `boltffi generate swift`,
    hardlinks `.a` archives into `target/<triple>/release/`, runs `boltffi pack apple
    --release --no-build --deny-skipped --layout ffi-only`, and copies
    `sdk/swift-support/*.swift`.
  - `android`: runs `boltffi generate kotlin` + `boltffi generate swift` +
    `scripts/check-api.py` and launches Gradle Phase 1 Kotlin/lint precompile in
    parallel with all Android ABI builds (`target-slices/<triple>`), the Linux
    `x86_64` desktop staticlib build (matching BoltFFI's exact `BindingExpansion`
    environment and `--print=native-static-libs`), and `cargo test --locked --no-run`;
    packs Android `jniLibs` via `boltffi pack android --release --no-build` and links
    `dist/android/desktopJniLibs/linux-x86_64/libbark_bolt_ffi_jni.so` using BoltFFI's
    exact `clang_style_jni_linker_args`.
  - `regtest`: pulls/builds `watchmand` once, starts isolated Docker Compose stacks
    in parallel (`COMPOSE_PROJECT_NAME`, `BITCOIN_PORT`, `ARK_PORT`), and runs
    Android instrumentation + app smoke, all Rust live RegTest binaries, and both
    JVM live RegTest passes (unpacked + packaged JAR) concurrently across dedicated
    stacks, capturing per-stack logs on failure.
- `scripts/app-regtest.py`: add optional `--skip-setup` flag (default false) to avoid
  a redundant 11s `setup-everything` pass when CI already started the stack.
- `.github/workflows/ci.yml`:
  - Remove global `CARGO_BUILD_JOBS: 2`.
  - `rust`: run on `blacksmith-8vcpu-ubuntu-2404` with `Swatinem/rust-cache` (`v1-rust`).
  - `android`: unify compilation + live acceptance on `blacksmith-32vcpu-ubuntu-2404`
    with `Swatinem/rust-cache` (`v1-rust`, all slice workspaces) and Gradle cache
    (`v1-gradle`), overlapping Rust + Gradle Phase 1 with background Docker RegTest
    stack boot and background KVM Android Emulator boot, then running Gradle Phase 2
    with the warm daemon, alignment/artifact gates, and parallel RegTest lanes; omit
    `just down --volumes` on the ephemeral microVM.
  - `apple`: run on `blacksmith-12vcpu-macos-15` with `Swatinem/rust-cache` (`v1-rust`,
    all slice workspaces), parallelize tool setup (`brew` || `rustup` + BoltFFI),
    pre-boot the iOS Simulator during Rust compilation, and run `swift test` +
    `swift-artifact.py --check-build` concurrently with `xcodebuild test`.
- `.github/workflows/cache-keepalive.yml`: 5-day scheduled + `workflow_dispatch` workflow
  with `linux-caches` (`blacksmith-2vcpu-ubuntu-2404`, ~$0.004/run) and `apple-cache`
  (`blacksmith-6vcpu-macos-15`, ~$0.08/run) restoring `main`'s exact `v1-rust-*` and
  `v1-gradle-*` cache path lists/OS contexts before Blacksmith's 7-day idle eviction.
- `tests/python/test_tooling.py`: unit tests for `scripts/ci-build-parallel.py` and
  `scripts/app-regtest.py --skip-setup`.
- `README.md`, `docs/production-migration-todo.md`: update CI description and record
  measured local and hosted CI outcomes.

### Invariants

- No changes to Rust wallet logic, persistence, transaction validation, Bark 0.9.3 /
  BoltFFI 0.31.1 / Rust 1.99.1 pins, `Cargo.lock`, or generated bindings.
- Full `--release` profile and full ABI matrices retained (5 Apple slices + 3 Android
  ABIs + Linux x86_64 JVM on main/tags; 3 arm64 Apple slices + 2 Android ABIs + Linux
  x86_64 JVM on PRs).
- Exact final artifact names (`apple-sdk-app-reports`, `android-sdk-app-reports`) and
  contents preserved for release staging.
- All quality gates retained: fmt, clippy, Python/shell tests, API parity, Apple
  deployment-target/checksum verification, Swift contracts, iOS app unit/UI tests,
  Android 16 KB alignment, Kotlin artifact checks, all 143 Rust tests, Android
  instrumentation, unpacked + packaged JVM RegTest contracts, and Android app RegTest
  smoke.
- `.github/workflows/linux-build.yml`, `flake.nix`, and untracked local files stay
  untouched.

### Validation

- Local: `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked`, `python3 scripts/swift-artifact.py`,
  `python3 -m unittest discover -s tests/python -v`, `shellcheck`,
  `bash tests/shell/ark-dev.sh`, `actionlint` (if available) / YAML validation, and
  local `scripts/ci-build-parallel.py apple` smoke check (verified against
  `scripts/swift-artifact.py --check-build` and `swift test`).
- Hosted CI on PR: run cold (cache miss) and warm (cache hit) runs on GitHub Actions;
  verify all three jobs (`rust`, `android`, `apple`) pass with full test counts and
  record actual step timings and estimated Blacksmith costs.

## Validation results

### Local checks (Apple M4 10-core)
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`: passed.
- `python3 scripts/swift-artifact.py`, `python3 -m unittest discover -s tests/python -v` (25/25), `shellcheck`, `bash tests/shell/ark-dev.sh`, `ruby -ryaml` workflow parse, `git diff --check`: passed.
- `BARK_PR_BUILD=1 python3 scripts/ci-build-parallel.py apple` (warm lock-free 3-slice build): **76.9s** total (prefetch 0.2s; Swift bindgen 3.0s; `aarch64-apple-darwin` 71.4s, `aarch64-apple-ios` 72.2s, `aarch64-apple-ios-sim` 72.2s concurrently; XCFramework + SwiftPM pack 4.4s).
- `python3 scripts/swift-artifact.py --check-build`: passed all 3 PR Apple slices.
- `swift test --package-path tests/swift`: passed (12 offline contract tests passed, 8 RegTest-gated tests skipped, 0 failures).

### Hosted CI runs
*(Pending PR cold and warm validation runs.)*
