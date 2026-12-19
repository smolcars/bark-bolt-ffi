import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]


def load_script(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


artifact = load_script('swift-artifact')
runner = load_script('ci-regtest-runner')
alignment = load_script('check-android-alignment')
android_ci = load_script('android-ci')
parallel_ci = load_script('ci-build-parallel')
app_regtest = load_script('app-regtest')


class AndroidRuntimeTests(unittest.TestCase):
    def test_payload_rejects_wrong_commit_and_modified_file(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            name = 'artifacts/android-runtime/rust/test-binary'
            path = root / name
            path.parent.mkdir(parents=True)
            path.write_bytes(b'compiled test fixture')
            manifest = {'source_commit': 'expected', 'rust_tests': [name],
                        'files': {name: android_ci.checksum(path)}}
            android_ci.verify(manifest, 'expected', root)
            with self.assertRaisesRegex(ValueError, 'different commit'):
                android_ci.verify(manifest, 'other', root)
            path.write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                android_ci.verify(manifest, 'expected', root)

    def test_payload_cannot_overwrite_source_or_escape_checkout(self):
        for name in ['../outside', '/absolute', '.git/config', 'scripts/ark-dev.sh',
                     'sdk/jvm/build/libs/../../../../Cargo.toml']:
            with self.subTest(name=name), self.assertRaises(ValueError):
                android_ci.payload_path(name)

    def test_instrumentation_must_run_tests_and_report_success(self):
        self.assertEqual(3, android_ci.instrumentation_count('Time: 1.2\n\nOK (3 tests)\n\nINSTRUMENTATION_CODE: -1\n'))
        for output in ['OK (0 tests)', 'FAILURES!!!\nTests run: 3, Failures: 1',
                       'INSTRUMENTATION_FAILED: no runner', 'OK (3 tests)\nshortMsg=crashed', '']:
            with self.subTest(output=output), self.assertRaises(ValueError):
                android_ci.instrumentation_count(output)


class AndroidAlignmentTests(unittest.TestCase):
    def test_all_load_segments_must_be_aligned(self):
        good = '  LOAD 0x0 0x0 0x0 0x100 0x100 R E 0x4000\n'
        self.assertEqual([0x4000, 0x10000], alignment.load_alignments(
            good + good.replace('0x4000', '0x10000')))
        with self.assertRaisesRegex(ValueError, 'below 0x4000'):
            alignment.load_alignments(good + good.replace('0x4000', '0x1000'))

    def test_missing_or_malformed_load_segments_fail(self):
        for output in ['', '  NOTE 0x4000', '  LOAD malformed']:
            with self.subTest(output=output), self.assertRaises(ValueError):
                alignment.load_alignments(output)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix='bark-tooling-test-')
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name) / 'repo'
        self.root.mkdir()
        self.sdk = self.root / 'sdk/swift'
        changes = patch.multiple(artifact, ROOT=self.root, SDK=self.sdk)
        changes.start()
        self.addCleanup(changes.stop)
        files = {
            'src/lib.rs': '// fixture\n',
            'Cargo.toml': '[package]\nname="fixture"\nversion="9.8.7"\nedition="2021"\n',
            'Cargo.lock': 'version = 4\n[[package]]\nname="fixture"\nversion="9.8.7"\n'
                          '[[package]]\nname = "bark-wallet"\nversion = "1.2.3"\n'
                          'source = "git+https://example.invalid/bark?rev=' + 'ab' * 20 + '#' + 'ab' * 20 + '"\n',
            'rust-toolchain.toml': '[toolchain]\nchannel="1.99.1"\n',
            'boltffi.toml': '', '.cargo/config.toml': '', 'sdk/swift-support/Concurrency.swift': '',
            'scripts/build-sdk.sh': '', 'scripts/ci-build-parallel.py': '', 'sdk/swift/Sources/fixture.swift': '// SDK\n',
            'Package.swift': '// immutable checksum abc123\n',
        }
        for name, content in files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        self.write_provenance()
        origin = Path(directory.name) / 'origin.git'
        subprocess.run(['git', 'init', '--bare', '-q', str(origin)], check=True)
        self.git('init', '-q')
        self.git('add', 'Cargo.toml')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                 'commit', '-qm', 'fixture')
        self.git('remote', 'add', 'origin', str(origin))

    def git(self, *args):
        return subprocess.run(['git', *args], cwd=self.root, check=True, capture_output=True)

    def write_provenance(self):
        (self.sdk / 'provenance.json').write_text(json.dumps({
            'version': '9.8.7', 'profile': 'release', 'archive_sha256': 'abc123',
            'source_sha256': artifact.source_digest(), 'files': artifact.artifacts(),
            'package_sha256': artifact.checksum(self.root / 'Package.swift'),
        }))

    def test_dev_edit_keeps_published_integrity_but_release_check_rejects_it(self):
        (self.root / 'src/lib.rs').write_text('// a development-only edit\n')
        artifact.verify()
        with self.assertRaisesRegex(AssertionError, 'stale'):
            artifact.verify(check_source=True)
        (self.root / 'src/lib.rs').write_text('// fixture\n')
        artifact.verify(check_source=True)
        (self.root / 'scripts/ci-build-parallel.py').write_text('# changed build flag\n')
        with self.assertRaisesRegex(AssertionError, 'stale'):
            artifact.verify(check_source=True)

    def test_committed_sdk_and_manifest_tampering_are_still_rejected(self):
        binding = self.sdk / 'Sources/fixture.swift'
        binding.write_text('// tampered\n')
        with self.assertRaisesRegex(AssertionError, 'SDK files'):
            artifact.verify()
        binding.write_text('// SDK\n')
        (self.root / 'Package.swift').write_text('// tampered manifest\n')
        with self.assertRaisesRegex(AssertionError, 'manifest'):
            artifact.verify()

    def test_remote_release_tag_rejects_stage_before_build_or_writes(self):
        self.git('tag', 'v9.8.7')
        self.git('push', '-q', 'origin', 'refs/tags/v9.8.7')
        self.git('tag', '-d', 'v9.8.7')
        before = (self.root / 'Package.swift').read_bytes()
        with patch.object(artifact, 'check_build', side_effect=AssertionError('build called before tag guard')):
            with self.assertRaisesRegex(RuntimeError, 'already exists'):
                artifact.stage()
        self.assertEqual(before, (self.root / 'Package.swift').read_bytes())

    def test_unreachable_remote_refuses_stage_before_build(self):
        self.git('remote', 'set-url', 'origin', str(self.root / 'missing-origin'))
        with patch.object(artifact, 'check_build', side_effect=AssertionError('build called before remote check')):
            with self.assertRaisesRegex(RuntimeError, 'Cannot check remote release tags'):
                artifact.stage()

    def test_staging_uses_cargo_version_and_archive_ignores_mtime(self):
        generated = self.root / 'dist/apple'
        framework = generated / 'BarkBoltFFI.xcframework'
        framework.mkdir(parents=True)
        binary = framework / 'fixture.a'
        binary.write_bytes(b'unchanged native archive fixture')
        for name in ['FFI', 'Sources']:
            (generated / name).mkdir()
            (generated / name / 'fixture').write_text(name)
        (generated / 'Package.swift').write_text('path: "BarkBoltFFI.xcframework"')
        with patch.object(artifact, 'check_build', return_value=framework):
            os.utime(binary, (1577836800, 1577836800))
            artifact.stage()
            archive = self.root / 'dist/BarkBoltFFI.xcframework.zip'
            first = hashlib.sha256(archive.read_bytes()).hexdigest()
            os.utime(binary, (1735689600, 1735689600))
            artifact.stage()
            self.assertEqual(first, hashlib.sha256(archive.read_bytes()).hexdigest())
        provenance = json.loads((self.sdk / 'provenance.json').read_text())
        self.assertEqual(('9.8.7', '1.2.3', 'ab' * 20),
                         (provenance['version'], provenance['bark'], provenance['bark_revision']))
        self.assertIn('/v9.8.7/', (self.root / 'Package.swift').read_text())


class RunnerTests(unittest.TestCase):
    def test_child_does_not_inherit_authentication_environment(self):
        parent = {'HOME': '/tmp/fixture-user', 'PATH': '/usr/bin', 'TMPDIR': '/tmp',
                  'GH_TOKEN': 'fixture-secret', 'GITHUB_TOKEN': 'fixture-secret',
                  'SSH_AUTH_SOCK': '/tmp/fixture-agent', 'AWS_SECRET_ACCESS_KEY': 'fixture-secret'}
        child = runner.child_environment('ios-id', 'android-id', parent)
        self.assertFalse({'GH_TOKEN', 'GITHUB_TOKEN', 'SSH_AUTH_SOCK', 'AWS_SECRET_ACCESS_KEY'} & child.keys())
        self.assertEqual('/tmp/fixture-user', child['HOME'])
        self.assertEqual('ios-id', child['IOS_DEVICE'])

    def test_fork_approval_policy_fails_closed(self):
        for policy in ['first_time_contributors', 'first_time_contributors_new_to_github', None]:
            with self.assertRaisesRegex(RuntimeError, 'all_external_contributors'):
                runner.require_fork_approval({'approval_policy': policy})
        runner.require_fork_approval({'approval_policy': 'all_external_contributors'})

    def test_dispatch_is_fixed_to_trusted_workflow_and_main(self):
        with patch.object(runner.subprocess, 'run') as invoke:
            runner.dispatch('/fixture/gh', 'bark-bolt-regtest-fixture', {'PATH': '/usr/bin'})
        args = invoke.call_args.args[0]
        self.assertEqual(['/fixture/gh', 'workflow', 'run', 'integration.yml', '--repo',
                          runner.REPOSITORY, '--ref', 'main', '--field',
                          'runner_label=bark-bolt-regtest-fixture'], args)
        self.assertTrue(invoke.call_args.kwargs['check'])


class ParallelCiTests(unittest.TestCase):
    def test_target_matrices_match_pr_and_main_contracts(self):
        self.assertEqual(5, len(parallel_ci.apple_targets(pr_build=False)))
        self.assertEqual(
            ['aarch64-apple-ios', 'aarch64-apple-ios-sim', 'aarch64-apple-darwin'],
            [triple for triple, _, _ in parallel_ci.apple_targets(pr_build=True)],
        )
        self.assertEqual(
            [('arm64', 'aarch64-linux-android'), ('x86_64', 'x86_64-linux-android'), ('armv7', 'armv7-linux-androideabi')],
            parallel_ci.android_targets(pr_build=False),
        )
        self.assertEqual(
            [('arm64', 'aarch64-linux-android'), ('x86_64', 'x86_64-linux-android')],
            parallel_ci.android_targets(pr_build=True),
        )

    def test_slice_overlays_isolate_single_targets_and_disable_desktop_pack(self):
        ios_overlay = parallel_ci.apple_slice_overlay('ios', 'arm64')
        self.assertIn('include_macos = false', ios_overlay)
        self.assertIn('ios_architectures = ["arm64"]', ios_overlay)
        self.assertIn('simulator_architectures = []', ios_overlay)
        mac_overlay = parallel_ci.apple_slice_overlay('macos', 'x86_64')
        self.assertIn('include_macos = true', mac_overlay)
        self.assertIn('macos_architectures = ["x86_64"]', mac_overlay)
        pack_overlay = parallel_ci.android_pack_overlay(pr_build=True)
        self.assertIn('architectures = ["arm64", "x86_64"]', pack_overlay)
        self.assertIn('[targets.android.kotlin.desktop_pack]\nenabled = false', pack_overlay)

    def test_parse_native_static_libs_and_desktop_jni_args(self):
        stderr = (
            'warning: unrelated\n'
            'note: Link against the following native artifacts when linking against this static library.\n'
            '\x1b[1m\x1b[32mnote\x1b[0m: native-static-libs: -lgcc_s -lutil -lrt -lpthread -lm -ldl -lc\x1b[0m\n'
        )
        libs = parallel_ci.parse_native_static_libs(stderr)
        self.assertEqual(['-lgcc_s', '-lutil', '-lrt', '-lpthread', '-lm', '-ldl', '-lc'], libs)
        args = parallel_ci.desktop_jni_linker_args(
            '/out/libbark_bolt_ffi_jni.so',
            '/jni/jni_glue.c',
            '/target/libbark_bolt_ffi.a',
            '/jni',
            '/jdk17',
            libs,
        )
        self.assertIn('-Wl,--whole-archive', args)
        self.assertIn('-Wl,--no-whole-archive', args)
        self.assertIn('-Wl,--no-undefined', args)
        self.assertIn('-Wl,--strip-all', args)
        self.assertIn('-Wl,-rpath,$ORIGIN', args)
        self.assertIn('-I/jdk17/include/linux', args)

    def test_regtest_stack_specs_and_rust_lane_partitioning_are_disjoint(self):
        stacks = parallel_ci.regtest_stack_specs('ci-run-1', 6)
        self.assertEqual(6, len(stacks))
        self.assertEqual(6, len({s['name'] for s in stacks}))
        self.assertEqual(6, len({s['bitcoin_port'] for s in stacks}))
        self.assertEqual(6, len({s['ark_port'] for s in stacks}))
        jsonl = '\n'.join([
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': True}, 'executable': '/t/bark_bolt_ffi-111'}),
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': True}, 'executable': '/t/exit_estimate-222'}),
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': True}, 'executable': '/t/payments-333'}),
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': True}, 'executable': '/t/prepared_board-444'}),
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': True}, 'executable': '/t/prepared_onchain-555'}),
            json.dumps({'reason': 'compiler-artifact', 'profile': {'test': False}, 'executable': '/t/ignored'}),
        ])
        bins = parallel_ci.discover_rust_test_binaries(jsonl)
        lanes = parallel_ci.partition_rust_test_lanes(bins)
        self.assertEqual(3, len(lanes))
        self.assertEqual(sorted(bins), sorted(exe for lane in lanes for exe in lane))

    def test_hardlink_or_copy_replaces_existing_file(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            src = root / 'slice/lib.a'
            dst = root / 'target/lib.a'
            src.parent.mkdir()
            src.write_bytes(b'new-archive')
            dst.parent.mkdir()
            dst.write_bytes(b'old-archive')
            parallel_ci.hardlink_or_copy(src, dst)
            self.assertEqual(b'new-archive', dst.read_bytes())

    def test_app_regtest_skip_setup_omits_setup_everything(self):
        with patch.object(app_regtest, 'run', return_value='') as mock_run, \
             patch.object(app_regtest, 'smoke'), \
             patch.object(app_regtest.App, 'command', return_value={'ok': False, 'error': 'unreachable'}), \
             patch('sys.argv', ['app-regtest.py', '--platform', 'android', '--skip-setup']):
            app_regtest.main()
        called_cmds = [call.args[0] for call in mock_run.call_args_list]
        self.assertFalse(any('setup-everything' in cmd for cmd in called_cmds))

    def test_boot_android_emulator_terminates_process_on_cancel_and_timeout(self):
        import threading

        class FakeProc:
            def __init__(self):
                self.killed = False
                self.waited = False

            def poll(self):
                return None if not self.killed else 0

            def wait(self, timeout=None):
                self.waited = True
                if not self.killed:
                    raise subprocess.TimeoutExpired('emulator', timeout)
                return 0

            def kill(self):
                self.killed = True

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fake_proc = FakeProc()
            cancel = threading.Event()

            seen_avd_envs = []

            def fake_run_cancellable(args, **kwargs):
                if 'create' in args and 'avd' in args:
                    seen_avd_envs.append(('avdmanager', kwargs.get('env', {}).get('ANDROID_AVD_HOME')))
                return subprocess.CompletedProcess(args, 0, stdout='', stderr='')

            def fake_subproc_run(args, **kwargs):
                if 'getprop' in args:
                    cancel.set()
                    return subprocess.CompletedProcess(args, 0, stdout='', stderr='')
                return subprocess.CompletedProcess(args, 0, stdout='', stderr='')

            def fake_popen(args, **kwargs):
                seen_avd_envs.append(('emulator', kwargs.get('env', {}).get('ANDROID_AVD_HOME')))
                return fake_proc

            with patch.object(parallel_ci, 'ROOT', root), \
                 patch.object(parallel_ci, 'run_cancellable', side_effect=fake_run_cancellable), \
                 patch.object(parallel_ci.subprocess, 'run', side_effect=fake_subproc_run), \
                 patch.object(parallel_ci.subprocess, 'Popen', side_effect=fake_popen), \
                 patch.object(parallel_ci.time, 'sleep'):
                proc, _, log_file = parallel_ci.boot_android_emulator(cancel_event=cancel)
            self.assertIsNone(proc)
            self.assertIsNone(log_file)
            self.assertTrue(fake_proc.killed)
            self.assertEqual(2, len(seen_avd_envs))
            self.assertTrue(seen_avd_envs[0][1])
            self.assertEqual(seen_avd_envs[0][1], seen_avd_envs[1][1])

            fake_proc_timeout = FakeProc()
            clock = [0.0]

            def advancing_monotonic():
                clock[0] += 100.0
                return clock[0]

            with patch.object(parallel_ci, 'ROOT', root), \
                 patch.object(parallel_ci, 'run_cancellable', return_value=subprocess.CompletedProcess([], 0, '', '')), \
                 patch.object(parallel_ci.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, stdout='', stderr='')), \
                 patch.object(parallel_ci.subprocess, 'Popen', return_value=fake_proc_timeout), \
                 patch.object(parallel_ci.time, 'monotonic', side_effect=advancing_monotonic), \
                 patch.object(parallel_ci.time, 'sleep'):
                with self.assertRaisesRegex(RuntimeError, 'did not finish booting'):
                    parallel_ci.boot_android_emulator()
            self.assertTrue(fake_proc_timeout.killed)

    def test_terminate_emulator_kills_process_even_when_adb_times_out(self):
        class StubProc:
            def __init__(self):
                self.waits = 0
                self.killed = False

            def poll(self):
                return None if not self.killed else 0

            def wait(self, timeout=None):
                self.waits += 1
                if not self.killed:
                    raise subprocess.TimeoutExpired('emulator', timeout)
                return 0

            def kill(self):
                self.killed = True

        proc = StubProc()
        with patch.object(parallel_ci.subprocess, 'run', side_effect=subprocess.TimeoutExpired('adb', 10)):
            parallel_ci.terminate_emulator(proc, '/usr/bin/adb')
        self.assertGreaterEqual(proc.waits, 1)
        self.assertTrue(proc.killed)

    def test_verify_android_outputs_requires_poms_and_release_apk(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            concrete = [
                'sdk/android/build/outputs/aar/android-release.aar',
                'sdk/android/build/publications/release/pom-default.xml',
                'sdk/jvm/build/libs/bark-bolt-ffi-jvm-linux-x86_64-0.14.0.jar',
                'sdk/jvm/build/publications/jvm/pom-default.xml',
                'sdk/jvm/build/ci-runtime/test-classes.txt',
                'examples/android/build/outputs/apk/debug/android-debug.apk',
                'examples/android/build/outputs/apk/androidTest/debug/android-debug-androidTest.apk',
                'examples/android/build/outputs/apk/release/android-release-unsigned.apk',
                'dist/android/desktopJniLibs/linux-x86_64/libbark_bolt_ffi_jni.so',
            ]
            for rel in concrete:
                path = root / rel
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'ok')
            parallel_ci.verify_android_outputs(root, check_git_clean=False)
            (root / 'sdk/android/build/publications/release/pom-default.xml').unlink()
            with self.assertRaisesRegex(RuntimeError, 'publications/release'):
                parallel_ci.verify_android_outputs(root, check_git_clean=False)
            (root / 'sdk/android/build/publications/release/pom-default.xml').write_bytes(b'ok')
            (root / 'examples/android/build/outputs/apk/release/android-release-unsigned.apk').unlink()
            with self.assertRaisesRegex(RuntimeError, 'apk/release'):
                parallel_ci.verify_android_outputs(root, check_git_clean=False)

    def test_run_cancellable_aborts_running_subprocess_promptly(self):
        import threading
        import time

        cancel = threading.Event()
        timer = threading.Timer(0.15, cancel.set)
        timer.start()
        t0 = time.monotonic()
        try:
            res = parallel_ci.run_cancellable(['sleep', '30'], cancel_event=cancel, timeout=30)
        finally:
            timer.cancel()
        self.assertIsNone(res)
        self.assertLess(time.monotonic() - t0, 5.0)

    def test_terminate_process_group_kills_sigterm_ignoring_descendant(self):
        import time

        with tempfile.TemporaryDirectory() as directory:
            pid_file = Path(directory) / 'child.pid'
            script = (
                f'python3 -c "import os, signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); '
                f'open({str(pid_file)!r}, \'w\').write(str(os.getpid())); time.sleep(30)" & wait'
            )
            proc = subprocess.Popen(['bash', '-c', script], start_new_session=True)
            deadline = time.monotonic() + 5.0
            while not pid_file.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            child_pid = int(pid_file.read_text().strip())
            parallel_ci._terminate_process_group(proc)
            time.sleep(0.1)
            with self.assertRaises(ProcessLookupError):
                os.kill(child_pid, 0)

    def test_collect_regtest_logs_strict_mode_checks_compose_exit_codes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stacks = parallel_ci.regtest_stack_specs('ci-log-test', 2)
            failed = subprocess.CompletedProcess(['docker'], 1, stdout='daemon unavailable\n')
            with patch.object(parallel_ci, 'ROOT', root), \
                 patch.object(parallel_ci.subprocess, 'run', return_value=failed):
                parallel_ci.collect_regtest_logs(stacks, strict=False)
                self.assertIn('daemon unavailable', (root / 'regtest.log').read_text())
                with self.assertRaisesRegex(RuntimeError, 'Failed to collect RegTest logs'):
                    parallel_ci.collect_regtest_logs(stacks, strict=True)


if __name__ == '__main__':
    unittest.main()
