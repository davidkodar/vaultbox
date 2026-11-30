import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('flatpak_signing', ROOT / 'bin/package-flatpak-repo.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class FlatpakSigningTests(unittest.TestCase):
    def test_release_signs_language_extension_and_omits_debug(self):
        app = 'app/io.github.davidkodar.Vaultbox/x86_64/preview'
        locale = 'runtime/io.github.davidkodar.Vaultbox.Locale/x86_64/preview'
        debug = 'runtime/io.github.davidkodar.Vaultbox.Debug/x86_64/preview'
        self.assertEqual(module.release_refs([app, locale, debug, 'appstream/x86_64']),
                         ([app, locale], [debug]))
        for refs in ([], [locale], [app, 'app/foreign.App/x86_64/preview']):
            with self.assertRaisesRegex(ValueError, 'unexpected release refs'):
                module.release_refs(refs)

    def test_different_identity_rejected_before_accessing_keyring(self):
        with self.assertRaisesRegex(ValueError, 'does not match'):
            module.package(Path('/nonexistent'), Path('/nonexistent'), '0' * 40,
                           Path('/nonexistent'))

    @unittest.skipUnless(shutil.which('gpg'), 'GnuPG is required to inspect the public key')
    def test_public_key_matches_pinned_identity(self):
        public = ROOT / 'packaging/flatpak/signing-key.asc'
        self.assertTrue(public.read_bytes().startswith(b'-----BEGIN PGP PUBLIC KEY BLOCK-----'))
        self.assertNotIn(b'PRIVATE KEY', public.read_bytes())
        with tempfile.TemporaryDirectory() as keyring:
            result = subprocess.run(['gpg', '--homedir', keyring, '--batch', '--with-colons',
                                     '--with-fingerprint', '--show-keys', str(public)],
                                    check=True, capture_output=True, text=True)
        fingerprints = [line.split(':')[9] for line in result.stdout.splitlines()
                        if line.startswith('fpr:')]
        self.assertEqual(fingerprints[0], module.configured_key())


if __name__ == '__main__':
    unittest.main()
