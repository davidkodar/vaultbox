#!/usr/bin/env python3
"""Install a built Vaultbox without truncating a running executable."""
import argparse
import fcntl
import hashlib
import os
from pathlib import Path
import shutil
import stat
import tempfile


def quote_exec(path):
    text = str(path)
    if any(ord(c) < 32 or ord(c) == 127 for c in text):
        raise ValueError('Launcher paths cannot contain control characters')
    escaped = ''.join('%%' if c == '%' else '\\' + c if c in '"`$\\' else c for c in text)
    return '"' + escaped.replace('\\', '\\\\') + '"'


def regular(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_size == 0:
        raise ValueError(f'Expected a nonempty regular file: {path}')


def stage(source, target, mode):
    target.parent.mkdir(parents=True, exist_ok=True)
    if target.is_symlink() or (target.exists() and not target.is_file()):
        raise ValueError(f'Refusing to replace a symlink or non-file: {target}')
    fd, name = tempfile.mkstemp(prefix='.vaultbox-install-', dir=target.parent)
    temporary = Path(name)
    try:
        with os.fdopen(fd, 'wb') as output:
            if isinstance(source, bytes):
                output.write(source)
            else:
                regular(source)
                with source.open('rb') as stream:
                    shutil.copyfileobj(stream, output)
            os.fchmod(output.fileno(), mode)
            output.flush()
            os.fsync(output.fileno())
        return temporary
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def replace(temporary, target):
    os.replace(temporary, target)
    fd = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def digest(path):
    with path.open('rb') as source:
        result = hashlib.sha256()
        for chunk in iter(lambda: source.read(1024 * 1024), b''):
            result.update(chunk)
        return result.digest()


def install_app(binary, home, assets, rollback=False):
    directory = home.absolute() / '.local/bin'
    directory.mkdir(parents=True, exist_ok=True)
    fd = os.open(directory / '.vaultbox-install.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        return install_locked(binary, home, assets, rollback)
    finally:
        os.close(fd)


def install_locked(binary, home, assets, rollback=False):
    home = home.absolute()
    target = home / '.local/bin/vaultbox'
    previous = target.with_name('vaultbox.previous')
    source = previous if rollback else binary
    regular(source)
    if target.is_symlink() or previous.is_symlink():
        raise ValueError('Refusing to replace symlinked executables')
    pending = []
    try:
        # Stage the executable first, but commit it last. Missing assets or staging
        # failures must leave the current executable untouched.
        staged_binary = stage(source, target, 0o755)
        pending.append(staged_binary)
        staged_assets = []
        if not rollback:
            desktop = (assets / 'vaultbox.desktop').read_text()
            if desktop.count('Exec=vaultbox open') != 1:
                raise ValueError('Unexpected launcher template')
            desktop = desktop.replace('Exec=vaultbox open', f'Exec={quote_exec(target)} open')
            for content, destination in [
                (assets / 'vaultbox.svg', home / '.local/share/icons/hicolor/scalable/apps/vaultbox.svg'),
                (desktop.encode(), home / '.local/share/applications/vaultbox.desktop'),
            ]:
                staged = stage(content, destination, 0o644)
                pending.append(staged)
                staged_assets.append((staged, destination))
        staged_previous = None
        same_binary = target.exists() and digest(source) == digest(target)
        if target.exists() and not same_binary:
            staged_previous = stage(target, previous, 0o755)
            pending.append(staged_previous)
        for staged, destination in staged_assets:
            replace(staged, destination)
        if staged_previous:
            replace(staged_previous, previous)
        if not same_binary or stat.S_IMODE(target.stat().st_mode) != 0o755:
            replace(staged_binary, target)
        return target
    finally:
        for temporary in pending:
            temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rollback', action='store_true')
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    try:
        target = install_app(root / 'target/release/vaultbox', Path.home(), root / 'packaging', args.rollback)
    except (OSError, ValueError) as error:
        parser.exit(1, f'Installation failed: {error}\n')
    print(f'Installed {target}')
    print('Running jobs were not stopped. Fully quit and reopen Vaultbox when ready to use this build.')
    print('Settings, credentials, services and remote storage were not changed.')


if __name__ == '__main__':
    main()
