#!/usr/bin/env python3
"""Package only allowlisted product files; never include local configuration or credentials."""
import argparse
import gzip
import hashlib
import io
from pathlib import Path
import re
import tarfile
import tempfile


def package(root, binary, version, arch, output, notices):
    if not re.fullmatch(r'\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?', version):
        raise ValueError('Use a semantic version, optionally with a prerelease suffix')
    machines = {'x86_64': 62, 'aarch64': 183}
    if arch not in machines:
        raise ValueError('Supported package architectures: x86_64, aarch64')
    with binary.open('rb') as source:
        header = source.read(20)
    if len(header) < 20 or header[:6] != b'\x7fELF\x02\x01' or int.from_bytes(header[18:20], 'little') != machines[arch]:
        raise ValueError('Expected a matching 64-bit little-endian Linux ELF binary')
    name = f'vaultbox-{version}-{arch}-linux'
    entries = {
        'target/release/vaultbox': (binary, 0o755),
        'bin/install-files.py': (root / 'bin/install-files.py', 0o755),
        'packaging/vaultbox.desktop': (root / 'packaging/vaultbox.desktop', 0o644),
        'packaging/vaultbox.svg': (root / 'packaging/vaultbox.svg', 0o644),
        'LICENSE': (root / 'LICENSE', 0o644),
        'THIRD_PARTY_LICENSES.txt': (notices, 0o644),
        'SECURITY.md': (root / 'SECURITY.md', 0o644),
        'docs/INSTALLATION.md': (root / 'docs/INSTALLATION.md', 0o644),
        'docs/COMPUTER_RECOVERY.md': (root / 'docs/COMPUTER_RECOVERY.md', 0o644),
        'install': (b'#!/bin/sh\nset -eu\nexec python3 "$(dirname "$0")/bin/install-files.py" "$@"\n', 0o755),
        'README.txt': (b'''Vaultbox Linux binary package

Verify the accompanying SHA256 checksum before extraction.
Run ./install to install for the current user. No sudo or Rust compiler is needed.
Python 3 is required for installation. See docs/INSTALLATION.md for runtime tools.
Run ./install --rollback to return to the previously installed executable.
Fully quit and reopen Vaultbox after an update; installation leaves running jobs alone.

This dynamically linked Linux binary requires compatible system libraries.
A package built on one Linux distribution is not proof of compatibility with all others.
The recovery guide does not install an OS or automatically apply desktop settings.
''', 0o644),
    }
    output.mkdir(parents=True, exist_ok=True)
    destination = output / f'{name}.tar.gz'
    # Stage atomically; fixed archive metadata makes repeated packaging reproducible.
    with tempfile.NamedTemporaryFile(dir=output, delete=False) as staged:
        temporary = Path(staged.name)
        try:
            with gzip.GzipFile(fileobj=staged, mode='wb', filename='', mtime=0) as gz:
                with tarfile.open(fileobj=gz, mode='w') as archive:
                    for relative, (source, mode) in sorted(entries.items()):
                        if isinstance(source, bytes):
                            data = source
                        else:
                            if source.is_symlink() or not source.is_file():
                                raise ValueError(f'Expected a regular product file: {source}')
                            data = source.read_bytes()
                        info = tarfile.TarInfo(f'{name}/{relative}')
                        info.size, info.mode, info.mtime = len(data), mode, 0
                        info.uid = info.gid = 0
                        info.uname = info.gname = ''
                        archive.addfile(info, io.BytesIO(data))
            staged.flush()
            temporary.replace(destination)
        finally:
            temporary.unlink(missing_ok=True)
    digest = hashlib.sha256(destination.read_bytes()).hexdigest()
    destination.with_name(destination.name + '.sha256').write_text(f'{digest}  {destination.name}\n')
    return destination


def main():
    root = Path(__file__).resolve().parents[1]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=root / 'target/release/vaultbox')
    parser.add_argument('--version', required=True)
    parser.add_argument('--arch', required=True, choices=['x86_64', 'aarch64'])
    parser.add_argument('--output', type=Path, default=root / 'target/packages')
    parser.add_argument('--notices', type=Path, default=root / 'target/THIRD_PARTY_LICENSES.txt')
    args = parser.parse_args()
    try:
        print(package(root, args.binary, args.version, args.arch, args.output, args.notices))
    except (OSError, ValueError) as error:
        parser.exit(1, f'Packaging failed: {error}\n')


if __name__ == '__main__':
    main()
