"""Build identity checks using disposable repositories, never the user's Git config."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class BuildIdentityTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workspace = tempfile.TemporaryDirectory()
        cls.binary = Path(cls.workspace.name) / 'build-identity'
        subprocess.run(['rustc', '--edition=2024', 'build.rs', '-o', cls.binary], check=True)

    @classmethod
    def tearDownClass(cls):
        cls.workspace.cleanup()

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.env = dict(os.environ, HOME=str(self.root), GIT_CONFIG_NOSYSTEM='1',
                        GIT_CONFIG_GLOBAL='/dev/null')

    def git(self, *args):
        return subprocess.check_output(['git', '-C', str(self.root), *args], env=self.env, text=True).strip()

    def identity(self, root=None):
        output = subprocess.check_output([self.binary], env=dict(self.env, CARGO_MANIFEST_DIR=str(root or self.root)), text=True)
        return dict(line.removeprefix('cargo:rustc-env=').split('=', 1)
                    for line in output.splitlines() if line.startswith('cargo:rustc-env='))

    def repository(self):
        self.git('init', '-q')
        (self.root / 'source').write_text('original')
        self.git('add', 'source')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                 '-c', 'commit.gpgsign=false', 'commit', '-qm', 'Fixture')

    def test_clean_modified_and_detached_sources(self):
        self.repository()
        expected = self.git('rev-parse', 'HEAD')[:12]
        self.assertEqual(self.identity(), {'VAULTBOX_REVISION': expected, 'VAULTBOX_SOURCE_STATE': 'clean'})
        (self.root / 'source').write_text('changed')
        self.assertEqual(self.identity()['VAULTBOX_SOURCE_STATE'], 'modified source')
        self.git('checkout', '--', 'source')
        self.git('checkout', '-q', '--detach')
        self.assertEqual(self.identity()['VAULTBOX_REVISION'], expected)
        (self.root / 'new-source').write_text('new')
        self.assertEqual(self.identity()['VAULTBOX_SOURCE_STATE'], 'modified source')

    def test_archive_does_not_inherit_parent_repository_identity(self):
        self.repository()
        archive = self.root / 'archive'
        archive.mkdir()
        self.assertEqual(self.identity(archive), {'VAULTBOX_REVISION': 'unknown', 'VAULTBOX_SOURCE_STATE': 'source archive'})

    def test_without_git_metadata(self):
        self.assertEqual(self.identity()['VAULTBOX_REVISION'], 'unknown')
        self.repository()
        shutil.rmtree(self.root / '.git')
        self.assertEqual(self.identity()['VAULTBOX_SOURCE_STATE'], 'source archive')
