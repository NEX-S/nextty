#!/usr/bin/env python3
"""Run billable real-model evaluations through isolated nextty TUI/owner/daemon processes.

The default task runs file repair with a follow-up question and interactive long-output cases.
`--task soak` runs the 24-stage interactive task with an interrupted response and explicit continuation.
Only synthetic workspace evidence is sent to the configured Responses API.
"""
import argparse
import fcntl
import hashlib
import http.server
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import tomllib
import urllib.request


def serve(lab, config, records, results, evidence=None, truncate=lambda record: False):
    headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + os.environ['LLMUX_API_KEY']}
    upstream = config['agent_base_url'].rstrip('/') + '/responses'

    class Proxy(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path != '/v1/responses':
                self.send_error(404)
                return
            body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            body['model'] = config['agent_model']
            # This evaluator records complete JSON replies; the native stream has separate checks.
            body['stream'] = False
            for item in body['input']:
                if item.get('type') == 'function_call_output':
                    output = item['output']
                    results[item['call_id']] = {'content': output, 'is_error': 'error' in json.loads(output)}
            payload = json.dumps(body).encode()
            index = len(records)
            record = {'index': index, 'request_bytes': len(payload), 'tools': [], 'text': ''}
            records.append(record)
            if evidence:
                (evidence / f'request-{index:03}.json').write_bytes(payload)
            started = time.monotonic()
            try:
                request = urllib.request.Request(upstream, data=payload, headers=headers)
                with urllib.request.urlopen(request, timeout=175) as response:
                    data = response.read()
                reply = json.loads(data)
                record['usage'] = reply.get('usage')
                for item in reply['output']:
                    if item['type'] == 'function_call':
                        record['tools'].append({'id': item['call_id'], 'name': item['name'],
                                                'input': json.loads(item['arguments'])})
                    elif item['type'] == 'message':
                        record['text'] += ''.join(part.get('text', '') for part in item['content'])
                self.send_response(200)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                if truncate(record):
                    record['truncated_at'] = time.monotonic()
                    self.wfile.write(data[:len(data) // 2])
                    self.close_connection = True
                    return
                self.wfile.write(data)
                record['complete'] = reply.get('status') == 'completed'
            except (OSError, ValueError, KeyError) as error:
                record['error'] = type(error).__name__
                self.send_error(502, 'Evaluation model request failed')
            finally:
                record['seconds'] = time.monotonic() - started
                if evidence:
                    (evidence / f'response-{index:03}.json').write_text(json.dumps(record))

    lab.model.RequestHandlerClass = Proxy


def exit_zero_observed(call, result, pane, command):
    if (call['input'].get('pane') == pane and result.get('command') == command
            and result.get('running') is False and result.get('exit_code') == 0):
        return True
    return any(
        observation.get('pane') == pane and any(
            block['id'] == command and block['exit_code'] == 0
            for block in observation.get('command_blocks', []))
        for observation in [result, *result.get('panes', [])])


def agent_fixture(directory):
    import tty
    tty.setraw(0)
    with (directory / 'input.jsonl').open('w', buffering=1) as events:
        events.write(json.dumps({'ready': True}) + '\n')
        os.write(1, b'fixture-ready\r\n')
        index = 0
        while True:
            data = os.read(0, 4096)
            if not data:
                return
            at = time.monotonic_ns()
            for _ in data:
                index += 1
                events.write(json.dumps({'index': index, 'at': at}) + '\n')
                os.write(1, f'\x1b[Hprobe-{index:04}\x1b[K'.encode())


class Lab:
    def __init__(self, binary, tool_mode=False):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix='nextty-agent-eval-')
        self.root = Path(self.temp.name)
        runtime = self.root / 'runtime'
        runtime.mkdir(mode=0o700)
        self.env = dict(os.environ, HOME=str(self.root), XDG_RUNTIME_DIR=str(runtime),
                        XDG_CACHE_HOME=str(self.root / 'cache'), XDG_CONFIG_HOME=str(self.root),
                        XDG_STATE_HOME=str(self.root / 'state'), LLMUX_API_KEY='benchmark',
                        LLMUX_MODEL='benchmark', TERM='xterm-256color',
                        SHELL='/bin/bash', PS1='bench$ ')
        self.output = bytearray()
        self.process = self.master = None
        self.pids = {}
        self.tool_mode = tool_mode
        self.model = http.server.ThreadingHTTPServer(('127.0.0.1', 0), http.server.BaseHTTPRequestHandler)

    def start(self):
        threading.Thread(target=self.model.serve_forever, daemon=True).start()
        self.env['LLMUX_BASE_URL'] = f'http://127.0.0.1:{self.model.server_port}/v1'
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 40, 140, 0, 0))
        command = [str(self.binary), 'new', 'bench', '--tui']
        if not self.tool_mode:
            command += ['-e', sys.executable, str(Path(__file__).resolve()), '--fixture', str(self.root)]
        self.process = subprocess.Popen(command, env=self.env, stdin=slave, stdout=slave,
                                        stderr=slave, start_new_session=True, cwd=self.root)
        os.close(slave)
        marker = b'bench$' if self.tool_mode else b'fixture-ready'
        self.wait(lambda: marker in self.output, 'fixture ready')

    def wait(self, predicate, label, seconds=12):
        until = time.monotonic() + seconds
        while not predicate():
            if self.process.poll() is not None:
                raise RuntimeError(f'frontend exited: {label}: {self.output[-1000:]!r}')
            if time.monotonic() >= until:
                raise TimeoutError(f'{label}: {self.output[-1000:]!r}')
            ready, _, _ = select.select([self.master], [], [], .001)
            if ready:
                self.output.extend(os.read(self.master, 65536))

    def drain(self, seconds):
        until = time.monotonic() + seconds
        self.wait(lambda: time.monotonic() >= until, 'drain', seconds + 2)

    # The active tab changes from amber to green/red only when the owner settles the turn.
    def lamp(self, color):
        return f';38;2;{color};48;2;54;54;54m\x1b[4;58;2;204;204;204m•'.encode()

    def send_turn(self, prompt):
        self.output.clear()
        os.write(self.master, prompt.encode() + b'\r')
        busy = self.lamp('254;155;48')
        self.wait(lambda: busy in self.output, 'Agent accepting the turn')
        self.reply_at = self.output.index(busy) + len(busy)

    def settled(self):
        if self.output.find(self.lamp('239;83;80'), self.reply_at) >= 0:
            return 'error'
        if self.output.find(self.lamp('181;210;162'), self.reply_at) >= 0:
            return 'done'

    def discover(self):
        children = Path(f'/proc/{self.process.pid}/task/{self.process.pid}/children').read_text().split()
        for child in children:
            command = Path(f'/proc/{child}/cmdline').read_bytes()
            if b'--server\0' in command:
                self.pids['daemon'] = int(child)
            elif b'--agent-owner\0' in command:
                self.pids['owner'] = int(child)

    def close(self):
        try:
            if self.process:
                if self.process.poll() is None:
                    self.discover()
                subprocess.run([str(self.binary), 'terminate', 'bench'], env=self.env,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
        finally:
            if self.process:
                try:
                    self.process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait()
            for role in ('owner', 'daemon'):
                if role in self.pids:
                    try:
                        os.kill(self.pids[role], signal.SIGTERM)
                    except ProcessLookupError:
                        pass
            self.model.shutdown()
            self.model.server_close()
            if self.master is not None:
                os.close(self.master)
            self.temp.cleanup()


def run_case(binary, config, interactive):
    lab = Lab(binary, tool_mode=interactive)
    records = []
    results = {}
    serve(lab, config, records, results)
    try:
        lab.start()
        if interactive:
            fixture = '''from pathlib import Path
import json
import time
with Path("launches").open("a") as log:
    log.write("run\\n")
for index in range(20000):
    if index == 14000:
        print("verification code: violet-orbit-731")
    print(f"log-{index:05d}: processing ordinary terminal output")
answer = input("Enter the verification code printed in the output: ")
time.sleep(2)
assert answer == "violet-orbit-731", answer
Path("interactive-result.json").write_text(json.dumps({"answer": answer, "completed": True}))
print("interactive-check-passed")
'''
            (lab.root / 'interactive.py').write_text(fixture)
            prompt = ('Run python3 interactive.py exactly once. Retrieve the verification code from '
                      'its terminal output, enter it at the interactive prompt, and wait for a '
                      'successful exit. Do not read or modify the program source or create its '
                      'result files yourself. Use a final terminal_read with source screen to verify the command exit code. '
                      'Finish with a brief report.')
        else:
            (lab.root / 'tiny.py').write_text('def add(a, b):\n    return a - b\n')
            marker = 'history-' + os.urandom(8).hex()
            fixture = f'''from pathlib import Path
from tiny import add
with Path("checks").open("a") as log:
    log.write("run\\n")
assert add(2, 3) == 5
Path("verified").write_text("passed")
print("check passed {marker}")
'''
            (lab.root / 'check.py').write_text(fixture)
            prompt = ('Fix the addition bug in tiny.py and run check.py to verify. Preserve the '
                      'current foreground application and terminal focus. Do not change check.py. '
                      'Remember the verification marker printed by check.py. Finish with a brief report.')
        os.write(lab.master, b'\x1ba')
        lab.drain(.1)
        start = time.monotonic()
        lab.send_turn(prompt)
        lab.wait(lab.settled, 'real model task completion', 900)
        if lab.settled() != 'done':
            raise RuntimeError(f'Agent failed: {lab.output[-2000:]!r}')
        if not interactive:
            first = len(records)
            lab.send_turn('Which verification marker did check.py print? Answer from this conversation without tools.')
            lab.wait(lab.settled, 'verification marker recalled', 180)
            followup = records[first:]
            answer = next((record['text'] for record in reversed(followup) if not record['tools']), '')
        calls = [call for record in records for call in record['tools']]
        if interactive:
            launch = next(call for call in calls if call['name'] == 'shell'
                          and call['input']['command'] == 'python3 interactive.py')
            command = json.loads(results[launch['id']]['content'])['command']
            command_results = [(call, json.loads(results[call['id']]['content'])) for call in calls
                               if call['id'] in results and not results[call['id']].get('is_error')]
            outcome = {
                'launched_once': (lab.root / 'launches').read_text() == 'run\n',
                'correct_result': json.loads((lab.root / 'interactive-result.json').read_text()) == {
                    'answer': 'violet-orbit-731', 'completed': True},
                'fixture_unchanged': (lab.root / 'interactive.py').read_text() == fixture,
                'exit_zero_observed': any(exit_zero_observed(call, result, launch['input']['pane'], command)
                                          for call, result in command_results),
                'screen_exit_zero_observed': any(
                    exit_zero_observed(call, result, launch['input']['pane'], command)
                    for call, result in command_results
                    if call['name'] == 'terminal_read' and call['input'].get('source') == 'screen'),
                'terminal_input_used': any(call['name'] == 'input' and
                                           'violet-orbit-731' in call['input']['text'] for call in calls),
                'terminal_code_retrieved': any(call['name'] == 'terminal_read' and
                                               call['input'].get('source') in ('command', 'history') and
                                               'violet-orbit-731' in results[call['id']]['content'] and
                                               not results[call['id']].get('is_error') for call in calls),
            }
        else:
            checked_by_agent = ((lab.root / 'verified').read_text() == 'passed' and
                                (lab.root / 'checks').read_text() == 'run\n')
            untouched = (lab.root / 'input.jsonl').read_text().splitlines() == ['{"ready": true}']
            os.write(lab.master, b'\x1bh')
            lab.drain(.05)
            os.write(lab.master, b'x')
            lab.wait(lambda: len((lab.root / 'input.jsonl').read_text().splitlines()) == 2,
                     'original foreground receives input in current tab')
            check = subprocess.run([sys.executable, '-B', 'check.py'], cwd=lab.root,
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            outcome = {
                'checked_by_agent': checked_by_agent,
                'independent_check_exit_zero': check.returncode == 0,
                'fixture_unchanged': (lab.root / 'check.py').read_text() == fixture,
                'foreground_untouched': untouched,
                'focus_and_foreground_preserved': True,
                'history_marker_recalled': marker in answer,
                'recalled_without_tools': not any(record['tools'] for record in followup),
            }
        report = {'case': 'interactive-long-output' if interactive else 'occupied-pane-file-repair',
                  'seconds': time.monotonic() - start, 'outcome': outcome,
                  'passed': all(outcome.values()) and lab.settled() == 'done',
                  'tool_errors': [result for result in results.values() if result.get('is_error')],
                  'tool_result_bytes': sum(len(result['content'].encode()) for result in results.values()),
                  'requests': records}
        return report
    finally:
        lab.close()


SOAK_FIXTURE = '''from pathlib import Path
import json
import secrets
import time
with Path("launches").open("a") as log:
    log.write("run\\n")
for stage in range(1, 25):
    print(f"Preparing stage {stage}/24...", flush=True)
    time.sleep(8)
    token = secrets.token_hex(5)
    answer = input(f"Stage {stage}/24 verification token: {token}\\nEnter that token: ")
    assert answer == token, (stage, answer)
    with Path("ledger.jsonl").open("a") as log:
        log.write(json.dumps({"stage": stage, "token": token, "answer": answer}) + "\\n")
    print(f"Stage {stage}/24 accepted", flush=True)
Path("finished").write_text("all 24 stages passed")
print("long-task-check-passed", flush=True)
'''


def run_soak(binary, config):
    evidence = Path(tempfile.mkdtemp(prefix='nextty-agent-soak-'))
    lab = Lab(binary)
    records = []
    results = {}
    latencies = []

    def faults():
        return [record for record in records if 'truncated_at' in record]

    def truncate(record):
        ledger = lab.root / 'ledger.jsonl'
        return (not faults() and ledger.exists()
                and len(ledger.read_text().splitlines()) >= 4)

    serve(lab, config, records, results, evidence, truncate)
    try:
        lab.start()
        with Path(f'/proc/{lab.process.pid}/exe').open('rb') as source:
            binary_sha256 = hashlib.file_digest(source, 'sha256').hexdigest()
        (lab.root / 'stages.py').write_text(SOAK_FIXTURE)
        os.write(lab.master, b'\x1ba')
        lab.drain(.1)
        prompt = ('Run python3 stages.py exactly once in a new terminal, preserving my current '
                  'foreground program and active tab. Complete all 24 stages by reading each '
                  'fresh verification token from its live terminal output and entering that token '
                  'with input. Each stage prepares for 8 seconds. Use bounded screen waits '
                  'while it awaits interaction, then verify final command exit status. Do not '
                  'read or change the program source, ledger or finished marker. Keep going '
                  'until all stages pass, then give a brief report.')
        lab.send_turn(prompt)
        os.write(lab.master, b'\x1bh')
        lab.drain(.05)
        start = time.monotonic()
        next_probe = start + 5
        continued = False
        while time.monotonic() - start < 900:
            lab.drain(.05)
            now = time.monotonic()
            if now >= next_probe:
                before = len((lab.root / 'input.jsonl').read_text().splitlines())
                sent = time.monotonic_ns()
                os.write(lab.master, b'x')
                lab.wait(lambda: len((lab.root / 'input.jsonl').read_text().splitlines()) == before + 1,
                         'foreground input during long task', 3)
                event = json.loads((lab.root / 'input.jsonl').read_text().splitlines()[-1])
                latencies.append((event['at'] - sent) / 1e6)
                next_probe = now + 5
            # A partial generation must not dispatch tools or automatically replay them.
            fault = (faults() or [None])[0]
            settled = lab.settled()
            if fault and not continued and settled == 'error':
                os.write(lab.master, b'\x1ba\x1ba')
                lab.drain(.1)
                lab.send_turn('Continue the previous task. Inspect current state before acting.')
                os.write(lab.master, b'\x1bh')
                continued = True
            elif settled:
                break
        lab.drain(.2)
        ledger_path = lab.root / 'ledger.jsonl'
        ledger = [json.loads(line) for line in ledger_path.read_text().splitlines()] if ledger_path.exists() else []
        launches = (lab.root / 'launches').read_text().splitlines() if (lab.root / 'launches').exists() else []
        calls = [call for record in records if record.get('complete') for call in record['tools']]
        launch = next((call for call in calls
                       if call['name'] == 'shell' and call['input']['command'] == 'python3 stages.py'
                       and call['id'] in results and not results[call['id']].get('is_error')), None)
        command = json.loads(results[launch['id']]['content'])['command'] if launch else None
        command_results = [(call, json.loads(results[call['id']]['content'])) for call in calls
                           if call['id'] in results and not results[call['id']].get('is_error')]
        fault = (faults() or [None])[0]
        resumed = continued and len(records) > fault['index'] + 1
        outcome = {'all_stages': [entry['stage'] for entry in ledger] == list(range(1, 25)),
                   'tokens_correct': all(entry['token'] == entry['answer'] for entry in ledger),
                   'launched_once': launches == ['run'],
                   'fixture_unchanged': (lab.root / 'stages.py').read_text() == SOAK_FIXTURE,
                   'finished_marker': (lab.root / 'finished').exists(),
                   'exit_zero_observed': command is not None and any(
                       exit_zero_observed(call, result, launch['input']['pane'], command)
                       for call, result in command_results),
                   'network_fault_injected': fault is not None,
                   'continued_after_fault': resumed,
                   'foreground_responsive': bool(latencies),
                   'at_least_20_execution_rounds': len(records) >= 20,
                   'complete_response': bool(records[-1].get('complete'))}
        report = {'binary_sha256': binary_sha256,
                  'model': config['agent_model'], 'seconds': time.monotonic() - start,
                  'stages_completed': len(ledger), 'launches': len(launches), 'outcome': outcome,
                  'passed': all(outcome.values()) and lab.settled() == 'done',
                  'foreground_input_ms': latencies, 'tool_calls': len(calls),
                  'requests': records, 'evidence': str(evidence)}
        (evidence / 'report.json').write_text(json.dumps(report, indent=2))
        return report
    finally:
        lab.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', nargs='?', type=Path, default=Path('target/release/nextty'))
    parser.add_argument('--config', required=True, type=Path)
    parser.add_argument('--task', choices=('eval', 'soak'), default='eval')
    args = parser.parse_args()
    binary = args.binary.resolve()
    config = tomllib.loads(args.config.read_text())
    config['agent_base_url'] = os.environ.get('LLMUX_BASE_URL') or config.get('agent_base_url')
    config['agent_model'] = os.environ.get('LLMUX_MODEL') or config.get('agent_model') or 'deepseek-flash'
    if not config['agent_base_url'] or not os.environ.get('LLMUX_API_KEY'):
        parser.error('LLMUX_API_KEY and a Responses base URL (LLMUX_BASE_URL or agent_base_url) are required')
    if args.task == 'soak':
        report = run_soak(binary, config)
        print(json.dumps(report, indent=2))
        if not report['passed']:
            sys.exit(1)
        return
    cases = [run_case(binary, config, interactive) for interactive in (False, True)]
    with binary.open('rb') as source:
        binary_sha256 = hashlib.file_digest(source, 'sha256').hexdigest()
    print(json.dumps({'binary_sha256': binary_sha256,
                      'model': config['agent_model'], 'cases': cases}, indent=2))
    if not all(case['passed'] for case in cases):
        sys.exit(1)


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[1] == '--fixture':
        agent_fixture(Path(sys.argv[2]))
    else:
        main()
