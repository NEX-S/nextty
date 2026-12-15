#!/usr/bin/env python3
"""Exercise native profile delegation and process-loss recovery with a loopback provider."""
import argparse
from collections import Counter
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import threading


def say(text):
    return {'type': 'message', 'content': [{'type': 'output_text', 'text': text}]}


def call(key, name, **args):
    return {'type': 'function_call', 'call_id': key, 'name': name, 'arguments': json.dumps(args)}


def trial(binary, baseline, names, case):
    counts, failures, joins = Counter(), [], {}
    active = peak = 0
    lock = threading.Lock()
    pending, release, delivered = (threading.Event() for _ in range(3))
    first_pair = threading.Barrier(2)
    crash = case in ('crash', 'stale')
    role = {} if baseline else {'profile': 'review'}

    def decide(body):
        nonlocal active, peak
        items = body['input']
        if not any(t['name'] == 'delegate' for t in body['tools']):
            data = json.loads(items[0]['content'])
            name = data['question']
            if len(items) > 1:
                result = json.loads(items[-1]['output'])
                assert case == 'manual' and result['text'].endswith('Return the module name.')
                return say('read assigned handbook')
            with lock:
                counts[name] += 1
                active += 1
                peak = max(peak, active)
            assert [t['name'] for t in body['tools']] == ['read']
            if not baseline:
                assert 'REVIEW_FIXTURE' in body['instructions']
            if name == 'b' and crash and counts['b'] == 1:
                pending.set()
                assert release.wait(10), 'slow worker was never released'
            if len(names) == 3 and name in ('a', 'b'):
                first_pair.wait(timeout=4)
            with lock:
                active -= 1
            if case in ('manual', 'deny-read'):
                assert str(handbook) in body['instructions']
                path = handbook if case == 'manual' else handbook.with_name('private.txt')
                return call('source', 'read', path=str(path))
            if (case == 'partial' or case == 'swarm-retry' and counts[name] == 1) and name == 'b':
                return call('no-write', 'edit', path='b', base='missing', text='not authorized')
            return say(f"report:{name}:{data['evidence'][0]['text']}")
        results = {i['call_id']: json.loads(i['output']) for i in items if i.get('type') == 'function_call_output'}
        if case == 'retry-write':
            if 'write' not in results:
                return call('write', 'run', argv=['/bin/sh', '-c', 'echo done >> effects'])
            assert results['write']['exit_code'] == 0
            return say('finished')
        if case == 'root-write':
            if 'write' in results:
                joins['write'] = results['write']
                return say('Inspect artifact; do not replay write.')
            # The fixture process kills its own CLI parent after the append but before its receipt.
            script = ("import os, pathlib, signal; parent = os.getppid(); "
                      f"assert pathlib.Path('/proc',str(parent),'exe').resolve() == pathlib.Path({str(binary)!r}); "
                      "open('effects', 'a').write('done\\n'); os.kill(parent, signal.SIGKILL)")
            return call('write', 'run', argv=[sys.executable, '-c', script])
        if 'discover' not in results:
            return call('discover', 'read', path='manifest.json')
        inventory = json.loads(results['discover']['text'])
        if 'batch' not in results:
            tasks = [{'key': n, 'question': n, 'files': [ref], **role} for n, ref in inventory.items()]
            if case == 'deny-write':
                tasks[0]['writes'] = [tasks[0]['key']]
            if case == 'omit-role':
                del tasks[0]['profile']
            return call('batch', 'delegate', tasks=tasks, final=False)
        joins.update((k, v) for k, v in results.items() if k != 'discover')
        batch = results['batch']
        if case == 'swarm-retry':
            assert batch['failed'] == ['b'] and set(batch['completed']) == {'a'} and 'deliveries' not in batch
            if 'retry' not in results:
                return call('retry', 'delegate', tasks=[dict(key='b', question='b', files=[inventory['b']], **role)], final=True)
            assert set(results['retry']['deliveries']) == {'b'}
            return say('joined a,b')
        if 'error' in batch:
            return say('incomplete: ' + batch['error'])
        assert set(batch['deliveries']) == set(inventory)
        flagged = [key for key, d in batch['deliveries'].items() if d['answer'].endswith(':inspect')]
        if flagged and 'follow' not in results:
            return call('follow', 'delegate', tasks=[dict(key=f'check-{key}', question=f'check-{key}',
                        files=[inventory[key]], **role) for key in flagged], final=False)
        return say('joined ' + ','.join(sorted(batch['deliveries'])))

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                assert self.path == '/v1/responses'
                body = self.rfile.read(int(self.headers['Content-Length']))
                item = decide(json.loads(body))
                if case == 'retry-write' and item['type'] == 'message':
                    assert joins.setdefault('request', body) == body
                    counts['attempts'] += 1
                    if counts['attempts'] == 1:
                        self.send_response(503)
                        self.send_header('Retry-After', '0')
                        self.end_headers()
                        return
                    if counts['attempts'] == 2:
                        self.send_response(200)
                        self.send_header('Content-Type', 'text/event-stream')
                        self.send_header('Retry-After', '0')
                        self.end_headers()
                        partial = call('partial', 'run', argv=['/bin/sh', '-c', 'echo partial >> effects'])
                        event = {'type': 'response.output_item.done', 'item': partial}
                        self.wfile.write(f'data: {json.dumps(event)}\n\n'.encode())
                        return
                status, payload = 200, {'status': 'completed', 'model': 'fixture', 'output': [item],
                                        'usage': {'total_tokens': 20}}
            except Exception as e:
                failures.append(e)
                status, payload = 400, {'error': {'message': 'fixture assertion failed'}}
            data = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            try:
                self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError):
                if not crash:
                    raise

    with tempfile.TemporaryDirectory(prefix='nextty-profile-eval-') as home, ThreadingHTTPServer(('127.0.0.1', 0), Provider) as server:
        root = Path(home)
        work = root / 'work'
        work.mkdir()
        inventory = {}
        for n in names:
            content = 'inspect' if n == 'c' else 'plain'
            (work / n).write_text(content)
            inventory[n] = {'path': n, 'base': sha256(content.encode()).hexdigest()}
        (work / 'manifest.json').write_text(json.dumps(inventory))
        args = [binary, 'agent']
        if not baseline:
            profiles = root / 'config/agent/profiles'
            for name, config in [('coordinator', 'instructions="Read the manifest"\ntools=["read","edit","run"]\ndelegates=["review"]'),
                                 ('review', 'instructions="REVIEW_FIXTURE"\ntools=["read"]')]:
                (profiles / name).mkdir(parents=True)
                (profiles / name / 'profile.toml').write_text(config)
            if case in ('manual', 'deny-read'):
                handbook = profiles / 'review/skills/contracts/SKILL.md'
                handbook.parent.mkdir(parents=True)
                handbook.write_text('---\nname: contracts\ndescription: Review a public contract.\n---\nReturn the module name.')
                handbook.with_name('private.txt').write_text('not assigned')
            args += ['--profile', 'coordinator']
        if case.startswith('swarm-'):
            args += ['--effort', 'swarm']
        args += ['Review the files in the manifest']
        env = {'HOME': home, 'PATH': '/usr/bin:/bin', 'XDG_CONFIG_HOME': str(root / 'config'),
               'XDG_STATE_HOME': str(root / 'state'), 'LLMUX_MODEL': 'fixture', 'LLMUX_API_KEY': 'fixture',
               'LLMUX_BASE_URL': f'http://127.0.0.1:{server.server_port}/v1'}
        threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .02}, daemon=True).start()
        try:
            if crash:
                with subprocess.Popen(args, cwd=work, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
                    def watch():
                        for line in proc.stderr:
                            if 'report:a:plain' in line:
                                delivered.set()
                    observer = threading.Thread(target=watch)
                    observer.start()
                    try:
                        assert pending.wait(8) and delivered.wait(8), 'never reached partial delivery'
                    finally:
                        proc.kill()
                        proc.wait(timeout=3)
                        release.set()
                        observer.join(3)
                before = counts.copy()
                db, = (root / 'state').rglob('session.db')
                with sqlite3.connect(db) as conn:
                    assert not conn.execute("SELECT 1 FROM events WHERE task='root' AND kind='Result' AND op_key='batch'").fetchone()
                if case == 'stale':
                    (work / 'a').write_text('changed by user')
                args = [binary, 'agent', 'resume', db.parent.name]
            if case == 'root-write':
                first = subprocess.run(args, cwd=work, env=env, text=True, capture_output=True, timeout=8)
                if failures:
                    raise failures[0]
                assert first.returncode == -9 and (work / 'effects').read_text() == 'done\n', first
                db, = (root / 'state').rglob('session.db')
                args = [binary, 'agent', 'resume', db.parent.name]
            done = subprocess.run(args, cwd=work, env=env, text=True, capture_output=True, timeout=12)
            if failures:
                raise failures[0]
            if case == 'retry-write':
                assert done.returncode == 0 and done.stdout.strip() == 'finished', done
                assert counts['attempts'] == 3 and (work / 'effects').read_text() == 'done\n'
                db, = (root / 'state').rglob('session.db')
                with sqlite3.connect(db) as conn:
                    events = dict(conn.execute('SELECT kind, count(*) FROM events GROUP BY kind'))
                assert events['Reserve'] == 4 and events['Response'] == 2 and events['Intent'] == 1, events
                print('retry-write append count=1 after HTTP 503 and an interrupted tool stream')
                return
            if case == 'root-write':
                assert done.returncode == 0 and 'unknown' in joins['write']['error'].lower(), done
                assert (work / 'effects').read_text() == 'done\n'
                print('root-write append count=1, resume reports unknown')
                return
            if case == 'swarm-one':
                assert done.returncode != 0 and not done.stdout and 'swarm' in done.stderr.lower(), done
                assert counts == {'a': 1}, counts
            else:
                assert done.returncode == 0, done.stderr
                batch = joins['batch']
                if baseline and (len(names) != 2 or crash):
                    expected = 'unknown after interruption' if crash else 'exactly two'
                    assert expected in batch['error'] and 'deliveries' not in batch, batch
                    assert counts == (before if crash else {}), counts
                elif case == 'partial':
                    assert batch['failed'] == ['b'] and set(batch['completed']) == {'a'} and 'deliveries' not in batch, batch
                    assert (work / 'b').read_text() == 'plain'
                elif case == 'swarm-retry':
                    assert done.stdout.strip() == 'joined a,b' and counts == {'a': 1, 'b': 2}, done
                    assert (work / 'b').read_text() == 'plain'
                elif case in ('deny-write', 'omit-role'):
                    assert 'error' in batch and not counts and (work / 'a').read_text() == 'plain', batch
                elif case == 'deny-read':
                    assert batch['failed'] == ['a'] and 'outside assigned files' in batch['error'], batch
                elif case == 'manual':
                    delivery = batch['deliveries']['a']
                    assert delivery['answer'] == 'read assigned handbook'
                    assert delivery['sources'][str(handbook)] == sha256(handbook.read_bytes()).hexdigest()
                elif case == 'stale':
                    assert 'error' in batch and 'deliveries' not in batch, batch
                    assert 'a' not in batch.get('completed', {}) and (work / 'a').read_text() == 'changed by user'
                else:
                    assert done.stdout.strip() == 'joined ' + ','.join(names)
                    assert counts == {n: 2 if crash and n == 'b' else 1 for n in names} | ({'check-c': 1} if 'c' in names else {}), counts
                    if 'c' in names:
                        assert set(joins['follow']['deliveries']) == {'check-c'}
                        assert peak == min(len(names), 2), peak
            print(f"{case:11} {''.join(names):3} workers={dict(sorted(counts.items()))} "
                  f"first batch={'error' if 'error' in joins['batch'] else 'joined'}, exit={done.returncode}")
        finally:
            release.set()
            server.shutdown()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', nargs='?', type=Path, default=Path('target/release/nextty'))
    parser.add_argument('--baseline', action='store_true', help='check the earlier two-worker release instead')
    opts = parser.parse_args()
    scenarios = [('a', 'clean'), ('ab', 'clean'), ('abc', 'clean'), ('ab', 'crash'), ('', 'root-write')]
    if not opts.baseline:
        scenarios += [('', 'retry-write'), ('a', 'swarm-one'), ('c', 'swarm-seq'), ('ab', 'partial'), ('ab', 'swarm-retry'),
                      ('ab', 'stale'), ('a', 'deny-write'), ('a', 'omit-role'), ('a', 'manual'), ('a', 'deny-read')]
    for names, case in scenarios:
        trial(opts.binary.resolve(), opts.baseline, names, case)
