import copy
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('project_metrics', ROOT/'bin/collect-project-metrics.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)


class MetricsTests(unittest.TestCase):
    def snapshot(self):
        return {'captured_at':'2026-11-29T12:00:00+00:00',
                'views':{'count':8,'uniques':3,'days':{'2026-11-28':{'count':8,'uniques':3}}},
                'clones':{'count':4,'uniques':2,'days':{'2026-11-28':{'count':4,'uniques':2}}},
                'releases':[{'tag':'v0.3.0','assets':[{'id':1,'name':'<script>bad</script>','downloads':7}]}],
                'stars':1,'forks':0,'referrers_14_days':[]}

    def test_updates_overlap_without_summing_unique_visitors_or_losing_old_history(self):
        history={'schema':1,'repository':m.REPO,'daily':{'views':{'2026-01-01':{'count':1,'uniques':1}},'clones':{}},'observations':{}}
        snapshot=self.snapshot()
        m.merge(history, snapshot)
        m.merge(history, copy.deepcopy(snapshot))
        self.assertEqual(len(history['observations']),1)
        self.assertEqual(history['daily']['views']['2026-11-28']['count'],8)
        self.assertIn('2026-01-01',history['daily']['views'])
        snapshot=copy.deepcopy(snapshot);snapshot['captured_at']='2026-11-30T12:00:00+00:00';snapshot['views']['days']['2026-11-28']['count']=9
        m.merge(history,snapshot)
        self.assertEqual(len(history['observations']),2)
        self.assertEqual(history['daily']['views']['2026-11-28']['count'],9)

    def test_report_escapes_external_text_and_private_atomic_permissions(self):
        history={'schema':1,'repository':m.REPO,'daily':{'views':{},'clones':{}},'observations':{}}
        rendered=m.report(m.merge(history,self.snapshot()))
        self.assertNotIn('<script>',rendered)
        self.assertIn('&lt;script&gt;',rendered)
        with tempfile.TemporaryDirectory() as directory:
            p=Path(directory)/'history.json';p.write_text('old')
            with patch.object(m.os,'fsync',side_effect=OSError('fixture')):
                with self.assertRaises(OSError):m.atomic_write(p,'new')
            self.assertEqual(p.read_text(),'old')
            m.atomic_write(p,'new')
            self.assertEqual(p.stat().st_mode & 0o777,0o600)

    def test_bad_counters_fail_closed(self):
        for value in (-1,True,'4',None):
            with self.assertRaises(ValueError):m.number(value)
        with self.assertRaises(ValueError):m.merge({'schema':99},self.snapshot())
