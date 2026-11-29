#!/usr/bin/env python3
"""Build the public static website using only explicitly approved repo assets."""
import argparse
import html
from pathlib import Path
from release_info import Published
import shutil

root = Path(__file__).resolve().parent.parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('destination', type=Path)
args = parser.parse_args()
destination = args.destination.resolve()
if destination == root or root in destination.parents and destination.parts[len(root.parts)] != '_site':
    parser.error('Use a temporary output directory or _site inside the checkout')
destination.mkdir(parents=True, exist_ok=True)
release = Published.load(root)
page = (root / 'website/index.html').read_text()
for marker, value in {'INSTALL_COMMAND': release.install_command(), 'RELEASE_URL': release.release_url,
                      'RELEASE_VERSION': release.version, 'RELEASE_ARCH': release.arch}.items():
    page = page.replace('@@' + marker + '@@', html.escape(value))
(destination / 'index.html').write_text(page)
for name in ('style.css', 'app.js'):
    shutil.copy2(root / 'website' / name, destination / name)
shutil.copytree(root / 'docs/images', destination / 'images', dirs_exist_ok=True)
(destination / 'assets').mkdir(exist_ok=True)
shutil.copy2(root / 'packaging/vaultbox.svg', destination / 'assets/vaultbox.svg')
shutil.copytree(root / 'assets/providers', destination / 'assets/providers', dirs_exist_ok=True)
(destination / '.nojekyll').touch()
print(f'Built Vaultbox website: {destination}')
