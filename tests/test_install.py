"""Installer regressions; all installation targets are disposable directories."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock

SPEC = importlib.util.spec_from_file_location('install_files', Path(__file__).resolve().parents[1] / 'bin/install-files.py')
INSTALLER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(INSTALLER)


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.home = self.root / 'home'
        self.binary = self.root / 'built-vaultbox'
        self.binary.write_bytes(b'first build')
        self.assets = self.root / 'assets'
        self.assets.mkdir()
        (self.assets / 'vaultbox.desktop').write_text('[Desktop Entry]\nExec=vaultbox open\n')
        (self.assets / 'vaultbox.svg').write_text('<svg/>')

    def install(self, rollback=False):
        return INSTALLER.install_app(self.binary, self.home, self.assets, rollback)

    def test_upgrade_preserves_open_executable_and_supports_rollback(self):
        target = self.install()
        config = self.home / '.config/vaultbox/config.toml'
        config.parent.mkdir(parents=True)
        config.write_text('private fixture settings')
        with target.open('rb') as running:
            self.binary.write_bytes(b'second build')
            self.install()
            self.assertEqual(running.read(), b'first build')
            self.assertEqual(target.read_bytes(), b'second build')
        self.assertEqual(target.with_name('vaultbox.previous').read_bytes(), b'first build')
        self.install(rollback=True)
        self.assertEqual(target.read_bytes(), b'first build')
        self.assertEqual(target.with_name('vaultbox.previous').read_bytes(), b'second build')
        self.assertEqual(config.read_text(), 'private fixture settings')
        self.assertEqual(target.stat().st_mode & 0o777, 0o755)

    def test_reinstalling_same_build_keeps_rollback_and_executable_identity(self):
        target = self.install()
        self.binary.write_bytes(b'second build')
        self.install()
        inode = target.stat().st_ino
        self.install()
        self.assertEqual(target.stat().st_ino, inode)
        self.assertEqual(target.with_name('vaultbox.previous').read_bytes(), b'first build')

    def test_missing_assets_and_staging_failure_leave_current_binary_intact(self):
        target = self.install()
        self.binary.write_bytes(b'second build')
        (self.assets / 'vaultbox.svg').unlink()
        with self.assertRaises(FileNotFoundError):
            self.install()
        self.assertEqual(target.read_bytes(), b'first build')
        (self.assets / 'vaultbox.svg').write_text('<svg/>')
        original = INSTALLER.stage
        def fail_assets(source, destination, mode):
            if destination.suffix == '.desktop':
                raise OSError('simulated disk full')
            return original(source, destination, mode)
        with mock.patch.object(INSTALLER, 'stage', side_effect=fail_assets):
            with self.assertRaises(OSError):
                self.install()
        self.assertEqual(target.read_bytes(), b'first build')
        self.assertEqual(list(self.home.rglob('.vaultbox-install-*')), [])

    def test_symlink_targets_and_empty_builds_are_rejected(self):
        target = self.home / '.local/bin/vaultbox'
        target.parent.mkdir(parents=True)
        victim = self.root / 'keep'
        victim.write_bytes(b'keep')
        target.symlink_to(victim)
        with self.assertRaises(ValueError):
            self.install()
        self.assertEqual(victim.read_bytes(), b'keep')
        target.unlink()
        self.binary.write_bytes(b'')
        with self.assertRaises(ValueError):
            self.install()
        self.assertFalse(target.exists())

    def test_launcher_quotes_special_paths_and_missing_rollback_is_safe(self):
        self.home = self.root / 'home with $d `ticks` "quotes" %'
        target = self.install()
        desktop = (self.home / '.local/share/applications/vaultbox.desktop').read_text()
        self.assertIn('Exec=' + INSTALLER.quote_exec(target) + ' open', desktop)
        self.assertIn('%%', desktop)
        self.assertIn('\\\\$', desktop)
        with self.assertRaises(ValueError):
            INSTALLER.quote_exec(Path('/home/new\nline'))
        with self.assertRaises(FileNotFoundError):
            self.install(rollback=True)
        self.assertEqual(target.read_bytes(), b'first build')


if __name__ == '__main__':
    unittest.main()
