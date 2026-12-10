"""Release packaging uses only allowlisted files and produces deterministic archives."""
import hashlib
import os
import importlib.util
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import json
import html
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('package_release', ROOT / 'bin/package-release.py')
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class PackagingTests(unittest.TestCase):
    @patch("release_info.subprocess.run", return_value=SimpleNamespace(stdout="vaultbox 0.2.0-test (abcdef123456; clean)\n"))
    def test_allowlist_identity_permissions_and_reproducibility(self, run):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'fixture'
            header = bytearray(64)
            header[:6] = b'\x7fELF\x02\x01'
            header[18:20] = (62).to_bytes(2, 'little')
            binary.write_bytes(header)
            notices = root / 'notices.txt'
            notices.write_text('Fixture third-party license notices')
            first = MODULE.package(ROOT, binary, '0.2.0-test', 'x86_64', root / 'first', notices)
            second = MODULE.package(ROOT, binary, '0.2.0-test', 'x86_64', root / 'second', notices)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            checksum = first.with_name(first.name + '.sha256').read_text().split()[0]
            self.assertEqual(checksum, hashlib.sha256(first.read_bytes()).hexdigest())
            with tarfile.open(first) as archive:
                members = archive.getmembers()
                self.assertEqual(len(members), 12)
                self.assertTrue(all(m.isfile() and '..' not in m.name.split('/') for m in members))
                self.assertTrue(all(not m.name.endswith(('config.toml', 'rclone.conf', 'jobs.json')) for m in members))
                self.assertEqual(next(m for m in members if m.name.endswith('/install')).mode, 0o755)
                notice = next(m for m in members if m.name.endswith('/THIRD_PARTY_LICENSES.txt'))
                self.assertEqual(archive.extractfile(notice).read(), notices.read_bytes())
            with self.assertRaises(ValueError):
                MODULE.package(ROOT, binary, '../bad', 'x86_64', root, notices)
            with self.assertRaises(ValueError):
                MODULE.package(ROOT, binary, '0.2.0', 'aarch64', root, notices)

    @patch("release_info.subprocess.run", return_value=SimpleNamespace(stdout="vaultbox 0.2.1 (abcdef123456; clean)\n"))
    def test_missing_notices_refuses_package(self, run):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'fixture'
            header = bytearray(64)
            header[:6] = b'\x7fELF\x02\x01'
            header[18:20] = (62).to_bytes(2, 'little')
            binary.write_bytes(header)
            with self.assertRaises(ValueError):
                MODULE.package(ROOT, binary, '0.2.1', 'x86_64', root / 'out', root / 'missing')
            self.assertEqual(list((root / 'out').glob('*.tar.gz')), [])

    @patch("release_info.subprocess.run")
    def test_package_rejects_mismatched_or_unverifiable_build_identity(self, run):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'fixture'
            header = bytearray(64)
            header[:6] = b'\x7fELF\x02\x01'
            header[18:20] = (62).to_bytes(2, 'little')
            binary.write_bytes(header)
            for identity in ['vaultbox 9.9.9 (abcdef123456; clean)\n',
                             'vaultbox 0.2.1 (abcdef123456; modified source)\n',
                             'vaultbox 0.2.1 (unknown; source archive)\n']:
                run.return_value = SimpleNamespace(stdout=identity)
                with self.assertRaises(ValueError):
                    MODULE.package(ROOT, binary, '0.2.1', 'x86_64', root / 'out', root / 'notices')
            self.assertFalse((root / 'out').exists())

    def test_arch_recipe_builds_every_supported_architecture_natively(self):
        from release_info import MACHINES, Published
        recipe = (ROOT / 'packaging/arch/PKGBUILD').read_text()
        self.assertIn('arch=(' + ' '.join(f"'{a}'" for a in MACHINES) + ')', recipe)
        self.assertNotRegex(recipe, r'(x86_64|aarch64)-unknown-linux-gnu')
        self.assertIn('"$CARCH-unknown-linux-gnu"', recipe)
        # Publishing an aarch64 package changes download copy, not the recipe's architectures.
        record = Published.load(ROOT).record
        record['packages']['aarch64'] = {'sha256': 'b' * 64}
        rendered = Published(record).rendered_files(ROOT)
        self.assertEqual(rendered['packaging/arch/PKGBUILD'], recipe)
        self.assertEqual(rendered['packaging/arch/.SRCINFO'], (ROOT / 'packaging/arch/.SRCINFO').read_text())
        self.assertIn('aarch64) sum=' + 'b' * 64, rendered['README.md'])
        self.assertIn('x86_64 and arm64 (aarch64)', rendered['README.md'])
        # Vaultbox 0.3.x keeps reading exactly one x86_64 package.
        legacy = json.loads(rendered['packaging/published-release.json'])
        self.assertEqual(set(legacy), {'version', 'tag', 'architecture', 'package_revision', 'sha256'})
        self.assertEqual(legacy['architecture'], 'x86_64')

    def test_install_command_picks_the_package_for_this_computer(self):
        from release_info import Published
        record = Published.load(ROOT).record
        version, revision = record['version'], record['package_revision']
        contents = {'x86_64': b'x86 package', 'aarch64': b'arm package'}
        record['packages'] = {a: {'sha256': hashlib.sha256(c).hexdigest()} for a, c in contents.items()}
        command = Published(record).install_command()
        for machine, expected in [('x86_64', 'x86 package'), ('aarch64', 'arm package'), ('riscv64', None)]:
            with tempfile.TemporaryDirectory() as directory:
                bin_dir = Path(directory) / 'bin'; bin_dir.mkdir()
                log = Path(directory) / 'installed'
                stubs = {
                    'uname': f'echo {machine}',
                    # The fake download serves each architecture's own package.
                    'curl': 'f=$(basename "$2"); case "$f" in *x86_64*) printf "x86 package" > "$f";; *) printf "arm package" > "$f";; esac',
                    'sudo': f'shift 2; cat "$1" > {log}',
                }
                for name, body in stubs.items():
                    path = bin_dir / name
                    path.write_text('#!/bin/sh\n' + body + '\n'); path.chmod(0o755)
                env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}")
                result = subprocess.run(['bash', '-c', command], env=env, capture_output=True, text=True)
                if expected is None:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('No Vaultbox package for riscv64', result.stdout)
                    self.assertFalse(log.exists())
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(log.read_text(), expected)
                    self.assertIn(f'vaultbox-{version}-{revision}-{machine}.pkg.tar.zst: OK', result.stdout)

    def test_published_record_drives_readme_website_and_validates_artifact(self):
        from release_info import Published
        release = Published.load(ROOT)
        for name, rendered in release.rendered_files(ROOT).items():
            self.assertEqual((ROOT / name).read_text(), rendered)
        readme = (ROOT / 'README.md').read_text()
        self.assertEqual(release.update_readme(readme), readme)
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory)
            subprocess.run([sys.executable, str(ROOT / 'bin/build-website.py'), str(destination)], check=True, capture_output=True)
            page = (destination / 'index.html').read_text()
            self.assertIn(html.escape(release.install_command()), page)
            self.assertIn(release.release_url, page)
            self.assertNotIn('@@RELEASE_', page)
            artifact = destination / release.filename()
            artifact.write_bytes(b'fixture')
            with self.assertRaises(ValueError): release.verify_artifact(artifact)
            record = json.loads(json.dumps(release.record))
            record['packages']['x86_64']['sha256'] = hashlib.sha256(b'fixture').hexdigest()
            Published(record).verify_artifact(artifact)
            with self.assertRaises(ValueError): Published(dict(record, tag='v9.9.9'))
            with self.assertRaises(ValueError): Published(dict(record, packages={'unknown': {'sha256': 'a' * 64}}))
            with self.assertRaises(ValueError): Published(dict(record, packages={'aarch64': {'sha256': 'a' * 64}}))
            with self.assertRaises(ValueError): Published(dict(record, packages={'x86_64': {'sha256': 'bad'}}))
            wrong = destination / 'wrong-name'; wrong.write_bytes(b'fixture')
            with self.assertRaises(ValueError): Published(record).verify_artifact(wrong)
