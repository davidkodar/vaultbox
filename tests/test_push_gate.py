"""The real hook must reject unchecked revisions and propagate preflight failures."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]

class PushGateTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.git('init', '-q')
        self.git('config', 'user.name', 'Fixture')
        self.git('config', 'user.email', 'fixture@example.invalid')
        (self.root / 'Cargo.toml').write_text('[package]\nversion="1.2.3"\n')
        (self.root / 'bin').mkdir()
        script = self.root / 'bin/check-before-push'
        script.write_text('#!/bin/sh\nexit "${FIXTURE_GATE_RESULT:-0}"\n')
        script.chmod(0o755)
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture')
        self.head = self.git('rev-parse', 'HEAD').strip()

    def git(self, *args):
        return subprocess.check_output(['git', *args], cwd=self.root, text=True, stderr=subprocess.PIPE)

    def run_hook(self, ref='refs/heads/main', sha=None, result=0):
        return subprocess.run(['bash', str(ROOT / '.githooks/pre-push')], cwd=self.root,
            input=f'{ref} {sha or self.head} {ref} {"0" * 40}\n', text=True,
            env={**os.environ, 'FIXTURE_GATE_RESULT': str(result)}, capture_output=True)

    def test_failed_preflight_blocks_push(self):
        self.assertEqual(self.run_hook(result=23).returncode, 23)
        self.assertEqual(self.run_hook().returncode, 0)

    def test_dirty_or_wrong_revision_is_rejected(self):
        (self.root / 'uncommitted').write_text('not checked')
        self.assertNotEqual(self.run_hook().returncode, 0)
        self.git('add', '.')
        self.git('commit', '-qm', 'second fixture')
        self.assertNotEqual(self.run_hook().returncode, 0)

    def test_tag_must_match_the_checked_source_version(self):
        self.assertNotEqual(self.run_hook(ref='refs/tags/v1.2.2').returncode, 0)
        self.assertEqual(self.run_hook(ref='refs/tags/v1.2.3').returncode, 0)
