"""Stage the v0.12.1-alpha.1 Swift SDK from the Apple build of a green, full CI run.

Before this runs, the host checks that the workflow_dispatch run passed every job,
including the apple job's --check-build (which compared all five slices with that
run's Cargo output and checked their deployment targets with otool), that the
Swift-relevant sources are unchanged since the run, and that the downloaded
apple-sdk-app-reports archive matches its Actions digest. This then stages in the
rust:1.99.1-bookworm image, so the written files match a Linux checkout byte for byte:

    docker run --rm -v "$PWD:/repo" -v "$ARTIFACT_DIR:/in:ro" rust:1.99.1-bookworm sh -c \
        'git config --global --add safe.directory /repo &&
         python3 /repo/docs/validation/v0121-alpha1-stage-ci.py /in/apple.zip'
"""
import importlib.util
import json
from pathlib import Path
import plistlib
import shutil
import sys
import tempfile
import zipfile

root = Path('/repo')
spec = importlib.util.spec_from_file_location('artifact', root / 'scripts/swift-artifact.py')
artifact = importlib.util.module_from_spec(spec)
spec.loader.exec_module(artifact)
archive = Path(sys.argv[1])

with tempfile.TemporaryDirectory(prefix='bark-alpha-ci-') as directory:
    extracted = Path(directory)
    with zipfile.ZipFile(archive) as package:
        for name in package.namelist():
            path = Path(name)
            if name.startswith('dist/apple/') and '..' not in path.parts and not name.endswith('/'):
                destination = extracted / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(package.read(name))
    framework = extracted / 'dist/apple/BarkBoltFFI.xcframework'
    info = plistlib.loads((framework / 'Info.plist').read_bytes())
    seen = {(library['SupportedPlatform'], library.get('SupportedPlatformVariant'), arch)
            for library in info['AvailableLibraries'] for arch in library['SupportedArchitectures']}
    assert seen == set(artifact.TARGETS), f'Apple slices differ: {seen ^ set(artifact.TARGETS)}'
    local = root / 'dist/apple'
    if local.exists():
        shutil.rmtree(local)
    shutil.copytree(framework.parent, local)
    framework = local / 'BarkBoltFFI.xcframework'
    artifact.check_build = lambda: framework
    artifact.stage()
    artifact.verify(check_source=True)
print(json.dumps({'xcframework_sha256': artifact.checksum(root / 'dist/BarkBoltFFI.xcframework.zip')}))
