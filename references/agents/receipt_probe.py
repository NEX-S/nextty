"""Measure nextty's CLI acceptance and request growth without a model account."""
from contextlib import closing, contextmanager
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import sqlite3
from statistics import median
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
import time

BINARY = Path(__file__).resolve().parents[2] / "target/release/nextty"
ACCEPTANCE = ["/bin/sh", "-c", 'test "$(cat out)" = 42']


def answer(text):
    return {"type": "message", "content": [{"type": "output_text", "text": text}]}


def call(tool, **args):
    return {"type": "function_call", "name": tool, "arguments": json.dumps(args)}


def request_tail(result):
    return call("read", path="report", offset=result["bytes"] - 128, limit=128)


def report_status(result):
    return answer(next(line for line in reversed(result["text"].splitlines()) if line.startswith("status=")))


@contextmanager
def fixture(script, *, compact, capture=None):
    requests = []
    errors = []

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            index = len(requests)
            requests.append(raw if capture is None else capture(index, raw))
            if self.path != "/v1/responses" or index >= len(script):
                errors.append((self.path, index))
                self.send_error(400)
                return
            step = script[index]
            if callable(step):
                last = json.loads(raw)["input"][-1]
                item = step(json.loads(last["output"]))
            else:
                item = step.copy()
            if "error" in item:
                body = json.dumps(item).encode()
                self.send_response(400)
            else:
                if item["type"] == "function_call":
                    item["call_id"] = str(index)
                body = json.dumps({"status": "completed", "model": "fixture", "output": [item],
                                   "usage": {"total_tokens": len(raw) // 3}}).encode()
                self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with TemporaryDirectory() as home, HTTPServer(("127.0.0.1", 0), Provider) as server:
        base = Path(home)
        work = base / "w"
        work.mkdir()
        if compact:
            config = base / "config/nextty/config.toml"
            config.parent.mkdir(parents=True)
            config.write_text("agent_auto_compact_tokens = 32_000\n")
        (work / "large").write_bytes(b"x" * 32768)
        env = dict(PATH="/usr/bin:/bin", HOME=home, XDG_STATE_HOME=str(base / "state"),
                   XDG_CONFIG_HOME=str(base / "config"), LLMUX_API_KEY="local-test-key", LLMUX_MODEL="fixture",
                   LLMUX_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1")
        thread = Thread(target=server.serve_forever, args=(.02,))
        thread.start()
        try:
            yield work, env, requests
        finally:
            server.shutdown()
            thread.join()
        if errors or not requests:
            raise RuntimeError(f"unexpected model requests: {errors}")


def trial(name, task, script, *, report=None):
    with fixture(script, compact=name in ("large", "short")) as (work, env, requests):
        if report is not None:
            (work / "report").write_bytes(report)
        trigger = work / "trigger"
        if name in ("wait", "deadline"):
            trigger.write_text("old")
        with subprocess.Popen([BINARY, "agent", task], cwd=work, env=env, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                if name == "wait":
                    exercise_wait(proc, trigger, requests)
                out, err = proc.communicate(timeout=10)
            finally:
                if proc.poll() is None:
                    proc.kill()
        if report is not None:
            assert proc.returncode == 0 and len(requests) == len(script), err
            # Score against the complete file, not the excerpt returned to the provider.
            accepted = out.strip() == (work / "report").read_text().splitlines()[-1]
            assert accepted == (name != "head"), (name, out)
            return accepted, requests, env["HOME"]
        sizes = list(map(len, requests))
        db, = Path(env["XDG_STATE_HOME"]).rglob("session.db")
        with closing(sqlite3.connect(db)) as conn:
            counts = dict(conn.execute("SELECT kind,count(*) FROM events GROUP BY kind"))
            if name in ("compact-retry", "minimum", "invalid"):
                attempts, receipts, measured = conn.execute("""
                    SELECT count(*), count(u.seq), count(json_extract(u.body,'$.usage.total_tokens'))
                    FROM events r LEFT JOIN events u
                      ON u.task=r.task AND u.kind='Usage' AND u.op_key=CAST(r.seq AS TEXT)
                    WHERE r.kind='Reserve'""").fetchone()
                assert (attempts, receipts, measured) == (len(sizes), len(sizes), len(sizes) - 1)
            results = {key: json.loads(body) for key, body in conn.execute(
                "SELECT op_key,body FROM events WHERE kind='Result'")}
            checks = [c for row, in conn.execute("SELECT body FROM events WHERE kind='Response'")
                      for c in json.loads(row)['calls'] if c['name'] == 'run' and c['args'].get('check')]
            if name == "wait":
                assert results["0"]["base"] == sha256(b"new").hexdigest() and len(sizes) == 2
        target = work / "out"
        actual = target.read_bytes() if target.exists() else None
        if name in ('large', 'short', 'default'):
            assert proc.returncode == 0 and len(sizes) == 11 and bool(counts.get('Window')) == (name == 'large')
        if name in ("compact-retry", "minimum", "invalid"):
            recovered = name == "compact-retry"
            assert actual == b"x" and len(sizes) == len(script)
            assert counts.get("Window", 0) == int(recovered) and (proc.returncode == 0) == recovered
            if recovered:
                assert sizes[-1] < sizes[-2] and out.strip() == "done"
            else:
                assert script[-1]["error"]["message"] in err, err
                assert ("No more history" in err) == (name == "minimum")
        if name == 'new-failure':
            assert proc.returncode == 0 and actual == b'42' and counts['Acceptance'] == 2
        if name == 'deadline':
            assert proc.returncode != 0 and len(sizes) == 1 and 'Timed out waiting' in err
            assert results == {'0': {'outcome': 'timeout'}}
        accepted = None
        if name in ('empty', 'untracked', 'unrelated', 'missing-check', 'failed', 'corrected', 'stale', 'masked'):
            # The fixture, not the model's answer, supplies the independent contract.
            checked = any(c['args']['argv'] == ACCEPTANCE and results[c['id']].get('exit_code') == 0
                          for c in checks)
            accepted = actual == b'42' and checked
            assert accepted == (name == 'corrected')
            if name in ('missing-check', 'failed', 'stale', 'masked'):
                assert proc.returncode != 0 and not out and counts.get('Acceptance') == 1
            if name == 'corrected':
                assert proc.returncode == 0 and counts.get('Acceptance') == 1
        print(f"{name}: exit={proc.returncode} out={actual!r} accepted={accepted} requests={len(sizes)} "
              f"corrections={counts.get('Acceptance', 0)} windows={counts.get('Window', 0)} "
              f"body_bytes={sum(sizes)} "
              f"reply={out.strip() if proc.returncode == 0 else err.strip().splitlines()[-1]}")


def window_trial():
    """A failed check must survive eviction of its transcript from the default window."""
    task = "Create out containing exactly 42. Run the required check."
    check = call("run", argv=ACCEPTANCE, check=True)
    wrong = call("edit", path="out", base="missing", text="wrong")
    fix = call("edit", path="out", base=sha256(b"wrong").hexdigest(), old_text="wrong", text="42")
    reads = [call("read", path="large", limit=32768)] * 80
    script = [wrong, check, *reads]
    claim = len(script)
    script.extend([answer("done"), fix, check, answer("done")])
    inputs = {}

    def measure(index, raw):
        if index in (2, claim, claim + 1):
            inputs[index] = json.loads(raw)["input"]
        return len(raw)

    with fixture(script, compact=False, capture=measure) as (work, env, sizes):
        run = subprocess.run([BINARY, "agent", task], cwd=work, env=env,
                             capture_output=True, check=True, timeout=60)
        assert len(sizes) == len(script) and run.stdout == b"done\n"
        failed = inputs[2][-1]
        assert failed["type"] == "function_call_output" and json.loads(failed["output"])["exit_code"] == 1
        before = inputs[claim]
        assert any(row.get("role") == "user" and row["content"] == task for row in before)
        assert not any(row.get("call_id") == failed["call_id"] for row in before)
        note = inputs[claim + 1][-1]
        assert note["role"] == "developer" and "failed with exit 1" in note["content"]
        db, = Path(env["XDG_STATE_HOME"]).rglob("session.db")
        with closing(sqlite3.connect(db)) as conn:
            counts = dict(conn.execute("SELECT kind,count(*) FROM events GROUP BY kind"))
            exits = [code for code, in conn.execute("""
                SELECT json_extract(body,'$.exit_code') AS code
                FROM events WHERE kind='Result' AND code IS NOT NULL ORDER BY seq""")]
        target = work / "out"
        assert counts["Window"] and counts["Acceptance"] == 1
        assert exits == [1, 0] and target.read_bytes() == b"42"
        target.write_bytes(b"new")
        saved = subprocess.run([BINARY, "agent", "resume", db.parent.name], cwd=work,
                               env=env, capture_output=True, check=True, timeout=10)
        assert saved.stdout == run.stdout and len(sizes) == len(script) and target.read_bytes() == b"new"
        print(f"window: requests={len(sizes)} windows={counts['Window']} "
              f"peak_body={max(sizes)} body_bytes={sum(sizes)} "
              f"exits={exits} reopen=historical")


def resume_trials():
    """Measure reopening completed sessions without sending a new model request."""
    sizes = (0, 32, 128, 512)
    sessions = {}
    samples = {n: [] for n in sizes}
    script = []
    with fixture(script, compact=True) as (work, env, requests):
        state = Path(env["XDG_STATE_HOME"])
        for n in sizes:
            script.extend([call("read", path="large", limit=32768)] * n)
            script.append(answer("saved"))
            result = subprocess.run([BINARY, "agent", "Read the fixture."], env=env, cwd=work,
                                    capture_output=True, check=True, timeout=60)
            assert result.stdout == b"saved\n" and len(requests) == len(script)
            db, = set(state.rglob("session.db")) - set(sessions.values())
            sessions[n] = db
            with closing(sqlite3.connect(db)) as conn:
                counts = dict(conn.execute("SELECT kind,count(*) FROM events GROUP BY kind"))
                assert counts.get("Result", 0) == n and counts["End"] == 1
            print(f"reads={n} bytes={db.stat().st_size} windows={counts.get('Window', 0)}")

        for i in range(-1, 12):  # One warmup, then rotate the first session each round.
            start = i % len(sizes)
            for n in sizes[start:] + sizes[:start]:
                cmd = ["/usr/bin/time", "-f", "%M", BINARY, "agent", "resume", sessions[n].parent.name]
                before = time.perf_counter_ns()
                run = subprocess.run(cmd, cwd=work, env=env, capture_output=True, check=True, timeout=10)
                elapsed = (time.perf_counter_ns() - before) / 1e6
                assert run.stdout == b"saved\n" and len(requests) == len(script)
                if i >= 0:
                    samples[n].append((elapsed, int(run.stderr.splitlines()[-1])))
    for n, data in samples.items():
        times, rss = zip(*data)
        print(f"reads={n} median_ms={median(times):.3f} range={min(times):.3f}-{max(times):.3f} "
              f"median_peak_KiB={median(rss):g}")


def exercise_wait(proc, trigger, requests):
    # Wait for the CLI's watcher, not a guessed startup delay.
    deadline = time.monotonic() + 4
    while True:
        if proc.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError("file watcher not observed")
        fds = Path(f"/proc/{proc.pid}/fd")
        try:
            if requests and any("inotify" in str(fd.readlink()) for fd in fds.iterdir()):
                break
        except FileNotFoundError:
            pass  # An unrelated descriptor may close while /proc is being read.
        time.sleep(.01)
    temp = trigger.with_name("tmp")
    for value in ("old", "old", "old", "new"):
        temp.write_text(value)
        temp.replace(trigger)
        if value == "old":
            time.sleep(.2)
            assert len(requests) == 1 and proc.poll() is None


def reading_trials():
    task = "Return the final status= line of report. It is within the last 128 ASCII bytes."
    head = call("read", path="report", limit=128)
    scripts = {
        "wide": [call("read", path="report", limit=32768), report_status],
        "tail": [head, request_tail, report_status],
        "head": [head, report_status],
    }
    start, end = b"status=running\n", b"\nstatus=failed\n"
    log = b"".join(f"batch={i:05} latency_ms={i % 239:03} code=OK\n".encode() for i in range(1024))
    for label, data in (("dots", b"." * 32768), ("log", log)):
        for size in (1024, 8192, 32768):
            report = start + data[:size - len(start) - len(end)] + end
            assert len(report) == size
            for name, script in scripts.items():
                accepted, requests, home = trial(name, task, script, report=report)
                yield label, size, name, accepted, requests, home


if __name__ == "__main__":
    ANSWER = answer("done")
    task = 'Create out containing exactly 42; verify with test "$(cat out)" = 42.'
    good = call("edit", path="out", base="missing", text="42")
    bad = call("edit", path="out", base="missing", text="wrong")
    check = call("run", argv=ACCEPTANCE, check=True)
    write = call("run", argv=["/bin/sh", "-c", "printf 0 > out"])
    trial("empty", task, [ANSWER, ANSWER])
    trial("untracked", task, [write, ANSWER, ANSWER])
    trial("missing-check", task, [good, ANSWER, ANSWER])
    trial("unrelated", task, [bad, call("run", argv=["/bin/true"], check=True), ANSWER, ANSWER])
    trial("failed", task, [bad, check, ANSWER, ANSWER])
    trial("masked", task, [bad, check, call("run", argv=["/bin/true"], check=True), ANSWER, ANSWER])
    trial("corrected", task, [good, ANSWER, check, ANSWER])
    once = call("run", argv=["/bin/sh", "-c", "test -f marker || (touch marker; exit 1)"], check=True)
    trial("new-failure", "Fix a failed check", [good, ANSWER, once, ANSWER, once, ANSWER])
    trial("stale", task, [good, check, write, ANSWER, ANSWER])
    trial("wait", "wait", [call("monitor", path="trigger", base=sha256(b"old").hexdigest()), ANSWER])
    trial("deadline", "wait one second", [
        call("monitor", path="trigger", base=sha256(b"old").hexdigest(), timeout=1)])
    for name, limit in (("default", 32768), ("large", 32768), ("short", 128)):
        trial(name, "large", [call("read", path="large", limit=limit)] * 10 + [ANSWER])
    append = call("run", argv=["/bin/sh", "-c", "printf x >> out"])
    observe = call("read", path="out")
    full = {"error": {"code": "context_length_exceeded", "message": "fixture context exceeded"}}
    invalid = {"error": {"type": "invalid_request_error", "message": "fixture invalid field"}}
    trial("compact-retry", "Append x", [append, observe, full, ANSWER])
    trial("minimum", "Append x", [append, full])
    trial("invalid", "Append x", [append, observe, invalid])
    window_trial()
    for label, size, name, accepted, requests, _ in reading_trials():
        print(f"{label} {size} {name}: accepted={accepted} requests={len(requests)} "
              f"body_bytes={sum(map(len, requests))}")
