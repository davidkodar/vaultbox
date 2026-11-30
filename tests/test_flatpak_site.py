import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('flatpak_site', Path(__file__).resolve().parents[1]
                                             / 'bin/assemble-flatpak-site.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class FlatpakSiteTests(unittest.TestCase):
    def archive(self, root, entries):
        archive = root / 'repository.tar.gz'
        with tarfile.open(archive, 'w:gz') as bundle:
            for name, content in entries.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(content)
                bundle.addfile(entry, io.BytesIO(content))
        return archive

    def test_disabled_remote_preserves_website(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / 'published.json').write_text('null')
            (root / 'index.html').write_text('website')
            module.assemble(root, root / 'published.json')
            self.assertEqual((root / 'index.html').read_text(), 'website')
            self.assertFalse((root / 'flatpak').exists())

    def test_traversal_rejected_before_extraction(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = self.archive(root, {'flatpak/../../escape': b'unsafe'})
            with self.assertRaises(ValueError):
                module.extract_repository(archive, root / 'extract')
            self.assertFalse((root / 'escape').exists())

    def test_unsigned_repository_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = self.archive(root, {'flatpak/config': b'config', 'flatpak/summary': b'summary'})
            with self.assertRaisesRegex(ValueError, 'summary.sig'):
                module.extract_repository(archive, root / 'extract')

    def test_symlink_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = root / 'repository.tar.gz'
            with tarfile.open(archive, 'w:gz') as bundle:
                entry = tarfile.TarInfo('flatpak/objects')
                entry.type = tarfile.SYMTYPE
                entry.linkname = '/etc'
                bundle.addfile(entry)
            with self.assertRaises(ValueError):
                module.extract_repository(archive, root / 'extract')

    def test_tampered_download_does_not_modify_site(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / 'index.html').write_text('existing website')
            (root / 'published.json').write_text(module.json.dumps({
                'url': module.URL_PREFIX + 'v0.3.3/flatpak-repository.tar.gz',
                'sha256': '0' * 64,
            }))
            response = io.BytesIO(b'tampered')
            response.url = 'https://release-assets.githubusercontent.com/fixture'
            with patch.object(module.urllib.request, 'urlopen', return_value=response):
                with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                    module.assemble(root, root / 'published.json')
            self.assertEqual((root / 'index.html').read_text(), 'existing website')
            self.assertFalse((root / 'flatpak').exists())

    def test_repository_layout_preserved(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            entries = {f'flatpak/{name}': b'fixture' for name in ('config', 'summary', 'summary.sig')}
            entries['flatpak/vaultbox.flatpakrepo'] = (
                b'[Flatpak Repo]\nUrl=https://davidkodar.github.io/vaultbox/flatpak/\nGPGKey=dGVzdA==\n')
            entries['flatpak/objects/ab/object.filez'] = b'object'
            repo = module.extract_repository(self.archive(root, entries), root / 'extract')
            self.assertEqual((repo / 'objects/ab/object.filez').read_bytes(), b'object')


if __name__ == '__main__':
    unittest.main()
