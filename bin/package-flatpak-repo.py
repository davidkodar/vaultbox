#!/usr/bin/env python3
"""Sign a preview repository using an existing dedicated key; prepare Pages assets."""
import argparse
import base64
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tarfile

SIGNING_FINGERPRINT = Path(__file__).resolve().parent.parent / 'packaging/flatpak/signing-key.fingerprint'


def configured_key():
    key = SIGNING_FINGERPRINT.read_text().strip()
    if not re.fullmatch(r'[A-F0-9]{40}|[A-F0-9]{64}', key):
        raise ValueError('Invalid configured signing fingerprint')
    return key


def release_refs(refs):
    app = 'app/io.github.davidkodar.Vaultbox/x86_64/preview'
    locale = 'runtime/io.github.davidkodar.Vaultbox.Locale/x86_64/preview'
    debug = 'runtime/io.github.davidkodar.Vaultbox.Debug/x86_64/preview'
    allowed = {app, locale, debug, 'appstream/x86_64', 'appstream2/x86_64'}
    if app not in refs or set(refs) - allowed:
        raise ValueError('Repository contains missing or unexpected release refs')
    return [ref for ref in (app, locale) if ref in refs], [debug] if debug in refs else []


def package(source, destination, key, keyring):
    if key.upper() != configured_key():
        raise ValueError('Signing key does not match the configured Vaultbox release identity')
    source = source.resolve(strict=True)
    destination = destination.resolve()
    keyring = keyring.resolve(strict=True)
    if not re.fullmatch(r'[A-Fa-f0-9]{40}|[A-Fa-f0-9]{64}', key):
        raise ValueError('Use the full fingerprint of a dedicated signing key')
    if destination.exists() or source in destination.parents:
        raise ValueError('Use a new output directory outside the input repository')
    public = subprocess.check_output(['gpg', '--homedir', str(keyring), '--batch', '--export', key])
    if not public:
        raise ValueError('Signing public key not found')
    destination.mkdir(parents=True)
    repo = destination / 'flatpak'
    shutil.copytree(source, repo)
    sign = [f'--gpg-sign={key}', f'--gpg-homedir={keyring}']
    refs = subprocess.check_output(['ostree', f'--repo={repo}', 'refs'], text=True).splitlines()
    signed, omitted = release_refs(refs)
    for ref in omitted:
        subprocess.run(['ostree', f'--repo={repo}', 'refs', '--delete', ref], check=True)
    for ref in signed:
        kind, app_id, architecture, branch = ref.split('/')
        subprocess.run(['flatpak', 'build-sign', *sign, '--arch=' + architecture,
                        *(['--runtime'] if kind == 'runtime' else []),
                        str(repo), app_id, branch], check=True)
    subprocess.run(['flatpak', 'build-update-repo', *sign, '--prune', '--prune-depth=0',
                    '--title=Vaultbox preview', '--default-branch=preview', str(repo)], check=True)
    (repo / 'vaultbox.flatpakrepo').write_text(
        '[Flatpak Repo]\nTitle=Vaultbox preview\n'
        'Url=https://davidkodar.github.io/vaultbox/flatpak/\n'
        'Homepage=https://davidkodar.github.io/vaultbox/\n'
        'DefaultBranch=preview\nGPGKey=' + base64.b64encode(public).decode('ascii') + '\n')
    # Reject links/special files and enforce a conservative Pages budget.
    total = 0
    for path in repo.rglob('*'):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            raise ValueError('Repository contains a link or special file')
        if path.is_file():
            total += path.stat().st_size
    if total > 850_000_000:
        raise ValueError('Repository exceeds Pages budget')
    archive = destination / 'flatpak-repository.tar.gz'
    with tarfile.open(archive, 'w:gz') as output:
        output.add(repo, arcname='flatpak')
    with archive.open('rb') as source_file:
        digest = hashlib.file_digest(source_file, 'sha256').hexdigest()
    (destination / 'flatpak-repository.tar.gz.sha256').write_text(f'{digest}  {archive.name}\n')
    print(f'Prepared {archive}; SHA-256: {digest}')
    print('Not uploaded or published. Verify a signed fresh install and update before enabling the remote.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('repository', type=Path)
    parser.add_argument('destination', type=Path)
    parser.add_argument('--key', default=configured_key(), help='Must match the configured release fingerprint')
    parser.add_argument('--keyring', type=Path, default=Path.home() / '.local/share/vaultbox-signing')
    args = parser.parse_args()
    package(args.repository, args.destination, args.key, args.keyring)
