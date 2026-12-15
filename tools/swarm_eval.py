#!/usr/bin/env python3
"""Check nextty effort and swarm contracts through loopback providers."""
import hashlib
import http.server
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading


def run_contracts(binary):
    errors, requests = [], []

    class Provider(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                requests.append(body)
                assert self.path == endpoint
                if endpoint.endswith('/messages'):
                    assert self.headers['x-api-key'] == env['LLMUX_API_KEY']
                    assert self.headers['anthropic-version'] == '2023-06-01' and 'Authorization' not in self.headers
                else:
                    assert self.headers['Authorization'] == 'Bearer ' + env['LLMUX_API_KEY'] and 'x-api-key' not in self.headers
                status, response = script(body)
            except Exception as exc:
                errors.append(exc)
                status, response = 400, {'error': {'message': 'fixture contract failed'}}
            data = json.dumps(response).encode()
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    def reply(*items):
        return 200, {'status': 'completed', 'model': 'fixture', 'output': items,
                     'usage': {'total_tokens': 32}}

    def call(cid, name, **args):
        return {'type': 'function_call', 'call_id': cid, 'name': name, 'arguments': json.dumps(args)}

    def say(text):
        return reply({'type': 'message', 'content': [{'type': 'output_text', 'text': text}]})

    def run(*args, error=None):
        requests.clear()
        done = subprocess.run([binary, 'agent', *args], env=env, cwd=work,
                              text=True, capture_output=True, timeout=30)
        if errors:
            raise errors[0]
        if error is None:
            assert done.returncode == 0, done.stderr
        else:
            assert done.returncode != 0 and error in done.stderr and not done.stdout, done.stderr
        assert env['LLMUX_API_KEY'] not in done.stderr
        return done.stdout

    def native(body):
        if level == 'auto':
            assert body['thinking'] == {'type': 'adaptive'} and 'output_config' not in body
        else:
            assert body['output_config'] == {'effort': level}
        if reject:
            return 400, {'type': 'error', 'error': {'type': 'invalid_request_error',
                                                   'message': 'fixture rejects adaptive thinking ' + env['LLMUX_API_KEY']}}
        return 200, {'type': 'message', 'role': 'assistant', 'model': 'fixture',
                     'content': [{'type': 'text', 'text': 'accepted'}], 'stop_reason': 'end_turn',
                     'usage': {'input_tokens': 8, 'output_tokens': 3}}

    def required_check():
        nonlocal script
        task = '/check python3 "check file.py"\nWrite result.txt and verify it.'
        run('/check python3 "broken\nTask', error='balanced quotes')
        assert not requests
        (work / 'check file.py').write_text("from pathlib import Path\nassert Path('result.txt').read_bytes() == b'42'")
        before = set(Path(env['XDG_STATE_HOME']).rglob('session.db'))
        script = lambda body: reply(call('pause', 'blocked', reason='Pending decision', need='Choose value'))
        run(task, error='Choose value')
        db, = set(Path(env['XDG_STATE_HOME']).rglob('session.db')) - before
        stages = iter([
            reply(call('wrong', 'edit', path='result.txt', base='missing', text='0')),
            reply(call('other', 'run', argv=['/bin/true'], check=True)),
            say('done'), say('done'),
        ])
        script = lambda body: next(stages)
        run('resume', db.parent.name, 'Use 42', error='Required check missing')
        assert 'check file.py' in requests[-1]['input'][-1]['content']
        assert (work / 'result.txt').read_bytes() == b'0'
        script = lambda body: say('new answer')
        assert run('resume', db.parent.name, 'New question').strip() == 'new answer'
        assert len(requests) == 1

        stages = iter([
            reply(call('read', 'read', path='result.txt')),
            reply(call('fix', 'edit', path='result.txt', base=hashlib.sha256(b'0').hexdigest(), old_text='0', text='42')),
            reply(call('verify', 'run', argv=['python3', 'check file.py'])),
            say('done'),
        ])
        script = lambda body: next(stages)
        assert run(task).strip() == 'done' and len(requests) == 4
        assert (work / 'result.txt').read_bytes() == b'42'
        assert json.loads(requests[-1]['input'][-1]['output'])['exit_code'] == 0

    def continuation(messages):
        # Several restarts, then enough large reads to cross the context threshold repeatedly.
        nonlocal script
        config = Path(env['XDG_CONFIG_HOME']) / 'nextty/config.toml'
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text('agent_auto_compact_tokens = 32_000\n')
        constraints = ['Inspect the importer', 'Never remove tabs', 'Preserve spaces', 'Use UTF-8']
        (work / 'large').write_bytes(b'x' * 32768)
        steps = iter(['blocked', 'blocked'] + ['read'] * 14 + ['blocked', 'answer'])
        seen = []

        def step(body):
            tool = next(steps)
            number = str(len(seen))
            seen.append(tool)
            # Cumulative usage exceeds the old 262,144-unit stop. The active window can still fit.
            tokens = len(json.dumps(body).encode()) // 3
            if tool == 'answer':
                return native(body) if messages else say('accepted')
            args = ({'path': 'large', 'limit': 32768} if tool == 'read'
                    else {'reason': 'Missing decision ' + number, 'need': 'Choose an encoding'})
            if messages:
                return 200, {'type': 'message', 'role': 'assistant', 'stop_reason': 'tool_use',
                             'content': [{'type': 'thinking', 'thinking': 'fixture', 'signature': number},
                                         {'type': 'tool_use', 'id': number, 'name': tool, 'input': args}],
                             'usage': {'input_tokens': tokens - 1, 'output_tokens': 1}}
            return 200, {'status': 'completed', 'usage': {'total_tokens': tokens},
                         'output': [{'type': 'reasoning', 'summary': [], 'encrypted_content': number},
                                    call(number, tool, **args)]}

        script = step
        before = set(Path(env['XDG_STATE_HOME']).rglob('session.db'))
        run(constraints[0], error='Choose an encoding')
        db, = set(Path(env['XDG_STATE_HOME']).rglob('session.db')) - before
        resume = ('resume', db.parent.name)
        run(*resume, error='Missing decision 0')
        assert not requests
        for text in constraints[1:3]:
            run(*resume, text, error='Choose an encoding')
        assert run(*resume, constraints[3]).strip() == 'accepted' and len(requests) == 1
        body = requests[0]
        assert all(text in json.dumps(body) for text in constraints + ['Missing decision 16'])
        items = ([block for message in body['messages'] for block in message['content']]
                 if messages else body['input'])
        # Every retained call must still have the original opaque item and exactly one reply.
        ids = [i.get('id', i.get('call_id')) for i in items if i.get('type') in ('tool_use', 'function_call')]
        assert ids and ids[-1] == '16'
        assert ids == [i.get('signature', i.get('encrypted_content')) for i in items
                       if i.get('type') in ('thinking', 'reasoning')]
        assert ids == [i.get('tool_use_id', i.get('call_id')) for i in items
                       if i.get('type') in ('tool_result', 'function_call_output')]
        conn = sqlite3.connect(db)
        try:
            assert conn.execute("SELECT count(*) FROM events WHERE kind='Window'").fetchone()[0] >= 2
            assert conn.execute("SELECT count(DISTINCT json_extract(body,'$.goal')) FROM events "
                                "WHERE kind IN ('Input','Reserve','Usage','End')").fetchone() == (1,)
            assert list(conn.execute("SELECT json_extract(body,'$.status') FROM events WHERE kind='End' ORDER BY seq")) == [
                ('blocked',), ('blocked',), ('blocked',), ('answered',)]
        finally:
            conn.close()
            config.unlink()

    def limits(messages):
        nonlocal script
        output_key = 'max_tokens' if messages else 'max_output_tokens'
        oversized = {'error': ({'type': 'invalid_request_error', 'message': 'prompt is too long: 500 > 400'}
                               if messages else {'code': 'context_length_exceeded'})}

        def step(body):
            n = len(requests)
            if n <= 2:
                args = {'path': 'large', 'limit': 32768}
                if messages:
                    return 200, {'type': 'message', 'role': 'assistant', 'stop_reason': 'tool_use',
                                 'content': [{'type': 'tool_use', 'id': str(n), 'name': 'read', 'input': args}]}
                return reply(call(str(n), 'read', **args))
            if n == 3:
                return 400, oversized
            if n == 4:
                assert len(json.dumps(body)) < len(json.dumps(requests[2]))
                assert 'Earlier exchanges omitted' in json.dumps(body)
                edit = {'path': 'partial', 'base': 'missing', 'text': 'truncated'}
                if messages:
                    return 200, {'type': 'message', 'role': 'assistant', 'stop_reason': 'max_tokens',
                                 'content': [{'type': 'tool_use', 'id': 'bad', 'name': 'edit', 'input': edit}]}
                return 200, {'status': 'incomplete', 'incomplete_details': {'reason': 'max_output_tokens'},
                             'output': [call('bad', 'edit', **edit)]}
            assert n == 5 and body[output_key] > requests[3][output_key]
            assert body == {**requests[3], output_key: body[output_key]}
            return native(body) if messages else say('accepted')

        script = step
        assert run('Test context and output limits').strip() == 'accepted'
        assert not (work / 'partial').exists()
        script = lambda body: (400, oversized)
        run('Only an irreducible instruction', error='No more history')
        assert len(requests) == 1

    def change(name):
        return f"def compute(n):\n    return n + {names.index(name) + 1}\n"

    def swarm(body):
        assert body.get('reasoning') == wire_effort, 'local swarm must not change the wire effort'
        assert body['include'] == ['reasoning.encrypted_content'] and body['store'] is False
        items = body['input']
        results = {i['call_id']: json.loads(i['output']) for i in items if i.get('type') == 'function_call_output'}
        if 'delegate' not in {t['name'] for t in body['tools']}:
            task = json.loads(items[0]['content'])
            name, = task['writes']
            assert set(t['name'] for t in body['tools']) == {'read', 'edit', 'run'}
            if scenario == 'merge':
                assert 'Implement the assigned module' in body['instructions']
            if not results:
                rendezvous.wait(timeout=8)
                if scenario == 'changed' and name == names[0]:
                    (work / name).write_text('user edit\n')
                return reply(call('child-edit', 'edit', path=name, base=base, old_text=original, text=change(name)))
            assert 'error' not in results['child-edit'], results
            if 'child-run' not in results:
                return reply(call('child-run', 'run', argv=task['check'], check=True))
            if scenario == 'failed-check' and name == names[0]:
                assert results['child-run']['exit_code'] == 3
                return say('I claim my test passed')
            assert results['child-run']['exit_code'] == 0, results
            return say('candidate checked')
        continuation = {'type': 'reasoning', 'id': 'rs_fixture', 'summary': [], 'encrypted_content': 'opaque-fixture'}
        if not results:
            return reply(continuation, *(call('read-' + n, 'read', path=n) for n in names))
        assert items[1:3] == [continuation, call('read-' + names[0], 'read', path=names[0])]
        if 'workers' not in results:
            tasks = []
            for n in names:
                r = results['read-' + n]
                assert r['base'] == base
                check = ['python3', '-I', '-c', f"import runpy; assert runpy.run_path('{n}')['compute'](4) == {5 + names.index(n)}"]
                if scenario == 'failed-check' and n == names[0]:
                    check = ['sh', '-c', 'exit 3']
                tasks.append({'key': n, 'question': f'Implement and verify {n}', 'files': [{'path': n, 'base': r['base']}],
                              'writes': [n], 'check': check})
                if scenario == 'merge':
                    tasks[-1]['profile'] = 'coder'
            return reply(call('workers', 'delegate', tasks=tasks, final=False))
        deliveries = results['workers']
        if scenario in ('changed', 'failed-check'):
            reason = 'stale child result' if scenario == 'changed' else 'assigned child check did not pass'
            assert reason in deliveries['error'] and 'deliveries' not in deliveries, deliveries
            return say('unverified')
        assert 'deliveries' in deliveries, deliveries
        if 'merge-' + names[0] not in results:
            assert all((work / n).read_text() == original for n in names)
            if scenario == 'unmerged':
                return say('these private changes are already integrated')
            edits = []
            for n in names:
                delivery = deliveries['deliveries'][n]
                patch, = delivery['patch']
                assert patch == {'path': n, 'base': base, 'text': change(n)}, patch
                assert delivery['answer'] == 'candidate checked'
                assert delivery['check']['exit_code'] == 0, delivery
                edits.append(call('merge-' + n, 'edit', old_text=original, **patch))
            return reply(*edits)
        assert all((work / n).read_text() == change(n) for n in names)
        if 'integrate' not in results:
            return reply(call('integrate', 'run', argv=['python3', '-I', '-c',
                "import runpy; assert sum(runpy.run_path(n)['compute'](4) for n in ('a.py','b.py')) == 11"], check=True))
        assert results['integrate']['exit_code'] == 0, results
        return say('integrated and checked')

    with tempfile.TemporaryDirectory(prefix='nextty-contracts-') as tmp, http.server.ThreadingHTTPServer(('127.0.0.1', 0), Provider) as server:
        work = Path(tmp) / 'work'
        work.mkdir()
        env = {'HOME': tmp, 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8',
               'XDG_CONFIG_HOME': str(Path(tmp) / 'config'), 'XDG_STATE_HOME': str(Path(tmp) / 'state'),
               'LLMUX_MODEL': 'fixture', 'LLMUX_API_KEY': 'local-fixture-key'}
        origin = f'http://127.0.0.1:{server.server_port}'
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            endpoint, script, reject = '/anthropic/v1/messages', native, False
            env['LLMUX_BASE_URL'] = origin + '/anthropic'
            levels = ('auto', 'low', 'medium', 'high', 'xhigh', 'max')
            for level in levels:
                before = set((Path(tmp) / 'state').rglob('session.db'))
                assert run('--effort', level, 'Reply accepted').strip() == 'accepted' and len(requests) == 1
            last, = set((Path(tmp) / 'state').rglob('session.db')) - before
            env['LLMUX_BASE_URL'] = origin + '/other/v1/messages'
            run('resume', last.parent.name, 'Keep this history private', error='original model endpoint')
            assert not requests
            env['LLMUX_BASE_URL'] = origin + '/anthropic/v1/messages/'
            assert run('resume', last.parent.name, 'Confirm the last effort').strip() == 'accepted' and len(requests) == 1
            level = 'auto'
            continuation(True)
            limits(True)
            script, reject = native, True
            run('--effort', level, 'Rejected route', error='fixture rejects adaptive thinking')
            assert len(requests) == 1
            endpoint, script = '/v1/responses', lambda body: say('solo')
            env['LLMUX_BASE_URL'] = origin + '/v1'
            run('resume', last.parent.name, error='original session API protocol')
            assert not requests
            for level in levels:
                args = () if level == 'auto' else ('--effort', level)
                assert run(*args, 'Reply directly').strip() == 'solo'
                assert len(requests) == 1
                assert requests[0].get('reasoning') == (None if level == 'auto' else {'effort': level})
            continuation(False)
            limits(False)
            required_check()
            script = lambda body: reply(call('wait', 'blocked', reason='missing', need='choice'),
                                        call('write', 'edit', path='unexpected', base='missing', text='bad'))
            run('Ask before writing', error='blocked must be the only call')
            assert not (work / 'unexpected').exists()
            script = lambda body: say('solo')
            for prompt in ('Do not use multiple agents', 'What does swarm mean?', '用多agent实现有必要吗？'):
                assert run(prompt).strip() == 'solo' and len(requests) == 1
            for prompt in ('Use multiple agents to repair both modules', '请用多agent实现这两个模块'):
                run('--effort', 'low', prompt, error='Swarm requested')
                assert all(b['reasoning'] == {'effort': 'low'} for b in requests)
                assert len(requests) == 2
            before = set((Path(tmp) / 'state').rglob('session.db'))
            run('--effort', 'swarm', 'Repair both modules', error='Swarm requested')
            assert len(requests) == 2 and all('reasoning' not in b for b in requests)
            failed, = set((Path(tmp) / 'state').rglob('session.db')) - before
            run('--effort', 'low', 'resume', failed.parent.name, error='Swarm requested')
            assert not requests, 'changing effort must not turn an unfinished swarm into a solo success'
            assert run('resume', failed.parent.name, 'New solo question').strip() == 'solo' and len(requests) == 1
            profile = Path(env['XDG_CONFIG_HOME']) / 'agent/profiles/no-read'
            profile.mkdir(parents=True)
            (profile / 'profile.toml').write_text('instructions="No delegated files"\ntools=[]\n')
            run('--profile', 'no-read', '/check true\nTask', error='requires local run access')
            assert not requests
            run('--profile', 'no-read', '--effort', 'swarm', 'Repair both modules', error='requires a local profile with read')
            assert not requests
            for name, config in [('coder', 'instructions="Implement the assigned module"\ntools=["read","edit","run"]'),
                                 ('team', 'instructions="Integrate both modules"\ntools=["read","edit","run"]\ndelegates=["coder"]')]:
                directory = profile.parent / name
                directory.mkdir()
                (directory / 'profile.toml').write_text(config)
            names = ('a.py', 'b.py')
            original = 'def compute(n):\n    return n\n'
            base = hashlib.sha256(original.encode()).hexdigest()
            script = swarm
            for scenario in ('changed', 'failed-check', 'unmerged', 'merge', 'natural'):
                for name in names:
                    (work / name).write_text(original)
                rendezvous = threading.Barrier(2)
                wire_effort = {'effort': 'high'} if scenario == 'natural' else None
                if scenario in ('natural', 'merge'):
                    args = ('high', '请用多agent实现这两个模块') if wire_effort else ('swarm', 'Implement both modules')
                    profile_args = ('--profile', 'team') if scenario == 'merge' else ()
                    assert run(*profile_args, '--effort', *args).strip() == 'integrated and checked'
                else:
                    run('--effort', 'swarm', 'Implement both modules',
                        error='not integrated' if scenario == 'unmerged' else 'Swarm requested')
                    assert (work / names[0]).read_text() == ('user edit\n' if scenario == 'changed' else original)
                    assert (work / names[1]).read_text() == original
            print('PASS: Messages and Responses effort, rejection without retry, blocked resume, windowing, swarm, '
                  'concurrent isolated edits, stale/failed/unmerged candidates and integrated acceptance.')
        finally:
            server.shutdown()


if __name__ == '__main__':
    run_contracts(Path(__file__).resolve().parents[1] / 'target/release/nextty')
