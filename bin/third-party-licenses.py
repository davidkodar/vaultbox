#!/usr/bin/env python3
"""Collect dependency license notices from the locked Cargo source packages."""
import argparse
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def generate(target):
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--locked', '--offline', '--format-version', '1',
        '--filter-platform', target,
    ], cwd=ROOT))
    resolved = {node['id'] for node in metadata['resolve']['nodes']}
    sections = ['Vaultbox third-party notices\n\nCopyright and license terms below belong to their respective owners.\nThis inventory conservatively includes resolved optional/build dependencies.\n']
    for package in sorted(metadata['packages'], key=lambda p: (p['name'], p['version'])):
        if package['id'] not in resolved or package['name'] == 'vaultbox':
            continue
        root = Path(package['manifest_path']).parent
        files = sorted(path for path in root.rglob('*') if path.is_file() and not path.is_symlink() and (
            path.name.lower().startswith(('license', 'licence', 'copying', 'copyright', 'notice'))
            or 'license' in path.name.lower()
            or path.name in ('OFL.txt', 'UFL.txt', 'Hack-Regular.txt')
        ))
        heading = f"\n{'=' * 72}\n{package['name']} {package['version']}\nDeclared license: {package.get('license') or 'see license file'}\nSource: https://crates.io/crates/{package['name']}/{package['version']}\n"
        sections.append(heading)
        if not files:
            # Some crates publish only the SPDX declaration, without a license file.
            # Use the Apache option for dual-licensed MIT OR Apache-2.0 crates.
            if package.get('license') in ('Apache-2.0', 'MIT OR Apache-2.0'):
                sections.append((ROOT / 'packaging/licenses/Apache-2.0.txt').read_text())
            elif package.get('license') == 'CC0-1.0':
                sections.append((ROOT / 'assets/providers/LICENSE.md').read_text())
            else:
                raise ValueError(f"Missing license text for {package['name']} {package['version']}")
        for path in files:
            sections.append(f'\n--- {path.relative_to(root)} ---\n' + path.read_text())
    for relative in ('assets/providers/README.md', 'assets/providers/LICENSE.md'):
        sections.append(f'\n--- {relative} ---\n' + (ROOT / relative).read_text())
    return '\n'.join(sections)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--target', required=True)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(generate(args.target))
