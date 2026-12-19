#!/usr/bin/env python3
"""Parallel CI orchestration for Apple/Android native builds and isolated RegTest lanes."""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
RUSTUP_TOOLCHAIN = '1.99.1'
EXPECTED_BOLTFFI = 'boltffi 0.31.1'

APPLE_SPECS = [
    ('aarch64-apple-ios', 'ios', 'arm64', True),
    ('aarch64-apple-ios-sim', 'simulator', 'arm64', True),
    ('aarch64-apple-darwin', 'macos', 'arm64', True),
    ('x86_64-apple-ios', 'simulator', 'x86_64', False),
    ('x86_64-apple-darwin', 'macos', 'x86_64', False),
]

ANDROID_SPECS = [
    ('arm64', 'aarch64-linux-android', True),
    ('x86_64', 'x86_64-linux-android', True),
    ('armv7', 'armv7-linux-androideabi', False),
]

GRADLE_COMMON_ARGS = ['--parallel', '--build-cache']
GRADLE_PHASE1_TASKS = [
    ':sdk:android:compileReleaseKotlin',
    ':sdk:jvm:compileKotlin',
    ':sdk:jvm:compileTestKotlin',
    ':examples:android:compileDebugKotlin',
    ':examples:android:compileReleaseKotlin',
    ':examples:android:compileDebugAndroidTestKotlin',
]
GRADLE_PHASE2_TASKS = [
    ':sdk:android:assembleRelease',
    ':sdk:android:generatePomFileForReleasePublication',
    ':sdk:jvm:test',
    ':sdk:jvm:jar',
    ':sdk:jvm:generatePomFileForJvmPublication',
    ':sdk:jvm:testPackaged',
    ':sdk:jvm:stageCiTests',
    ':examples:android:assembleRelease',
    ':examples:android:assembleDebug',
    ':examples:android:assembleDebugAndroidTest',
]

START_MONOTONIC = time.monotonic()


def log(message):
    elapsed = time.monotonic() - START_MONOTONIC
    print(f'[+{elapsed:6.1f}s] {message}', flush=True)


def run_checked(args, *, env=None, cwd=ROOT, capture=False, timeout=None, stdin_text=None):
    merged_env = os.environ.copy()
    if env:
        for key, value in env.items():
            if value is None:
                merged_env.pop(key, None)
            else:
                merged_env[key] = value
    result = subprocess.run(
        args,
        cwd=cwd,
        env=merged_env,
        input=stdin_text,
        text=True,
        stdout=subprocess.PIPE if capture else None,
        stderr=subprocess.PIPE if capture else None,
        timeout=timeout,
    )
    if result.returncode != 0:
        detail = ''
        if capture:
            tail_out = (result.stdout or '')[-8000:]
            tail_err = (result.stderr or '')[-8000:]
            detail = f'\n--- stdout ---\n{tail_out}\n--- stderr ---\n{tail_err}'
        raise RuntimeError(f'Command failed ({result.returncode}): {shlex.join(map(str, args))}{detail}')
    return result


class _AnyEvent:
    def __init__(self, *events):
        self._events = [e for e in events if e is not None]

    def is_set(self):
        return any(e.is_set() for e in self._events)


def _terminate_process_group(proc):
    pgid = proc.pid
    try:
        os.killpg(pgid, signal.SIGTERM)
    except (OSError, ProcessLookupError):
        if proc.poll() is None:
            try:
                proc.terminate()
            except OSError:
                pass
    deadline = time.monotonic() + 3.0
    while time.monotonic() < deadline:
        proc.poll()
        try:
            os.killpg(pgid, 0)
        except (ProcessLookupError, PermissionError, OSError):
            break
        time.sleep(0.05)
    try:
        os.killpg(pgid, signal.SIGKILL)
    except (OSError, ProcessLookupError):
        if proc.poll() is None:
            try:
                proc.kill()
            except OSError:
                pass
    try:
        proc.wait(timeout=5)
    except (subprocess.TimeoutExpired, OSError):
        pass


def run_cancellable(args, *, cancel_event=None, env=None, cwd=ROOT, timeout=None, stdin_text=None):
    if cancel_event is None:
        return run_checked(args, env=env, cwd=cwd, capture=True, timeout=timeout, stdin_text=stdin_text)
    if cancel_event.is_set():
        return None
    merged_env = os.environ.copy()
    if env:
        for key, value in env.items():
            if value is None:
                merged_env.pop(key, None)
            else:
                merged_env[key] = value
    with tempfile.TemporaryFile('w+t') as out_f, tempfile.TemporaryFile('w+t') as err_f:
        in_f = None
        try:
            if stdin_text is not None:
                in_f = tempfile.TemporaryFile('w+t')
                in_f.write(stdin_text)
                in_f.seek(0)
            proc = subprocess.Popen(
                args,
                cwd=cwd,
                env=merged_env,
                stdin=in_f if in_f is not None else subprocess.DEVNULL,
                stdout=out_f,
                stderr=err_f,
                start_new_session=True,
            )
            deadline = time.monotonic() + timeout if timeout is not None else None
            while proc.poll() is None:
                if cancel_event.is_set():
                    _terminate_process_group(proc)
                    return None
                if deadline is not None and time.monotonic() >= deadline:
                    _terminate_process_group(proc)
                    raise RuntimeError(f'Command timed out after {timeout}s: {shlex.join(map(str, args))}')
                time.sleep(0.25)
            out_f.seek(0)
            err_f.seek(0)
            stdout_text = out_f.read()
            stderr_text = err_f.read()
            if proc.returncode != 0:
                if cancel_event.is_set():
                    return None
                detail = f'\n--- stdout ---\n{stdout_text[-8000:]}\n--- stderr ---\n{stderr_text[-8000:]}'
                raise RuntimeError(f'Command failed ({proc.returncode}): {shlex.join(map(str, args))}{detail}')
            return subprocess.CompletedProcess(args, proc.returncode, stdout_text, stderr_text)
        finally:
            if in_f is not None:
                in_f.close()


def resolve_adb():
    android_home = Path(os.environ.get('ANDROID_HOME') or os.environ.get('ANDROID_SDK_ROOT') or '/usr/local/lib/android/sdk')
    return shutil.which('adb') or str(android_home / 'platform-tools/adb')


def kill_adb_server(adb):
    try:
        subprocess.run(
            [adb, 'kill-server'],
            check=False,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
        )
    except (subprocess.TimeoutExpired, OSError):
        pass


REQUIRED_ANDROID_OUTPUTS = [
    'sdk/android/build/outputs/aar/*.aar',
    'sdk/android/build/publications/release/*.xml',
    'sdk/jvm/build/libs/*.jar',
    'sdk/jvm/build/publications/jvm/*.xml',
    'sdk/jvm/build/ci-runtime/test-classes.txt',
    'examples/android/build/outputs/apk/debug/android-debug.apk',
    'examples/android/build/outputs/apk/androidTest/debug/android-debug-androidTest.apk',
    'examples/android/build/outputs/apk/release/*.apk',
    'dist/android/desktopJniLibs/**/*.so',
]


def verify_android_outputs(root=ROOT, *, check_git_clean=True):
    root = Path(root)
    if check_git_clean:
        run_checked(['git', 'diff', '--exit-code', 'HEAD'], cwd=root, capture=True)
    for pattern in REQUIRED_ANDROID_OUTPUTS:
        matches = [p for p in root.glob(pattern) if p.is_file()]
        if not matches:
            raise RuntimeError(f'Missing required Android/JVM build output: {pattern}')


def boltffi_binary():
    candidate = os.environ.get('BOLTFFI') or str(ROOT / 'target/tools/boltffi')
    if not Path(candidate).exists():
        resolved = shutil.which(candidate) or shutil.which('boltffi')
        if not resolved:
            raise RuntimeError(f'BoltFFI binary not found: {candidate}')
        candidate = resolved
    version = run_checked([candidate, '--version'], capture=True).stdout.strip()
    if version != EXPECTED_BOLTFFI:
        raise RuntimeError(f'Expected {EXPECTED_BOLTFFI}, got {version!r}')
    return candidate


def apple_targets(pr_build=False):
    return [(triple, kind, arch) for triple, kind, arch, in_pr in APPLE_SPECS if not pr_build or in_pr]


def android_targets(pr_build=False):
    return [(arch, triple) for arch, triple, in_pr in ANDROID_SPECS if not pr_build or in_pr]


def apple_slice_overlay(kind, arch):
    ios = [arch] if kind == 'ios' else []
    sim = [arch] if kind == 'simulator' else []
    mac = [arch] if kind == 'macos' else []
    include_macos = 'true' if kind == 'macos' else 'false'
    return (
        '[targets.apple]\n'
        f'include_macos = {include_macos}\n'
        f'ios_architectures = {json.dumps(ios)}\n'
        f'simulator_architectures = {json.dumps(sim)}\n'
        f'macos_architectures = {json.dumps(mac)}\n'
    )


def android_slice_overlay(arch):
    return f'[targets.android]\narchitectures = {json.dumps([arch])}\n'


def android_pack_overlay(pr_build=False):
    arches = [arch for arch, _ in android_targets(pr_build)]
    return (
        '[targets.android]\n'
        f'architectures = {json.dumps(arches)}\n\n'
        '[targets.android.kotlin.desktop_pack]\n'
        'enabled = false\n'
    )


def hardlink_or_copy(source, destination):
    source = Path(source)
    destination = Path(destination)
    if not source.exists():
        raise FileNotFoundError(f'Expected build artifact missing: {source}')
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.exists() or destination.is_symlink():
        destination.unlink()
    try:
        os.link(source, destination)
    except OSError:
        shutil.copy2(source, destination)


def boltffi_expansion_env(root=ROOT):
    root = Path(root).resolve()
    return {
        'BOLTFFI_BINDING_EXPANSION': '1',
        'BOLTFFI_BINDING_EXPANSION_ROOT': str(root),
        'BOLTFFI_BINDING_EXPANSION_SOURCE': str(root / 'src/lib.rs'),
        'BOLTFFI_BINDING_EXPANSION_SURFACE': 'native',
        'BOLTFFI_BINDING_METADATA_FEATURES': '',
    }


ANSI_ESCAPE_RE = re.compile(r'\x1b\[[0-9;?]*[a-zA-Z]')


def parse_native_static_libs(stderr_text):
    clean = ANSI_ESCAPE_RE.sub('', stderr_text)
    for line in clean.splitlines():
        marker = 'native-static-libs:'
        if marker in line:
            tail = line.split(marker, 1)[1].strip()
            if tail:
                return shlex.split(tail)
    return []


def desktop_jni_linker_args(output_lib, jni_glue, staticlib, jni_dir, java_home, native_static_libs):
    java_home = Path(java_home)
    return [
        '-shared',
        '-fPIC',
        '-o', str(output_lib),
        str(jni_glue),
        '-Wl,--whole-archive',
        str(staticlib),
        '-Wl,--no-whole-archive',
        f'-I{jni_dir}',
        f'-I{java_home / "include"}',
        f'-I{java_home / "include/linux"}',
        *native_static_libs,
        '-Wl,--no-undefined',
        '-O3',
        '-Wl,--strip-all',
        '-Wl,-rpath,$ORIGIN',
    ]


def cargo_jobs_per_worker(worker_count, *, cap=8):
    cpus = os.cpu_count() or 4
    return max(2, min(cap, math.ceil(cpus / max(1, worker_count))))


def base_target_dir():
    return Path(os.environ.get('CARGO_TARGET_DIR') or (ROOT / 'target')).resolve()


def prefetch_cargo_deps(env):
    t0 = time.monotonic()
    run_checked(['cargo', 'fetch', '--locked'], env=env, capture=True)
    log(f'  prefetched Cargo dependencies in {time.monotonic() - t0:.1f}s')


def build_apple(pr_build=False):
    boltffi = boltffi_binary()
    targets = apple_targets(pr_build)
    jobs = cargo_jobs_per_worker(len(targets), cap=6)
    target_root = base_target_dir()
    log(f'Building {len(targets)} Apple release targets in parallel (CARGO_BUILD_JOBS={jobs}/worker)')

    base_env = {
        'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
        'CARGO_PROFILE_DEV_DEBUG': '0',
        'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
        'MACOSX_DEPLOYMENT_TARGET': '13.0',
        'CARGO_BUILD_JOBS': str(jobs),
    }
    prefetch_cargo_deps(base_env)
    worker_base_env = {**base_env, 'CARGO_NET_OFFLINE': 'true'}

    with tempfile.TemporaryDirectory(prefix='bark-apple-overlays-') as tmpdir:
        tmp = Path(tmpdir)

        def build_one(triple, kind, arch):
            t0 = time.monotonic()
            overlay = tmp / f'{triple}.toml'
            overlay.write_text(apple_slice_overlay(kind, arch))
            slice_dir = ROOT / 'target-slices' / triple
            slice_dir.mkdir(parents=True, exist_ok=True)
            env = dict(worker_base_env)
            env['CARGO_TARGET_DIR'] = str(slice_dir)
            if kind in ('ios', 'simulator'):
                env['IPHONEOS_DEPLOYMENT_TARGET'] = '16.0'
            else:
                env['IPHONEOS_DEPLOYMENT_TARGET'] = None
            run_checked(
                [boltffi, 'build', 'apple', '--release', '--overlay', str(overlay)],
                env=env,
                capture=True,
            )
            log(f'  finished Apple slice {triple} in {time.monotonic() - t0:.1f}s')
            return triple

        def warm_swift_bindgen():
            t0 = time.monotonic()
            env = dict(worker_base_env)
            env['CARGO_TARGET_DIR'] = str(target_root)
            env['IPHONEOS_DEPLOYMENT_TARGET'] = None
            run_checked([boltffi, 'generate', 'swift', '--deny-skipped'], env=env, capture=True)
            log(f'  finished Swift metadata/bindgen warm-up in {time.monotonic() - t0:.1f}s')
            return 'bindgen'

        with ThreadPoolExecutor(max_workers=len(targets) + 1) as pool:
            futures = [pool.submit(build_one, triple, kind, arch) for triple, kind, arch in targets]
            futures.append(pool.submit(warm_swift_bindgen))
            for future in as_completed(futures):
                future.result()

    for triple, _, _ in targets:
        src = ROOT / 'target-slices' / triple / triple / 'release' / 'libbark_bolt_ffi.a'
        dst = target_root / triple / 'release' / 'libbark_bolt_ffi.a'
        hardlink_or_copy(src, dst)

    t_pack = time.monotonic()
    pack_cmd = [boltffi, 'pack', 'apple', '--release', '--no-build', '--deny-skipped', '--layout', 'ffi-only']
    if pr_build:
        pack_cmd.extend(['--overlay', str(ROOT / 'boltffi.pr.toml')])
    pack_env = dict(worker_base_env)
    pack_env['CARGO_TARGET_DIR'] = str(target_root)
    pack_env['IPHONEOS_DEPLOYMENT_TARGET'] = '16.0'
    run_checked(pack_cmd, env=pack_env)
    support_dest = ROOT / 'dist/apple/Sources/BoltFFI'
    for swift_file in sorted((ROOT / 'sdk/swift-support').glob('*.swift')):
        shutil.copy2(swift_file, support_dest / swift_file.name)
    log(f'Packed Apple XCFramework + SwiftPM in {time.monotonic() - t_pack:.1f}s')


def discover_rust_test_binaries(jsonl_text):
    binaries = []
    seen = set()
    for line in jsonl_text.splitlines():
        if not line.strip():
            continue
        message = json.loads(line)
        if (
            message.get('reason') == 'compiler-artifact'
            and message.get('profile', {}).get('test')
            and message.get('executable')
        ):
            exe = message['executable']
            if exe not in seen:
                seen.add(exe)
                binaries.append(exe)
    if not binaries:
        raise RuntimeError('Cargo produced no Rust test executables')
    return binaries


def partition_rust_test_lanes(binaries):
    """Assign Rust test executables into three balanced parallel RegTest lanes."""
    lanes = [[], [], []]
    for path_str in binaries:
        name = Path(path_str).name
        if name.startswith('bark_bolt_ffi') or name.startswith('exit_estimate'):
            lanes[0].append(path_str)
        elif name.startswith('payments'):
            lanes[1].append(path_str)
        elif name.startswith('prepared_board') or name.startswith('prepared_onchain'):
            lanes[2].append(path_str)
        else:
            smallest = min(range(len(lanes)), key=lambda idx: len(lanes[idx]))
            lanes[smallest].append(path_str)
    return [lane for lane in lanes if lane]


def build_desktop_linux_staticlib(jobs):
    t0 = time.monotonic()
    slice_dir = ROOT / 'target-slices/linux-x86_64'
    slice_dir.mkdir(parents=True, exist_ok=True)
    env = {
        'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
        'CARGO_TERM_COLOR': 'never',
        'CARGO_PROFILE_DEV_DEBUG': '0',
        'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
        'CARGO_NET_OFFLINE': 'true',
        'CARGO_TARGET_DIR': str(slice_dir),
        'CARGO_BUILD_JOBS': str(jobs),
        **boltffi_expansion_env(ROOT),
    }
    cmd = [
        'cargo', 'rustc',
        '--target', 'x86_64-unknown-linux-gnu',
        '--manifest-path', str(ROOT / 'Cargo.toml'),
        '-p', 'bark-bolt-ffi',
        '--release',
        '--locked',
        '--lib',
        '--',
        '--cfg', 'boltffi_binding_expansion',
        '--print=native-static-libs',
    ]
    res = run_checked(cmd, env=env, capture=True)
    libs = parse_native_static_libs(res.stderr)
    libs_cache = slice_dir / 'native-static-libs.json'
    if libs:
        libs_cache.write_text(json.dumps(libs))
    elif libs_cache.exists():
        libs = json.loads(libs_cache.read_text())
    else:
        # Fallback to standard Linux staticlib deps when Cargo skips rustc on a cached no-op build.
        libs = ['-lgcc_s', '-lutil', '-lrt', '-lpthread', '-lm', '-ldl', '-lc']
    staticlib = slice_dir / 'x86_64-unknown-linux-gnu/release/libbark_bolt_ffi.a'
    if not staticlib.exists():
        raise FileNotFoundError(f'Desktop staticlib missing after build: {staticlib}')
    log(f'  finished Linux x86_64 desktop staticlib in {time.monotonic() - t0:.1f}s (libs={len(libs)})')
    return staticlib, libs


def link_desktop_linux_jni(staticlib, native_static_libs):
    t0 = time.monotonic()
    java_home = os.environ.get('JAVA_HOME')
    if not java_home:
        raise RuntimeError('JAVA_HOME must be set to link desktop JNI library')
    compiler = shutil.which('clang') or shutil.which('cc')
    if not compiler:
        raise RuntimeError('Neither clang nor cc found in PATH')
    jni_dir = ROOT / 'dist/kotlin/jni'
    jni_glue = jni_dir / 'jni_glue.c'
    output_dir = ROOT / 'dist/android/desktopJniLibs/linux-x86_64'
    output_dir.mkdir(parents=True, exist_ok=True)
    output_lib = output_dir / 'libbark_bolt_ffi_jni.so'
    args = [compiler, *desktop_jni_linker_args(
        output_lib=output_lib,
        jni_glue=jni_glue,
        staticlib=staticlib,
        jni_dir=jni_dir,
        java_home=java_home,
        native_static_libs=native_static_libs,
    )]
    run_checked(args, capture=True)
    log(f'  linked {output_lib.relative_to(ROOT)} in {time.monotonic() - t0:.1f}s')
    return output_lib


def regtest_stack_specs(run_prefix, count):
    return [
        {
            'name': f'{run_prefix}-s{idx + 1}',
            'bitcoin_port': str(19443 + idx * 100),
            'ark_port': str(3635 + idx * 100),
        }
        for idx in range(count)
    ]


def start_regtest_stacks(stacks, cancel_event=None):
    t0 = time.monotonic()
    compose = ['docker', 'compose', '-f', str(ROOT / 'regtest/compose.yaml')]
    # Pull (including cli profile) and build watchmand once so parallel stacks hit BuildKit cache cleanly.
    if run_cancellable([*compose, '--profile', 'cli', 'pull', '--quiet'], cancel_event=cancel_event) is None:
        return []
    if run_cancellable([*compose, 'build', 'watchmand'], cancel_event=cancel_event) is None:
        return []
    log(f'  pulled RegTest images & built watchmand in {time.monotonic() - t0:.1f}s')

    local_cancel = threading.Event()
    effective_cancel = _AnyEvent(cancel_event, local_cancel)

    def boot_stack(stack):
        if effective_cancel.is_set():
            return None
        ts = time.monotonic()
        env = {
            'COMPOSE_PROJECT_NAME': stack['name'],
            'BITCOIN_PORT': stack['bitcoin_port'],
            'ARK_PORT': stack['ark_port'],
        }
        if run_cancellable(
            ['bash', str(ROOT / 'scripts/ark-dev.sh'), 'setup-everything'],
            cancel_event=effective_cancel,
            env=env,
            timeout=300,
        ) is None:
            return None
        log(f'  RegTest stack {stack["name"]} ({stack["bitcoin_port"]}/{stack["ark_port"]}) ready in {time.monotonic() - ts:.1f}s')
        return stack

    with ThreadPoolExecutor(max_workers=len(stacks)) as pool:
        futures = [pool.submit(boot_stack, s) for s in stacks]
        try:
            for future in as_completed(futures):
                future.result()
        except Exception:
            local_cancel.set()
            raise

    if cancel_event and cancel_event.is_set():
        return []
    log(f'All {len(stacks)} isolated RegTest stacks ready in {time.monotonic() - t0:.1f}s')
    return stacks


def terminate_emulator(emu_proc, adb, emu_log=None):
    try:
        if emu_proc is not None and emu_proc.poll() is None:
            try:
                subprocess.run(
                    [adb, '-s', 'emulator-5554', 'emu', 'kill'],
                    check=False,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=10,
                )
            except (subprocess.TimeoutExpired, OSError):
                pass
            try:
                emu_proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                try:
                    emu_proc.kill()
                except OSError:
                    pass
                try:
                    emu_proc.wait(timeout=5)
                except (subprocess.TimeoutExpired, OSError):
                    pass
    finally:
        if emu_log is not None:
            try:
                emu_log.close()
            except OSError:
                pass


def boot_android_emulator(cancel_event=None):
    t0 = time.monotonic()
    android_home = Path(os.environ.get('ANDROID_HOME') or os.environ.get('ANDROID_SDK_ROOT') or '/usr/local/lib/android/sdk')
    sdkmanager = shutil.which('sdkmanager') or str(android_home / 'cmdline-tools/latest/bin/sdkmanager')
    avdmanager = shutil.which('avdmanager') or str(android_home / 'cmdline-tools/latest/bin/avdmanager')
    adb = resolve_adb()
    emulator_bin = android_home / 'emulator/emulator'
    avd_home = Path(os.environ.get('ANDROID_AVD_HOME') or (Path.home() / '.android/avd'))
    avd_home.mkdir(parents=True, exist_ok=True)
    avd_env = {**os.environ, 'ANDROID_AVD_HOME': str(avd_home)}

    if cancel_event and cancel_event.is_set():
        return None, adb, None

    if run_cancellable(
        [sdkmanager, '--install', 'emulator', 'system-images;android-35;default;x86_64', '--channel=0'],
        cancel_event=cancel_event,
        stdin_text='y\n' * 32,
    ) is None:
        return None, adb, None
    log(f'  emulator & API 35 x86_64 image installed in {time.monotonic() - t0:.1f}s')
    if cancel_event and cancel_event.is_set():
        return None, adb, None

    if run_cancellable(
        [avdmanager, 'create', 'avd', '--force', '-n', 'ci_pixel_7',
         '--package', 'system-images;android-35;default;x86_64',
         '--device', 'pixel_7'],
        cancel_event=cancel_event,
        env={'ANDROID_AVD_HOME': str(avd_home)},
        timeout=120,
        stdin_text='no\n',
    ) is None:
        return None, adb, None
    if cancel_event and cancel_event.is_set():
        return None, adb, None

    # Start adb daemon with DEVNULL stdio so it never inherits capture pipes from later commands.
    subprocess.run(
        [adb, 'start-server'],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=True,
        timeout=30,
    )

    emu_log = (ROOT / 'emulator.log').open('w')
    emu_proc = subprocess.Popen(
        [
            str(emulator_bin),
            '-port', '5554',
            '-avd', 'ci_pixel_7',
            '-no-window',
            '-gpu', 'swiftshader_indirect',
            '-no-snapshot',
            '-noaudio',
            '-no-boot-anim',
            '-no-metrics',
        ],
        env=avd_env,
        stdin=subprocess.DEVNULL,
        stdout=emu_log,
        stderr=subprocess.STDOUT,
    )

    handed_off = False
    try:
        deadline = time.monotonic() + 240
        while time.monotonic() < deadline:
            if cancel_event and cancel_event.is_set():
                return None, adb, None
            if emu_proc.poll() is not None:
                emu_log.flush()
                tail = (ROOT / 'emulator.log').read_text()[-2000:] if (ROOT / 'emulator.log').exists() else ''
                raise RuntimeError(f'Android emulator exited early ({emu_proc.returncode}):\n{tail}')
            try:
                boot = subprocess.run(
                    [adb, '-s', 'emulator-5554', 'shell', 'getprop', 'sys.boot_completed'],
                    text=True,
                    capture_output=True,
                    timeout=10,
                )
                if boot.returncode == 0 and boot.stdout.strip() == '1':
                    pm = subprocess.run(
                        [adb, '-s', 'emulator-5554', 'shell', 'pm', 'path', 'android'],
                        text=True,
                        capture_output=True,
                        timeout=10,
                    )
                    if pm.returncode == 0 and 'package:' in pm.stdout:
                        break
            except subprocess.TimeoutExpired:
                pass
            time.sleep(1)
        else:
            emu_log.flush()
            tail = (ROOT / 'emulator.log').read_text()[-2000:] if (ROOT / 'emulator.log').exists() else ''
            raise RuntimeError(f'Android emulator did not finish booting within 240s:\n{tail}')

        for cmd in [
            [adb, '-s', 'emulator-5554', 'shell', 'input', 'keyevent', '82'],
            [adb, '-s', 'emulator-5554', 'shell', 'settings', 'put', 'global', 'window_animation_scale', '0.0'],
            [adb, '-s', 'emulator-5554', 'shell', 'settings', 'put', 'global', 'transition_animation_scale', '0.0'],
            [adb, '-s', 'emulator-5554', 'shell', 'settings', 'put', 'global', 'animator_duration_scale', '0.0'],
        ]:
            if cancel_event and cancel_event.is_set():
                return None, adb, None
            run_checked(cmd, capture=True, timeout=30)

        if cancel_event and cancel_event.is_set():
            return None, adb, None
        log(f'Android emulator booted & ready in {time.monotonic() - t0:.1f}s')
        handed_off = True
        return emu_proc, adb, emu_log
    finally:
        if not handed_off:
            terminate_emulator(emu_proc, adb, emu_log)


def run_jvm_live_pass(main_entry, stack, label):
    t0 = time.monotonic()
    runtime = ROOT / 'sdk/jvm/build/ci-runtime'
    tests = (runtime / 'test-classes.txt').read_text().splitlines()
    if not tests:
        raise RuntimeError('No JVM contract classes staged')
    classpath = os.pathsep.join(map(str, [runtime / 'test', runtime / 'lib/*', main_entry]))
    env = {
        'BARK_REGTEST': '1',
        'COMPOSE_PROJECT_NAME': stack['name'],
        'BITCOIN_PORT': stack['bitcoin_port'],
        'ARK_PORT': stack['ark_port'],
    }
    res = run_checked(
        ['java', '-Dbark.fixtures=' + str(ROOT / 'tests/fixtures'), '-cp', classpath,
         'org.junit.runner.JUnitCore', *tests],
        env=env,
        capture=True,
        timeout=300,
    )
    log(f'  JVM live pass ({label}) passed in {time.monotonic() - t0:.1f}s')
    return res.stdout


def run_android_instrumentation(adb):
    t0 = time.monotonic()
    app_dir = ROOT / 'examples/android/build/outputs/apk'
    for apk in [app_dir / 'debug/android-debug.apk', app_dir / 'androidTest/debug/android-debug-androidTest.apk']:
        run_checked([adb, '-s', 'emulator-5554', 'install', '-r', str(apk)], capture=True, timeout=120)
    res = run_checked(
        [adb, '-s', 'emulator-5554', 'shell', 'am', 'instrument', '-w', '-r',
         'io.github.niteshbalusu11.bark.example.test/androidx.test.runner.AndroidJUnitRunner'],
        capture=True,
        timeout=180,
    )
    output = res.stdout + res.stderr
    report = ROOT / 'examples/android/build/reports/instrumentation.txt'
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(output)
    match = re.search(r'^OK \(([1-9][0-9]*) tests?\)\s*$', output, re.MULTILINE)
    if not match or any(err in output for err in ['FAILURES!!!', 'INSTRUMENTATION_FAILED', 'shortMsg=']):
        raise RuntimeError(f'Android instrumentation failed:\n{output}')
    log(f'  {match.group(1)} Android instrumentation tests passed in {time.monotonic() - t0:.1f}s')


def collect_regtest_logs(stacks, *, strict=False, timeout=30):
    chunks = []
    failures = []
    for stack in stacks:
        env = os.environ.copy()
        env['COMPOSE_PROJECT_NAME'] = stack['name']
        try:
            proc = subprocess.run(
                ['docker', 'compose', '-f', str(ROOT / 'regtest/compose.yaml'), 'logs', '--tail=200'],
                cwd=ROOT,
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                timeout=timeout,
            )
            chunks.append(f'=== {stack["name"]} ({stack["bitcoin_port"]}/{stack["ark_port"]}) ===\n{proc.stdout}\n')
            if proc.returncode != 0:
                failures.append(f'{stack["name"]}: exit {proc.returncode}')
        except (subprocess.TimeoutExpired, OSError) as exc:
            chunks.append(f'=== {stack["name"]} ({stack["bitcoin_port"]}/{stack["ark_port"]}) ===\n<log collection failed: {exc}>\n')
            failures.append(f'{stack["name"]}: {exc}')
    (ROOT / 'regtest.log').write_text('\n'.join(chunks))
    if strict and failures:
        raise RuntimeError('Failed to collect RegTest logs: ' + '; '.join(failures))


def build_and_test_android(pr_build=False, run_live=True):
    boltffi = boltffi_binary()
    targets = android_targets(pr_build)
    # 2-3 Android ABIs + desktop x86_64 + tests
    rust_workers = len(targets) + 2
    jobs = cargo_jobs_per_worker(rust_workers, cap=8)
    target_root = base_target_dir()
    gradle_workers = str(min(16, max(4, (os.cpu_count() or 8) // 2)))
    log(f'Starting unified Android pipeline: {len(targets)} Android ABIs + desktop JVM + Rust tests (CARGO_BUILD_JOBS={jobs}/worker)')

    run_prefix = os.environ.get('COMPOSE_PROJECT_NAME', f'bark-ci-{os.getpid()}')
    stacks = regtest_stack_specs(run_prefix, 6) if run_live else []
    emu_proc = None
    emu_log = None
    adb = resolve_adb()
    cancel_event = threading.Event()
    live_succeeded = False

    with tempfile.TemporaryDirectory(prefix='bark-android-overlays-') as tmpdir:
        tmp = Path(tmpdir)
        bg_pool = ThreadPoolExecutor(max_workers=2)
        regtest_future = None
        emu_future = None
        if run_live:
            # Start 6 isolated stacks (1 Android app + 3 Rust lanes + 2 JVM lanes) & emulator immediately.
            regtest_future = bg_pool.submit(start_regtest_stacks, stacks, cancel_event)
            emu_future = bg_pool.submit(boot_android_emulator, cancel_event)

        try:
            prefetch_cargo_deps({'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN, 'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never'})
            def build_android_abi(arch, triple):
                t0 = time.monotonic()
                overlay = tmp / f'{triple}.toml'
                overlay.write_text(android_slice_overlay(arch))
                slice_dir = ROOT / 'target-slices' / triple
                slice_dir.mkdir(parents=True, exist_ok=True)
                env = {
                    'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
                    'CARGO_PROFILE_DEV_DEBUG': '0',
                    'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
                    'CARGO_NET_OFFLINE': 'true',
                    'CARGO_TARGET_DIR': str(slice_dir),
                    'CARGO_BUILD_JOBS': str(jobs),
                }
                run_checked(
                    [boltffi, 'build', 'android', '--release', '--overlay', str(overlay)],
                    env=env,
                    capture=True,
                )
                log(f'  finished Android ABI {arch} ({triple}) in {time.monotonic() - t0:.1f}s')
                return triple

            def build_rust_tests():
                t0 = time.monotonic()
                slice_dir = ROOT / 'target-slices/tests'
                slice_dir.mkdir(parents=True, exist_ok=True)
                env = {
                    'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
                    'CARGO_PROFILE_DEV_DEBUG': '0',
                    'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
                    'CARGO_NET_OFFLINE': 'true',
                    'CARGO_TARGET_DIR': str(slice_dir),
                    'CARGO_BUILD_JOBS': str(jobs),
                }
                res = run_checked(
                    ['cargo', 'test', '--locked', '--no-run', '--message-format=json'],
                    env=env,
                    capture=True,
                )
                bins = discover_rust_test_binaries(res.stdout)
                log(f'  compiled {len(bins)} Rust test binaries in {time.monotonic() - t0:.1f}s')
                return bins

            def bindgen_and_gradle_phase1():
                t0 = time.monotonic()
                env = {
                    'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
                    'CARGO_PROFILE_DEV_DEBUG': '0',
                    'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
                    'CARGO_NET_OFFLINE': 'true',
                    'CARGO_TARGET_DIR': str(target_root),
                    'CARGO_BUILD_JOBS': str(jobs),
                }
                run_checked([boltffi, 'generate', 'kotlin', '--deny-skipped'], env=env, capture=True)
                run_checked([boltffi, 'generate', 'swift', '--deny-skipped'], env=env, capture=True)
                header_dst = ROOT / 'dist/android/include/bark_bolt_ffi.h'
                header_dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(ROOT / 'dist/kotlin/jni/bark_bolt_ffi.h', header_dst)
                api_out = run_checked([sys.executable, str(ROOT / 'scripts/check-api.py')], capture=True).stdout.strip()
                log(f'  bindings + parity done in {time.monotonic() - t0:.1f}s: {api_out}')
                tg = time.monotonic()
                run_checked(
                    ['./gradlew', *GRADLE_COMMON_ARGS, f'--max-workers={gradle_workers}', *GRADLE_PHASE1_TASKS],
                    capture=True,
                )
                log(f'  Gradle Phase 1 (Kotlin precompile) finished in {time.monotonic() - tg:.1f}s')

            with ThreadPoolExecutor(max_workers=len(targets) + 3) as build_pool:
                abi_futures = [build_pool.submit(build_android_abi, arch, triple) for arch, triple in targets]
                desktop_future = build_pool.submit(build_desktop_linux_staticlib, jobs)
                tests_future = build_pool.submit(build_rust_tests)
                bindgen_gradle_future = build_pool.submit(bindgen_and_gradle_phase1)

                # Wait for all Rust native builds & bindgen/Gradle P1.
                for fut in abi_futures:
                    fut.result()
                desktop_staticlib, desktop_libs = desktop_future.result()
                test_binaries = tests_future.result()
                bindgen_gradle_future.result()

            # Stage Android .a archives into target/<triple>/release/ for boltffi pack android --no-build.
            for _, triple in targets:
                src = ROOT / 'target-slices' / triple / triple / 'release' / 'libbark_bolt_ffi.a'
                dst = target_root / triple / 'release' / 'libbark_bolt_ffi.a'
                hardlink_or_copy(src, dst)

            t_link = time.monotonic()
            pack_overlay = tmp / 'android-pack-no-desktop.toml'
            pack_overlay.write_text(android_pack_overlay(pr_build))
            with ThreadPoolExecutor(max_workers=2) as link_pool:
                f_android_link = link_pool.submit(
                    run_checked,
                    [boltffi, 'pack', 'android', '--release', '--no-build', '--regenerate', 'false',
                     '--overlay', str(pack_overlay), '--deny-skipped'],
                    env={
                        'RUSTUP_TOOLCHAIN': RUSTUP_TOOLCHAIN,
                        'CARGO_CACHE_AUTO_CLEAN_FREQUENCY': 'never',
                        'CARGO_NET_OFFLINE': 'true',
                        'CARGO_TARGET_DIR': str(target_root),
                    },
                    capture=True,
                )
                f_desktop_link = link_pool.submit(link_desktop_linux_jni, desktop_staticlib, desktop_libs)
                f_android_link.result()
                f_desktop_link.result()
            log(f'Linked Android jniLibs + Desktop JNI in {time.monotonic() - t_link:.1f}s')

            t_g2 = time.monotonic()
            run_checked(['./gradlew', *GRADLE_COMMON_ARGS, f'--max-workers={gradle_workers}', *GRADLE_PHASE2_TASKS])
            log(f'Gradle Phase 2 (AAR/JAR/APKs/offline JVM tests) finished in {time.monotonic() - t_g2:.1f}s')

            run_checked([sys.executable, str(ROOT / 'scripts/check-android-alignment.py')])
            run_checked([sys.executable, str(ROOT / 'scripts/check-kotlin-artifacts.py')])
            verify_android_outputs()
            # Stop Gradle daemon before cache save / live tests so no file locks remain.
            subprocess.run(['./gradlew', '--stop'], cwd=ROOT, check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

            if not run_live:
                return

            t_wait = time.monotonic()
            stacks = regtest_future.result()
            emu_proc, adb, emu_log = emu_future.result()
            log(f'Background RegTest + Emulator ready (extra wait: {time.monotonic() - t_wait:.1f}s)')

            t_live = time.monotonic()
            rust_lanes = partition_rust_test_lanes(test_binaries)
            jars = sorted((ROOT / 'sdk/jvm/build/libs').glob('*.jar'))
            if len(jars) != 1:
                raise RuntimeError(f'Expected exactly one JVM JAR, found {jars}')

            def run_rust_lane(lane_idx, exes, stack):
                tl = time.monotonic()
                env = {
                    'BARK_REGTEST': '1',
                    'COMPOSE_PROJECT_NAME': stack['name'],
                    'BITCOIN_PORT': stack['bitcoin_port'],
                    'ARK_PORT': stack['ark_port'],
                }
                outputs = []
                for exe in exes:
                    res = run_checked([exe, '--test-threads=1'], env=env, capture=True, timeout=300)
                    outputs.append(f'--- {Path(exe).name} ---\n{res.stdout}')
                log(f'  Rust RegTest lane {lane_idx + 1} ({len(exes)} binaries) passed in {time.monotonic() - tl:.1f}s')
                return '\n'.join(outputs)

            def run_android_lane(stack):
                run_android_instrumentation(adb)
                ts = time.monotonic()
                env = {
                    'COMPOSE_PROJECT_NAME': stack['name'],
                    'BITCOIN_PORT': stack['bitcoin_port'],
                    'ARK_PORT': stack['ark_port'],
                }
                res = run_checked(
                    [sys.executable, str(ROOT / 'scripts/app-regtest.py'), '--platform', 'android', '--skip-setup'],
                    env=env,
                    capture=True,
                    timeout=300,
                )
                log(f'  Android app live RegTest smoke passed in {time.monotonic() - ts:.1f}s')
                return res.stdout

            with ThreadPoolExecutor(max_workers=6) as live_pool:
                live_futures = {}
                live_futures[live_pool.submit(run_android_lane, stacks[0])] = 'android-app'
                for i, exes in enumerate(rust_lanes):
                    live_futures[live_pool.submit(run_rust_lane, i, exes, stacks[1 + i])] = f'rust-lane-{i + 1}'
                live_futures[live_pool.submit(
                    run_jvm_live_pass, ROOT / 'sdk/jvm/build/ci-runtime/main', stacks[4], 'unpacked'
                )] = 'jvm-unpacked'
                live_futures[live_pool.submit(
                    run_jvm_live_pass, jars[0], stacks[5], 'packaged-jar'
                )] = 'jvm-packaged'

                errors = []
                for future in as_completed(live_futures):
                    label = live_futures[future]
                    try:
                        out = future.result()
                        if out:
                            # Emit compact summary lines for CI visibility.
                            for line in out.splitlines():
                                if any(k in line for k in ('test result:', 'OK (', '"passed": true', '--- ')):
                                    print(f'[{label}] {line}', flush=True)
                    except Exception as exc:
                        errors.append(f'[{label}] {exc}')
                if errors:
                    raise RuntimeError('Live acceptance failures:\n' + '\n\n'.join(errors))

            log(f'All 6 parallel live RegTest lanes passed in {time.monotonic() - t_live:.1f}s')
            live_succeeded = True
        finally:
            cancel_event.set()
            log_error = None
            try:
                if stacks:
                    collect_regtest_logs(stacks, strict=live_succeeded)
            except Exception as exc:
                if live_succeeded:
                    log_error = exc
            finally:
                bg_pool.shutdown(wait=True, cancel_futures=True)
                if emu_proc is None and emu_future is not None and emu_future.done() and not emu_future.cancelled():
                    if emu_future.exception() is None:
                        emu_proc, adb, emu_log = emu_future.result()
                if emu_proc is not None:
                    terminate_emulator(emu_proc, adb, emu_log)
                if run_live:
                    kill_adb_server(adb)
            if log_error is not None:
                raise log_error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='command', required=True)
    sub.add_parser('apple', help='Build and pack Apple XCFramework/SwiftPM in parallel')
    p_android = sub.add_parser('android', help='Build Android/JVM/tests in parallel and run live acceptance')
    p_android.add_argument('--build-only', action='store_true', help='Skip RegTest stacks and emulator acceptance')
    options = parser.parse_args()
    pr_build = os.environ.get('BARK_PR_BUILD') == '1'
    if options.command == 'apple':
        build_apple(pr_build=pr_build)
    else:
        build_and_test_android(pr_build=pr_build, run_live=not options.build_only)


if __name__ == '__main__':
    main()
