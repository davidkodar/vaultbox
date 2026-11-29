#!/usr/bin/env python3
"""Maintainer-only GitHub statistics. No Vaultbox application telemetry."""
import argparse
from datetime import datetime, timezone
import fcntl
import html
import json
import os
from pathlib import Path
import subprocess
import tempfile

REPO = 'davidkodar/vaultbox'


def api(endpoint, paginate=False):
    command = ['gh', 'api', f'repos/{REPO}/{endpoint}'.rstrip('/')]
    if paginate:
        command += ['--paginate', '--slurp']
    result = subprocess.run(command, capture_output=True, text=True, timeout=90,
                            env=dict(os.environ, GH_HOST='github.com', GH_PROMPT_DISABLED='1'))
    if result.returncode:
        raise RuntimeError('GitHub request failed; check network and gh authentication with repository traffic access')
    return json.loads(result.stdout)


def number(value):
    if type(value) is not int or value < 0:
        raise ValueError('Invalid counter in GitHub response')
    return value


def traffic(raw, key):
    result = {'count': number(raw['count']), 'uniques': number(raw['uniques']), 'days': {}}
    for item in raw[key]:
        day = item['timestamp'][:10]
        datetime.strptime(day, '%Y-%m-%d')
        result['days'][day] = {'count': number(item['count']), 'uniques': number(item['uniques'])}
    return result


def collect():
    views = traffic(api('traffic/views'), 'views')
    clones = traffic(api('traffic/clones'), 'clones')
    releases = []
    for page in api('releases?per_page=100', paginate=True):
        for release in page:
            if release['draft']:
                continue
            releases.append({'tag': release['tag_name'], 'prerelease': release['prerelease'],
                             'assets': [{'id': a['id'], 'name': a['name'],
                                         'downloads': number(a['download_count'])}
                                        for a in release['assets']]})
    repo = api('')
    referrers = [{'site': x['referrer'], 'views': number(x['count']), 'uniques': number(x['uniques'])}
                 for x in api('traffic/popular/referrers')]
    return {'captured_at': datetime.now(timezone.utc).isoformat(), 'views': views, 'clones': clones,
            'releases': releases, 'stars': number(repo['stargazers_count']),
            'forks': number(repo['forks_count']), 'referrers_14_days': referrers}


def merge(history, snapshot):
    if history.get('schema') != 1 or history.get('repository') != REPO:
        raise ValueError('Unrecognized metrics history; refusing to overwrite')
    for key in ('views', 'clones'):
        history['daily'][key].update(snapshot[key]['days'])
    # A rerun replaces the same UTC day's observation, never double-counts it.
    history['observations'][snapshot['captured_at'][:10]] = snapshot
    return history


def report(history):
    observations = history['observations']
    latest = observations[max(observations)]
    esc = lambda x: html.escape(str(x))
    def table(headings, rows):
        return '<table><thead><tr>' + ''.join('<th>'+esc(h)+'</th>' for h in headings) + '</tr></thead><tbody>' + ''.join('<tr>'+''.join('<td>'+esc(v)+'</td>' for v in row)+'</tr>' for row in rows) + '</tbody></table>'
    out = '''<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Vaultbox — private project statistics</title>
<style>body{font:16px system-ui;background:#10171c;color:#e8eef2;max-width:1000px;margin:40px auto;padding:0 24px}h1,h2{color:#9fdfd5}p{line-height:1.6}table{border-collapse:collapse;width:100%;margin:20px 0}td,th{text-align:left;padding:10px;border-bottom:1px solid #34434c}th{color:#b4c6d0}small{color:#b4c6d0}</style>
<h1>Vaultbox project statistics</h1><p>Private local report. No app telemetry, visitor identities, cookies or external scripts.</p>'''
    out += '<p>Last successful collection: '+esc(latest['captured_at'])+'</p>'
    out += table(['Metric', 'Latest value'], [
        ['Repository views — GitHub rolling 14-day window', latest['views']['count']],
        ['Unique repository visitors — same window', latest['views']['uniques']],
        ['Clones — same window', latest['clones']['count']],
        ['Unique cloners — same window', latest['clones']['uniques']],
        ['Stars', latest['stars']], ['Forks', latest['forks']]])
    out += '<p>Counts can include development, automation and our own installation tests. Unique cloners and downloads are not installed users. GitHub data can lag; daily uniques must not be summed into a monthly unique-user count.</p><h2>Release asset downloads</h2>'
    out += table(['Release', 'File', 'Cumulative downloads'], [[r['tag'], a['name'], a['downloads']] for r in latest['releases'] for a in r['assets']])
    out += '<h2>Daily repository traffic</h2><p>Missing observations are shown as unavailable, not zero. Older daily data is retained; GitHub only supplies the most recent 14 days.</p>'
    days = sorted(set(history['daily']['views']) | set(history['daily']['clones']), reverse=True)
    rows = []
    for day in days:
        v=history['daily']['views'].get(day, {}); c=history['daily']['clones'].get(day, {})
        rows.append([day, v.get('count','Unavailable'), v.get('uniques','Unavailable'), c.get('count','Unavailable'), c.get('uniques','Unavailable')])
    out += table(['UTC date','Views','Unique visitors that day','Clones','Unique cloners that day'],rows)
    out += '<h2>Referrers — latest rolling 14 days</h2>'
    out += table(['Site','Views','Unique visitors'], [[r['site'],r['views'],r['uniques']] for r in latest['referrers_14_days']])
    out += '<p>Daily release-count observations are retained in history.json. Website visits and button clicks are separate and are not measured by this report.</p></html>'
    return out


def atomic_write(path, content):
    with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as f:
        staged = Path(f.name)
        try:
            f.write(content); f.flush(); os.fsync(f.fileno())
            staged.replace(path)
        finally:
            staged.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, required=True)
    args = parser.parse_args()
    directory = args.directory
    if not directory.is_absolute():
        parser.error('Use an absolute private directory')
    os.umask(0o077)
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    info=directory.lstat()
    if directory.is_symlink() or info.st_uid != os.getuid() or info.st_mode & 0o077:
        parser.error('Metrics directory must be owned by this user, mode 0700, and not a symlink')
    lock=os.open(directory/'collect.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print('A collection is already running.'); return
        path=directory/'history.json'
        if path.is_symlink():
            raise ValueError('Refusing a symlinked history file')
        history=json.loads(path.read_text()) if path.exists() else {'schema':1,'repository':REPO,'daily':{'views':{},'clones':{}},'observations':{}}
        history=merge(history, collect())
        atomic_write(path, json.dumps(history, indent=2)+'\n')
        atomic_write(directory/'index.html',report(history))
        print('Private GitHub metrics and local report updated.')
    finally:
        os.close(lock)


if __name__ == '__main__':
    try:
        main()
    except (RuntimeError, ValueError, KeyError, TypeError, OSError, subprocess.TimeoutExpired) as error:
        # Do not copy tool output, credentials or GitHub response bodies into logs.
        raise SystemExit(f'Metrics collection failed ({type(error).__name__}); previous data is retained. Check GitHub access and private directory permissions.')
