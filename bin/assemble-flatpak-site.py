#!/usr/bin/env python3
"""Add the pinned Flatpak repository to a Pages build, or fail without deploying."""
import argparse
import base64
import configparser
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import tarfile
import tempfile
import urllib.request

REPO_LIMIT = 850_000_000
SITE_LIMIT = 950_000_000
URL_PREFIX = 'https://github.com/davidkodar/vaultbox/releases/download/'


def extract_repository(archive, destination):
    with tarfile.open(archive, 'r:gz') as bundle:
        members = bundle.getmembers()
        total = 0
        seen = set()
        for entry in members:
            path = PurePosixPath(entry.name)
            if (path.is_absolute() or '..' in path.parts or not path.parts
                    or path.parts[0] != 'flatpak' or '\\' in entry.name
                    or not (entry.isfile() or entry.isdir()) or entry.name in seen):
                raise ValueError('Unsafe or duplicate Flatpak archive entry')
            seen.add(entry.name)
            total += entry.size
            if total > REPO_LIMIT or len(seen) > 100_000:
                raise ValueError('Flatpak repository exceeds Pages size budget')
        # Extract manually: never restore ownership, links or executable permissions.
        for entry in members:
            target = destination / entry.name
            if entry.isdir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                with bundle.extractfile(entry) as source, target.open('xb') as output:
                    shutil.copyfileobj(source, output)
    repo = destination / 'flatpak'
    for name in ('config', 'summary', 'summary.sig', 'vaultbox.flatpakrepo'):
        if not (repo / name).is_file() or not (repo / name).stat().st_size:
            raise ValueError(f'Missing signed repository component: {name}')
    descriptor = configparser.ConfigParser(interpolation=None)
    descriptor.read(repo / 'vaultbox.flatpakrepo')
    section = descriptor['Flatpak Repo']
    if section.get('Url') != 'https://davidkodar.github.io/vaultbox/flatpak/':
        raise ValueError('Flatpak remote URL does not match the hosted repository')
    if not base64.b64decode(section.get('GPGKey', ''), validate=True):
        raise ValueError('Flatpak descriptor must contain a signing public key')
    return repo


def assemble(site, publication):
    published = json.loads(publication.read_text())
    if published is None:
        print('Flatpak remote not enabled; website-only deployment')
        return
    url, digest = published['url'], published['sha256']
    if (not re.fullmatch(re.escape(URL_PREFIX) + r'[^/?#]+/flatpak-repository\.tar\.gz', url)
            or not re.fullmatch(r'[0-9a-f]{64}', digest)):
        raise ValueError('Expected a versioned release asset and SHA-256')
    site = site.resolve(strict=True)
    if (site / 'flatpak').exists():
        raise ValueError('Use a fresh website output directory')
    with tempfile.TemporaryDirectory(prefix='vaultbox-flatpak-site-') as temporary:
        staging = Path(temporary)
        archive = staging / 'repository.tar.gz'
        hashed = hashlib.sha256()
        size = 0
        with urllib.request.urlopen(url, timeout=60) as response, archive.open('wb') as output:
            if not response.url.startswith('https://'):
                raise ValueError('Refusing a non-HTTPS asset redirect')
            while chunk := response.read(1024 * 1024):
                size += len(chunk)
                if size > REPO_LIMIT:
                    raise ValueError('Repository download exceeds Pages size budget')
                hashed.update(chunk)
                output.write(chunk)
        if hashed.hexdigest() != digest:
            raise ValueError('Flatpak repository checksum mismatch')
        repo = extract_repository(archive, staging / 'extracted')
        total = sum(p.stat().st_size for p in site.rglob('*') if p.is_file())
        total += sum(p.stat().st_size for p in repo.rglob('*') if p.is_file())
        if total > SITE_LIMIT:
            raise ValueError('Combined website and Flatpak repository exceed Pages budget')
        shutil.copytree(repo, site / 'flatpak')
    print('Included checksum-pinned Flatpak repository in website deployment')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('site', type=Path)
    parser.add_argument('--publication', type=Path, default=Path(__file__).resolve().parent.parent
                        / 'packaging/flatpak/published.json')
    args = parser.parse_args()
    assemble(args.site, args.publication)
