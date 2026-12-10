"""Release identity and public download rendering, separate from source version."""
import hashlib
import json
import re
import subprocess
import tomllib

REPOSITORY = 'https://github.com/davidkodar/vaultbox'
VERSION = r'\d+\.\d+\.\d+(?:-[A-Za-z0-9.-]+)?'
MACHINES = {'x86_64': 62, 'aarch64': 183}


def validate_version(version):
    if not re.fullmatch(VERSION, version):
        raise ValueError('Use a semantic version, optionally with a prerelease suffix')


def verify_binary(binary, version, arch):
    validate_version(version)
    if arch not in MACHINES:
        raise ValueError('Supported package architectures: x86_64, aarch64')
    if binary.is_symlink() or not binary.is_file():
        raise ValueError('Expected a regular executable')
    with binary.open('rb') as source:
        header = source.read(20)
    if len(header) < 20 or header[:6] != b'\x7fELF\x02\x01' or int.from_bytes(header[18:20], 'little') != MACHINES[arch]:
        raise ValueError('Expected a matching 64-bit little-endian Linux ELF binary')
    try:
        result = subprocess.run([str(binary.resolve()), '--version'], capture_output=True, text=True, timeout=10, check=True)
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError('Cannot verify executable identity; package on a compatible native runner') from error
    identity = re.fullmatch(r'vaultbox (' + VERSION + r') \(([0-9a-f]{12,40}); clean\)\n?', result.stdout)
    if not identity or identity[1] != version:
        raise ValueError('Executable must report the requested version and a clean source revision')
    return {'version': version, 'architecture': arch, 'revision': identity[2],
            'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest()}


class Published:
    """The last published release, for every architecture it has a package for.

    `packaging/published-releases.json` is the record. Vaultbox 0.4.0 and later
    read it for their update check; `packaging/published-release.json` keeps the
    old single-architecture shape (x86_64) that Vaultbox 0.3.x reads, and is
    generated from the record so the two never disagree.
    """
    RECORD = 'packaging/published-releases.json'
    LEGACY = 'packaging/published-release.json'

    def __init__(self, record):
        if not {'version', 'tag', 'package_revision', 'packages'} <= set(record):
            raise ValueError('Unexpected published release fields')
        validate_version(record['version'])
        if not re.fullmatch(r'\d+\.\d+\.\d+', record['version']):
            raise ValueError('Published Arch package versions must use numeric major.minor.patch')
        if record['tag'] != 'v' + record['version']:
            raise ValueError('Release tag disagrees with release identity')
        if type(record['package_revision']) is not int or record['package_revision'] < 1:
            raise ValueError('Invalid package revision')
        packages = record['packages']
        if not isinstance(packages, dict) or not packages or not set(packages) <= set(MACHINES):
            raise ValueError('Release architecture disagrees with release identity')
        if 'x86_64' not in packages:
            raise ValueError('Vaultbox 0.3.x only reads the x86_64 package; it must be published')
        for package in packages.values():
            if not re.fullmatch('[0-9a-f]{64}', package.get('sha256', '')):
                raise ValueError('Expected a SHA256 digest')
        self.record = json.loads(json.dumps(record))

    @classmethod
    def load(cls, root):
        return cls(json.loads((root / cls.RECORD).read_text()))

    @property
    def version(self): return self.record['version']
    @property
    def arches(self): return [a for a in MACHINES if a in self.record['packages']]
    @property
    def arch(self):
        names = {'x86_64': 'x86_64', 'aarch64': 'arm64 (aarch64)'}
        return ' and '.join(names[a] for a in self.arches)

    def sha256(self, arch): return self.record['packages'][arch]['sha256']
    def filename(self, arch='x86_64'):
        return f"vaultbox-{self.version}-{self.record['package_revision']}-{arch}.pkg.tar.zst"
    @property
    def release_url(self): return f"{REPOSITORY}/releases/tag/{self.record['tag']}"
    def download_url(self, arch='x86_64'):
        return f"{REPOSITORY}/releases/download/{self.record['tag']}/{self.filename(arch)}"

    def legacy_record(self):
        """The single-architecture file Vaultbox 0.3.x reads, in its exact old shape."""
        return {'version': self.version, 'tag': self.record['tag'], 'architecture': 'x86_64',
                'package_revision': self.record['package_revision'], 'sha256': self.sha256('x86_64')}

    def verify_artifact(self, path):
        for arch in self.arches:
            if path.name == self.filename(arch):
                if hashlib.sha256(path.read_bytes()).hexdigest() == self.sha256(arch):
                    return
                break
        raise ValueError('Published artifact name or checksum disagrees with release record')

    def install_command(self):
        """One command for every published architecture: it picks the package for this computer."""
        cases = ' '.join(f"{a}) sum={self.sha256(a)};;" for a in self.arches)
        stem = f"vaultbox-{self.version}-{self.record['package_revision']}"
        base = f"{REPOSITORY}/releases/download/{self.record['tag']}"
        return ("(vaultbox_tmp=$(mktemp -d) && trap 'rm -rf \"$vaultbox_tmp\"' EXIT && cd \"$vaultbox_tmp\""
                f" && arch=$(uname -m) && case $arch in {cases} *) echo \"No Vaultbox package for $arch\"; exit 1;; esac"
                f" && file={stem}-$arch.pkg.tar.zst && curl -fLO {base}/$file"
                " && echo \"$sum  $file\" | sha256sum -c - && sudo pacman -U ./$file)")

    def readme_block(self):
        return f'''<!-- published-release:start -->
**Arch Linux, Omarchy and CachyOS · {self.arch}**

Copy this line into your terminal to install the **{self.version} preview**:

```sh
{self.install_command()}
```

It picks the package for your computer, checks the download before installing,
and pacman shows the package and required dependencies for confirmation. Then
open **Vaultbox** from your app launcher.

[Installation options and upgrades](docs/INSTALLATION.md)
<!-- published-release:end -->'''

    def update_readme(self, text):
        pattern = r'<!-- published-release:start -->.*?<!-- published-release:end -->'
        if len(re.findall(pattern, text, re.S)) != 1:
            raise ValueError('Expected exactly one published-release block')
        return re.sub(pattern, lambda _: self.readme_block(), text, flags=re.S)

    def rendered_files(self, root):
        def replace(text, pattern, value):
            result, count = re.subn(pattern, lambda _: value, text, flags=re.M)
            if count != 1:
                raise ValueError('Expected one release metadata field: ' + pattern)
            return result
        # Source recipes follow the source version; download links follow the last published artifact.
        # The recipe builds every supported architecture natively (makepkg's $CARCH), so the
        # published record's architecture only selects the download link, never the recipe.
        source_version = tomllib.loads((root / 'Cargo.toml').read_text())['package']['version']
        validate_version(source_version)
        recipe = (root / 'packaging/arch/PKGBUILD').read_text()
        for pattern, value in [(r'^pkgver=.*$', 'pkgver=' + source_version),
                               (r'^pkgrel=.*$', 'pkgrel=' + str(self.record['package_revision'])),
                               (r"^arch=.*$", 'arch=(' + ' '.join(f"'{a}'" for a in MACHINES) + ')')]:
            recipe = replace(recipe, pattern, value)
        srcinfo = (root / 'packaging/arch/.SRCINFO').read_text()
        for field, value in [('pkgver', source_version), ('pkgrel', str(self.record['package_revision'])),
                             ('source', f"git+{REPOSITORY}.git#tag=v{source_version}")]:
            srcinfo = replace(srcinfo, r'^\t' + field + r' = .*$', '\t' + field + ' = ' + value)
        arches = ''.join(f'\tarch = {a}\n' for a in MACHINES)
        srcinfo, count = re.subn(r'(?:^\tarch = .*\n)+', lambda _: arches, srcinfo, flags=re.M)
        if count != 1:
            raise ValueError('Expected one block of .SRCINFO arch fields')
        installation = (root / 'docs/INSTALLATION.md').read_text()
        installation = replace(installation, r'^sudo pacman -U \./vaultbox-\S+$', 'sudo pacman -U ./' + self.filename())
        return {self.LEGACY: json.dumps(self.legacy_record(), indent=2) + '\n',
                'README.md': self.update_readme((root / 'README.md').read_text()),
                'packaging/arch/PKGBUILD': recipe, 'packaging/arch/.SRCINFO': srcinfo,
                'docs/INSTALLATION.md': installation}
