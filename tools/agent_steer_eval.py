#!/usr/bin/env python3
"""Exercise steering and stopping in the real TUI with a loopback Responses provider."""
import argparse
from contextlib import closing, ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread

import latency


GOAL = 'Preserve spaces'
EXTRA = 'Also preserve tabs'


def call(name, **args):
    return dict(type='function_call', name=name, call_id=name, arguments=json.dumps(args))


def trial(binary, wait, stop):
    requests = []
    disconnected = Event()

    class Provider(BaseHTTPRequestHandler):
        timeout = 10

        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path != '/v1/responses':
                self.send_error(404)
                return
            requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length'])))['input'])
            self.send_response(200)
            if len(requests) == 1 and wait == 'stream':
                self.send_header('Content-Type', 'text/event-stream')
                self.end_headers()
                self.wfile.write(b'data: {"type":"response.output_text.delta","delta":"stream-open"}\n\n')
                # The next request can only be served after the client drops this unfinished one.
                if not self.connection.recv(1):
                    disconnected.set()
                return
            if len(requests) == 1:
                if wait == 'screen':
                    snapshot = json.loads(requests[0][0]['content'].split('\n', 2)[1])
                    first = call('terminal_read', pane=snapshot['pane'], source='screen', wait=30)
                else:
                    first = call('monitor', path=str(gate), base='missing')
                output = [first, call('edit', path=str(stale), base='missing', text='obsolete')]
            else:
                output = [dict(type='message', content=[dict(type='output_text', text='steer-done')])]
            reply = json.dumps(dict(status='completed', output=output)).encode()
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(reply)))
            self.end_headers()
            self.wfile.write(reply)

    action = 'stop' if stop else 'steer'
    with TemporaryDirectory(prefix='nextty-steer-') as tmp:
        root = Path(tmp)
        work = root / 'work'
        gate, stale = work / 'gate', work / 'stale'
        for directory in (work, root / 'home', root / 'runtime'):
            directory.mkdir(mode=0o700)
        with HTTPServer(('127.0.0.1', 0), Provider) as server, ExitStack() as cleanup:
            env = dict(PATH='/usr/bin:/bin', SHELL='/bin/bash', TERM='xterm-256color', LANG='C.UTF-8',
                       HOME=str(root / 'home'), XDG_RUNTIME_DIR=str(root / 'runtime'),
                       XDG_CACHE_HOME=str(root / 'cache'), XDG_STATE_HOME=str(root / 'state'),
                       XDG_CONFIG_HOME=str(root / 'config'), LLMUX_MODEL='fixture', LLMUX_API_KEY='fixture',
                       LLMUX_BASE_URL=f'http://127.0.0.1:{server.server_port}/v1')
            thread = Thread(target=server.serve_forever, args=(.02,))
            thread.start()
            cleanup.callback(thread.join)
            cleanup.callback(server.shutdown)
            args = ['new', 'steer', '--tui', '-e', sys.executable, latency.__file__, '--agent-fixture', tmp]
            terminal = latency.OuterTerminal(binary, args, env, work)
            cleanup.callback(terminal.close)
            cleanup.callback(latency.stop_app, terminal.process, binary, 'steer', env)
            terminal.expect(b'fixture-ready')
            terminal.send(b'\x1ba')
            terminal.expect(b'New chat')
            terminal.send((GOAL + '\r').encode())
            terminal.expect({'stream': b'stream-open', 'monitor': b'monitor /', 'screen': b'terminal_read'}[wait])
            terminal.send(b'\x03' if stop else (EXTRA + '\r').encode())
            terminal.expect(b'Stopped;' if stop else b'steer-done')
            if wait == 'stream' and not disconnected.wait(8):
                raise TimeoutError('unfinished stream was not cancelled')
            if stop:
                # Wake any leaked monitor, then round-trip a local command without another turn.
                gate.touch()
                terminal.send(b'/model\r')
                terminal.expect(b'Model: fixture')

        assert not stale.exists(), 'obsolete edit ran'
        assert len(requests) == (1 if stop else 2), (action, wait, len(requests))
        db, = (root / 'state').rglob('session.db')
        with closing(sqlite3.connect(db)) as conn:
            reserved, = conn.execute("SELECT count(*) FROM events WHERE kind='Reserve'").fetchone()
            assert reserved == len(requests), (reserved, len(requests))
            intents = list(conn.execute("SELECT op_key FROM events WHERE kind='Intent' ORDER BY seq"))
            tool = 'terminal_read' if wait == 'screen' else wait
            assert intents == ([] if wait == 'stream' else [(tool,)]), intents
            inputs = list(conn.execute("SELECT seq,body FROM events WHERE kind='Input' ORDER BY seq"))
            assert [json.loads(body)['text'] for _, body in inputs] == ([GOAL] if stop else [GOAL, EXTRA])
            goal = inputs[0][0]
            assert all(json.loads(body)['goal'] == goal for _, body in inputs)
            end, = conn.execute("SELECT op_key,body FROM events WHERE kind='End'")
            assert end[0] == str(inputs[-1][0])
            assert json.loads(end[1]) == dict(goal=goal, status='stopped' if stop else 'answered')
            if wait != 'stream' and not stop:
                receipts = list(conn.execute("SELECT op_key,body FROM events WHERE kind='Result' ORDER BY seq"))
                assert [key for key, _ in receipts] == [tool, 'edit']
                assert json.loads(receipts[-1][1])['not_dispatched'] is True
        if stop:
            resumed = subprocess.run([binary, 'agent', 'resume', db.parent.name], cwd=work, env=env,
                                     text=True, capture_output=True, timeout=5)
            assert resumed.returncode and 'Stopped' in resumed.stderr and not resumed.stdout, resumed
            detached = subprocess.run([binary, 'agent', 'resume', db.parent.name, 'continue'],
                                      cwd=work, env=env, text=True, capture_output=True, timeout=5)
            assert detached.returncode and 'original workspace owner' in detached.stderr, detached
            with closing(sqlite3.connect(db)) as conn:
                assert conn.execute("SELECT count(*) FROM events WHERE kind='Input'").fetchone() == (1,)
        else:
            items = requests[-1]
            users = [i['content'] for i in items if i.get('role') == 'user']
            assert len(users) == 2 and users[0].endswith(GOAL) and users[1].endswith(EXTRA), users
            if wait != 'stream':
                results = [i for i in items if i.get('type') == 'function_call_output']
                assert [i['call_id'] for i in results] == [tool, 'edit'], results
                assert all('error' in json.loads(i['output']) for i in results), results
                assert items[-1].get('role') == 'user', 'steering preceded old tool results'
        print(f'{action} during {wait}: {len(requests)} request(s), no obsolete write')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', nargs='?', type=Path, default=Path('target/release/nextty'))
    binary = parser.parse_args().binary.resolve(strict=True)
    for stop in (True, False):
        for wait in ('monitor', 'stream', 'screen'):
            trial(binary, wait, stop)
