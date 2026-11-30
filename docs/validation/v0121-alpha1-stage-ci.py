"""Stage the v0.12.1-alpha.1 Swift SDK from the Apple build of a green, full CI run.

Run on macOS from the repository root, with `gh` signed in:

    python3 docs/validation/v0121-alpha1-stage-ci.py <run-id>

Like v0110-stage-ci.py, this reuses the hosted five-slice build that the run's
`--check-build` step compared with its own Cargo output. It does not build locally.
"""
import importlib.util
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import zipfile

root = Path(__file__).resolve().parents[2]
repo = 'smolcars/bark-bolt-ffi'
run_id = sys.argv[1]
spec = importlib.util.spec_from_file_location('artifact', root / 'scripts/swift-artifact.py')
artifact = importlib.util.module_from_spec(spec)
spec.loader.exec_module(artifact)


def gh(*args):
    return subprocess.check_output(['gh', *args], cwd=root)


run = json.loads(gh('run', 'view', run_id, '--repo', repo, '--json', 'headSha,event,status,conclusion,jobs'))
assert run['status'] == 'completed' and run['conclusion'] == 'success', 'Use a green run'
# Pull request runs build only the arm64 Apple slices.
assert run['event'] in ('workflow_dispatch', 'push'), f"{run['event']} runs are not full builds"
assert all(job['conclusion'] == 'success' for job in run['jobs']), run['jobs']
apple = next(job for job in run['jobs'] if job['name'] == 'apple')
for name in ['Run python3 scripts/swift-artifact.py --check-build',
             'Run swift test --package-path tests/swift', 'Test iOS app']:
    assert any(step['name'] == name and step['conclusion'] == 'success' for step in apple['steps']), name
source = run['headSha']
subprocess.run(['git', 'diff', '--exit-code', source, '--', 'src', 'Cargo.toml', 'Cargo.lock',
                'boltffi.toml', 'rust-toolchain.toml', '.cargo/config.toml',
                'scripts/build-sdk.sh', 'sdk/swift-support'], cwd=root, check=True)

listing = json.loads(gh('api', f'repos/{repo}/actions/runs/{run_id}/artifacts'))
entry = next(a for a in listing['artifacts'] if a['name'] == 'apple-sdk-app-reports')
assert not entry['expired'], 'The Apple artifact expired; run CI again'

with tempfile.TemporaryDirectory(prefix='bark-alpha-ci-') as directory:
    archive = Path(directory) / 'apple.zip'
    archive.write_bytes(gh('api', f"repos/{repo}/actions/artifacts/{entry['id']}/zip"))
    actions_sha256 = artifact.checksum(archive)
    assert entry.get('digest') == 'sha256:' + actions_sha256, 'Downloaded Actions artifact digest differs'
    extracted = Path(directory) / 'extracted'
    with zipfile.ZipFile(archive) as package:
        for name in package.namelist():
            path = Path(name)
            if name.startswith('dist/apple/') and '..' not in path.parts and not name.endswith('/'):
                destination = extracted / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(package.read(name))
    framework = extracted / 'dist/apple/BarkBoltFFI.xcframework'
    info = plistlib.loads((framework / 'Info.plist').read_bytes())
    seen = set()
    for library in info['AvailableLibraries']:
        binary = framework / library['LibraryIdentifier'] / library['LibraryPath']
        output = subprocess.check_output(['xcrun', 'otool', '-arch', 'all', '-l', str(binary)], text=True)
        command = ''
        minimums = []
        for line in output.splitlines():
            parts = line.split()
            if len(parts) == 2 and parts[0] == 'cmd':
                command = parts[1]
            if len(parts) == 2 and ((command == 'LC_BUILD_VERSION' and parts[0] == 'minos') or
                (command.startswith('LC_VERSION_MIN_') and parts[0] == 'version')):
                minimums.append(tuple(int(v) for v in parts[1].split('.')))
        limit = (13, 0) if library['SupportedPlatform'] == 'macos' else (16, 0)
        assert minimums and all(value[:2] <= limit for value in minimums)
        for arch in library['SupportedArchitectures']:
            seen.add((library['SupportedPlatform'], library.get('SupportedPlatformVariant'), arch))
    assert seen == set(artifact.TARGETS), f'Apple slices differ: {seen ^ set(artifact.TARGETS)}'
    local = root / 'dist/apple'
    if local.exists():
        shutil.rmtree(local)
    shutil.copytree(framework.parent, local)
    framework = local / 'BarkBoltFFI.xcframework'
    # The hosted check-build step compared all five archives with that run's Cargo outputs.
    # The artifact digest above binds those exact files to the successful run.
    artifact.check_build = lambda: framework
    artifact.stage()
    artifact.verify(check_source=True)
print(json.dumps({'run_id': run_id, 'source': source, 'apple_artifact_id': entry['id'],
                  'actions_artifact_sha256': actions_sha256,
                  'xcframework_sha256': artifact.checksum(root / 'dist/BarkBoltFFI.xcframework.zip')}))
