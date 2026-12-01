#!/usr/bin/env python3
"""Prepare an isolated, vendored Flatpak source tree; never copy personal config."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess


def prepare(destination):
    root = Path(__file__).resolve().parent.parent
    destination = destination.resolve()
    if destination.exists():
        raise ValueError('Use a new staging directory; existing files are never removed')
    if destination == root or root in destination.parents:
        raise ValueError('Stage outside the source repository')
    source = destination / 'source'
    source.mkdir(parents=True)
    # Explicit build inputs only, including uncommitted changes under these paths.
    for name in ('Cargo.toml', 'Cargo.lock', 'build.rs', 'LICENSE'):
        shutil.copy2(root / name, source / name)
    for name in ('src', 'assets', 'packaging', 'docs', 'third_party'):
        shutil.copytree(root / name, source / name)
    config = subprocess.check_output(
        ['cargo', 'vendor', '--locked', 'vendor'], cwd=source, text=True)
    (source / '.cargo').mkdir()
    (source / '.cargo/config.toml').write_text(config)
    (source / 'bin').mkdir()
    shutil.copy2(root / 'bin/third-party-licenses.py', source / 'bin/third-party-licenses.py')
    subprocess.run(['python3', str(source / 'bin/third-party-licenses.py'),
                    '--target', 'x86_64-unknown-linux-gnu',
                    '--output', str(source / 'THIRD_PARTY_LICENSES.txt')], check=True)
    subprocess.run(['python3', str(root / 'bin/flatpak-tool-notices.py'),
                    str(source / 'packaging/flatpak/tool-notices')], check=True)
    manifest = json.loads((root / 'packaging/flatpak/io.github.davidkodar.Vaultbox.json').read_text())
    (destination / 'io.github.davidkodar.Vaultbox.json').write_text(json.dumps(manifest, indent=2) + '\n')
    print(destination / 'io.github.davidkodar.Vaultbox.json')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('destination', type=Path)
    args = parser.parse_args()
    prepare(args.destination)
