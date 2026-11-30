#!/usr/bin/env python3
"""Launch the actual packaged GUI on a private X server with synthetic config."""
import argparse
import ctypes
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time


def stop(process):
    if process is not None and process.poll() is None:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()


def check(build):
    with tempfile.TemporaryDirectory(prefix='vaultbox-flatpak-gui-') as directory:
        root = Path(directory)
        runtime = root / 'runtime'
        runtime.mkdir(mode=0o700)
        read_fd, write_fd = os.pipe()
        server = app = None
        try:
            server = subprocess.Popen(['Xvfb', '-displayfd', str(write_fd), '-screen', '0',
                                       '1280x900x24', '-nolisten', 'tcp', '-ac'],
                                      pass_fds=(write_fd,), start_new_session=True)
            os.close(write_fd)
            with os.fdopen(read_fd) as stream:
                display = ':' + stream.readline().strip()
            if display == ':':
                raise RuntimeError('Private X server did not start')
            environment = dict(os.environ, DISPLAY=display)
            environment.pop('WAYLAND_DISPLAY', None)
            command = ['flatpak', 'build', '--runtime', '--unshare=network',
                       '--nofilesystem=host', '--nosocket=session-bus', '--nosocket=system-bus',
                       '--nosocket=ssh-auth', '--nosocket=wayland', '--socket=x11',
                       '--env=HOME=/run/vaultbox-test', '--env=XDG_CONFIG_HOME=/run/vaultbox-test/config',
                       '--env=XDG_DATA_HOME=/run/vaultbox-test/data',
                       '--env=XDG_CACHE_HOME=/run/vaultbox-test/cache',
                       '--env=XDG_STATE_HOME=/run/vaultbox-test/state',
                       '--env=XDG_RUNTIME_DIR=/run/vaultbox-test/runtime',
                       '--env=LIBGL_ALWAYS_SOFTWARE=1',
                       f'--bind-mount=/run/vaultbox-test={root}', str(build)]
            config = subprocess.check_output(command + ['/app/bin/vaultbox', 'config-example'],
                                             env=environment, text=True)
            config = config.replace('vault_enabled = true', 'vault_enabled = false')
            config = config.replace('backup_enabled = true', 'backup_enabled = false')
            (root / 'fixture.toml').write_text(config)
            with (root / 'output.log').open('w+') as log:
                app = subprocess.Popen(command + ['/app/bin/vaultbox', '--config',
                                                  '/run/vaultbox-test/fixture.toml'],
                                       env=environment, stdout=log, stderr=log,
                                       start_new_session=True)
                xlib = ctypes.CDLL('libX11.so.6')
                xlib.XOpenDisplay.argtypes = [ctypes.c_char_p]
                xlib.XOpenDisplay.restype = ctypes.c_void_p
                xlib.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
                xlib.XDefaultRootWindow.restype = ctypes.c_ulong
                xlib.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                    ctypes.POINTER(ctypes.c_ulong), ctypes.POINTER(ctypes.c_ulong),
                    ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)), ctypes.POINTER(ctypes.c_uint)]
                xlib.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong,
                                          ctypes.POINTER(ctypes.c_char_p)]
                xlib.XFree.argtypes = [ctypes.c_void_p]
                xlib.XCloseDisplay.argtypes = [ctypes.c_void_p]
                connection = xlib.XOpenDisplay(display.encode())
                if not connection:
                    raise RuntimeError('Cannot inspect the private X display')
                try:
                    deadline = time.monotonic() + 30
                    found = False
                    while time.monotonic() < deadline and app.poll() is None:
                        tree_root, parent = ctypes.c_ulong(), ctypes.c_ulong()
                        children = ctypes.POINTER(ctypes.c_ulong)()
                        count = ctypes.c_uint()
                        xlib.XQueryTree(connection, xlib.XDefaultRootWindow(connection),
                                        ctypes.byref(tree_root), ctypes.byref(parent),
                                        ctypes.byref(children), ctypes.byref(count))
                        for index in range(count.value):
                            title = ctypes.c_char_p()
                            if xlib.XFetchName(connection, children[index], ctypes.byref(title)):
                                found |= bool(title.value and b'Vaultbox' in title.value)
                                xlib.XFree(title)
                        xlib.XFree(children)
                        if found:
                            time.sleep(2)
                            break
                        time.sleep(0.1)
                    if not found or app.poll() is not None:
                        log.seek(0)
                        raise RuntimeError('Packaged GUI did not open and remain running:\n' + log.read())
                finally:
                    xlib.XCloseDisplay(connection)
            print('Packaged Vaultbox GUI opened on the isolated display')
        finally:
            stop(app)
            stop(server)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('build', type=Path)
    check(parser.parse_args().build.resolve())
