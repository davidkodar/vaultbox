import datetime
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('audit_dependencies', Path(__file__).parents[1] / 'bin/audit-dependencies.py')
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)

class Policy(unittest.TestCase):
    def report(self):
        return {'vulnerabilities': {'found': False, 'count': 0, 'list': []}, 'warnings': {}}

    def test_maintenance_is_exact_scoped_and_expires(self):
        report = self.report()
        entry = {'advisory': {'id': 'RUSTSEC-2024-0436', 'informational': 'unmaintained'}, 'package': {'name': 'paste', 'version': '1.0.15'}}
        report['warnings']['unmaintained'] = [entry]
        self.assertEqual(audit.evaluate(report, datetime.date(2026, 11, 29)), ['RUSTSEC-2024-0436'])
        with self.assertRaises(ValueError): audit.evaluate(report, datetime.date(2027, 3, 1))
        entry['package']['version'] = '1.0.16'
        with self.assertRaises(ValueError): audit.evaluate(report)

    def test_vulnerabilities_unsound_and_unknown_warnings_fail(self):
        report = self.report()
        self.assertEqual(audit.evaluate(report), [])
        report['vulnerabilities']['found'] = True
        with self.assertRaises(ValueError): audit.evaluate(report)
        report = self.report(); report['warnings']['unsound'] = [{}]
        with self.assertRaises(ValueError): audit.evaluate(report)
        with self.assertRaises(ValueError): audit.evaluate({'error': 'network failed'})

if __name__ == '__main__': unittest.main()
