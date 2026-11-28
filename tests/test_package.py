"""Release packaging uses only allowlisted files and produces deterministic archives."""
import hashlib
import importlib.util
from pathlib import Path
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('package_release', ROOT / 'bin/package-release.py')
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class PackagingTests(unittest.TestCase):
    def test_allowlist_identity_permissions_and_reproducibility(self):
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
                self.assertEqual(len(members), 11)
                self.assertTrue(all(m.isfile() and '..' not in m.name.split('/') for m in members))
                self.assertTrue(all(not m.name.endswith(('config.toml', 'rclone.conf', 'jobs.json')) for m in members))
                self.assertEqual(next(m for m in members if m.name.endswith('/install')).mode, 0o755)
                notice = next(m for m in members if m.name.endswith('/THIRD_PARTY_LICENSES.txt'))
                self.assertEqual(archive.extractfile(notice).read(), notices.read_bytes())
            with self.assertRaises(ValueError):
                MODULE.package(ROOT, binary, '../bad', 'x86_64', root, notices)
            with self.assertRaises(ValueError):
                MODULE.package(ROOT, binary, '0.2.0', 'aarch64', root, notices)

    def test_missing_notices_refuses_package(self):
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
