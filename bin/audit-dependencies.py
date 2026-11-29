#!/usr/bin/env python3
"""Fail closed on RustSec findings except explicitly reviewed maintenance notices."""
import datetime
import json
import subprocess
import sys
import tempfile

# Maintenance notices, not vulnerability exceptions. Re-review after upstream migration.
REVIEW_UNTIL = datetime.date(2027, 2, 28)
MAINTENANCE = {
    'RUSTSEC-2024-0436': ('paste', '1.0.15'),
    'RUSTSEC-2026-0192': ('ttf-parser', '0.25.1'),
    'RUSTSEC-2026-0370': ('zvariant', '5.15.1'),
    'RUSTSEC-2026-0371': ('zbus_names', '4.3.5'),
    'RUSTSEC-2026-0372': ('zvariant_derive', '5.15.1'),
}


def evaluate(report, today=None):
    today = today or datetime.date.today()
    if 'error' in report or not isinstance(report.get('vulnerabilities'), dict):
        raise ValueError('Missing or failed RustSec audit result')
    vulnerabilities = report['vulnerabilities']
    if (type(vulnerabilities.get('found')) is not bool or type(vulnerabilities.get('count')) is not int
            or not isinstance(vulnerabilities.get('list'), list)):
        raise ValueError('Incomplete RustSec vulnerability results')
    if vulnerabilities.get('found') or vulnerabilities.get('count') or vulnerabilities.get('list'):
        raise ValueError('Affected vulnerability found; review the RustSec report')
    if not isinstance(report.get('warnings'), dict):
        raise ValueError('Missing RustSec warning results')
    accepted = []
    for kind, entries in report['warnings'].items():
        for entry in entries:
            advisory, package = entry.get('advisory') or {}, entry.get('package') or {}
            identifier = advisory.get('id')
            if (kind != 'unmaintained' or advisory.get('informational') != 'unmaintained'
                    or MAINTENANCE.get(identifier) != (package.get('name'), package.get('version'))
                    or today > REVIEW_UNTIL):
                raise ValueError(f'Unreviewed or expired advisory: {identifier or kind}')
            accepted.append(identifier)
    return accepted


def main():
    with tempfile.TemporaryDirectory(prefix='vaultbox-rustsec-') as directory:
        result = subprocess.run(['cargo', 'audit', '--json', '--deny', 'warnings', '--db', directory + '/advisory-db'], capture_output=True, text=True)
    # Keep complete evidence in CI logs, including reviewed maintenance warnings.
    print(result.stdout)
    if result.stderr:
        print(result.stderr, file=sys.stderr)
    report = json.loads(result.stdout)
    accepted = evaluate(report)
    if result.returncode not in (0, 1) or (result.returncode and not accepted):
        raise ValueError('RustSec audit did not complete successfully')
    for identifier in accepted:
        print(f'Reviewed maintenance notice: {identifier}; review expires {REVIEW_UNTIL}')
    print('Dependency security policy passed; no vulnerability exceptions.')


if __name__ == '__main__':
    try:
        main()
    except (ValueError, OSError) as error:
        sys.exit(f'Dependency security check failed: {error}')
