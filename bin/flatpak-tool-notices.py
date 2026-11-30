#!/usr/bin/env python3
"""Collect pinned bundled-tool notices in disposable build staging."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request

GO = ('https://go.dev/dl/go1.27.4.linux-amd64.tar.gz',
      '7226736c2339719cda28fbf3a54d71aa63bcefe376e98cef00034268dab24840')
TOOLS = (
    ('rclone', 'https://github.com/rclone/rclone/archive/refs/tags/v1.76.0.tar.gz',
     '8cb7e5d576fe9a3aef8b1a0785e2ffc6c1953f8ed109f42000b0b86718f6628b',
     'rclone-1.76.0', '.', ('bazil.org/fuse',)),
    ('restic', 'https://github.com/restic/restic/releases/download/v0.19.1/restic-0.19.1.tar.gz',
     'bb9b1a19040744d26d8a79be029d4e6b189c45ccc9d8831d7fe367d3c33df725',
     'restic-0.19.1', './cmd/restic', ('github.com/Backblaze/blazer', 'github.com/anacrolix/fuse')),
)
LIBSECRET = ('https://download.gnome.org/sources/libsecret/0.21/libsecret-0.21.7.tar.xz',
             '6b452e4750590a2b5617adc40026f28d2f4903de15f1250e1d1c40bfd68ed55e')


def download(url, checksum, path):
    with urllib.request.urlopen(url, timeout=120) as response, path.open('wb') as out:
        shutil.copyfileobj(response, out)
    if hashlib.sha256(path.read_bytes()).hexdigest() != checksum:
        raise ValueError(f'Checksum mismatch: {url}')


def collect(destination):
    if destination.exists():
        raise ValueError('Use a new notices directory')
    destination.mkdir(parents=True)
    with tempfile.TemporaryDirectory(prefix='vaultbox-licenses-') as temporary:
        work = Path(temporary)
        archive = work / 'go.tar.gz'
        download(*GO, archive)
        with tarfile.open(archive) as source:
            source.extractall(work, filter='data')
        environment = dict(os.environ, PATH=f'{work}/go/bin:' + os.environ['PATH'],
                           GOPATH=str(work / 'gopath'), GOCACHE=str(work / 'cache'),
                           GOBIN=str(work / 'bin'), GOMAXPROCS='2', GOTOOLCHAIN='local',
                           CGO_ENABLED='0', GOOS='linux', GOARCH='amd64')
        subprocess.run(['go', 'install', 'github.com/google/go-licenses/v2@v2.0.1'],
                       env=environment, check=True)
        shutil.copy2(work / 'go/LICENSE', destination / 'Go-LICENSE')
        for name, url, checksum, folder, package, manual in TOOLS:
            archive = work / f'{name}.tar.gz'
            download(url, checksum, archive)
            with tarfile.open(archive) as source:
                source.extractall(work, filter='data')
            root = work / folder
            output = destination / name
            subprocess.run([str(work / 'bin/go-licenses'), 'save', package,
                            '--ignore=' + ','.join(manual), '--save_path=' + str(output)],
                           cwd=root, env=environment, check=True)
            # These composite BSD/Apache notices confuse the classifier. Preserve
            # their complete source (including per-file notices), never omit them.
            for module in manual:
                metadata = json.loads(subprocess.check_output(
                    ['go', 'list', '-m', '-json', module], cwd=root, env=environment))
                copied = output / module
                shutil.copytree(metadata['Dir'], copied)
                # Go's module cache is read-only; the builder must be able to
                # stage and clean these copied sources without altering it.
                for path in [copied, *copied.rglob('*')]:
                    path.chmod(path.stat().st_mode | 0o200)
            shutil.copy2(Path(__file__).resolve().parents[1] / 'packaging/licenses/Apache-2.0.txt',
                         output / 'Apache-2.0.txt')
            (output / 'SOURCE.txt').write_text(f'{url}\nSHA256: {checksum}\n')
        # LGPL helper corresponding source is shipped alongside the executable.
        download(*LIBSECRET, destination / 'libsecret-0.21.7.tar.xz')
        (destination / 'README.txt').write_text(
            'Bundled tool copyright notices and corresponding libsecret source.\n'
            'Generated from pinned upstream source releases with go-licenses v2.0.1.\n'
            'The rclone/restic manifests pin the separately distributed upstream binaries.\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('destination', type=Path)
    collect(parser.parse_args().destination.resolve())
