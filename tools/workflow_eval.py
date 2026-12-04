#!/usr/bin/env python3
"""Compare scheduling and checkpoint reuse on a synthetic, local coding batch."""

from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import signal
import statistics
import subprocess
import sys
from tempfile import TemporaryDirectory
import time


COMMAND = [sys.executable, "-I", "-B", str(Path(__file__).resolve())]
SHARDS = range(4)


def inputs(i):
    return Path(f"source/sku{i}.py"), Path(f"fee{i % 2}")


def output(i):
    return Path(f"candidate/sku{i}.py")


def migrate(i):
    src, rule = inputs(i)
    source = src.read_text()
    assert source.count(" + 0\n") == 1
    output(i).write_text(source.replace(" + 0\n", f" + {int(rule.read_text())}\n"))
    with Path(f"writes{i}").open("a") as f:
        f.write("write\n")


def accepts(i):
    code = {"__name__": f"sku{i}"}
    exec(output(i).read_text(), code)
    fee = int(inputs(i)[1].read_text())
    return all(code["price"](n) == (i + 1) * n + fee for n in (0, 1, 7))


def digests(paths):
    return [sha256(p.read_bytes()).hexdigest() for p in paths]


def batch(mode, interrupt):
    saved = mode == "saved-script"
    ledger = Path("receipts.json")
    receipts = json.loads(ledger.read_text()) if saved and ledger.exists() else {}

    def run(i):
        src, rule = inputs(i)
        base = digests((src, rule, Path(__file__)))
        out = output(i)
        if saved and out.exists() and receipts.get(str(i)) == base + digests((out,)):
            return
        subprocess.run([*COMMAND, "migrate", str(i)], check=True)
        assert accepts(i)
        return base + digests((out,))

    with ThreadPoolExecutor(max_workers=1 if mode == "solo" else 2) as pool:
        for start in (0, 2):
            wave = (start, start + 1)
            for i, receipt in zip(wave, pool.map(run, wave)):
                if saved and receipt is not None:
                    receipts[str(i)] = receipt
            if saved:
                tmp = ledger.with_suffix(".tmp")
                tmp.write_text(json.dumps(receipts))
                tmp.replace(ledger)
            if interrupt and start == 0:
                os.kill(os.getpid(), signal.SIGKILL)
    assert all(accepts(i) for i in SHARDS)
    Path("joined.json").write_text(json.dumps(digests(output(i) for i in SHARDS)))


def trial(mode, scenario):
    with TemporaryDirectory(prefix="nextty-workflow-") as tmp:
        root = Path(tmp)
        (root / "source").mkdir()
        (root / "candidate").mkdir()
        for i in SHARDS:
            src, rule = inputs(i)
            (root / src).write_text(f"def price(units):\n    return units * {i + 1} + 0\n")
            (root / rule).write_text(str(1 + i % 2))
        started = time.monotonic()
        if scenario != "clean":
            p = subprocess.run([*COMMAND, "batch", mode, "interrupt"], cwd=root)
            assert p.returncode == -signal.SIGKILL and not (root / "joined.json").exists()
            if scenario == "changed":
                (root / "fee0").write_text("9")
                # Prove the first completed candidate is now behaviorally wrong.
                p = subprocess.run([*COMMAND, "check", "0"], cwd=root)
                assert p.returncode == 1
        subprocess.run([*COMMAND, "batch", mode], cwd=root, check=True)
        elapsed = time.monotonic() - started
        joined = json.loads((root / "joined.json").read_text())
        assert joined == digests(root / output(i) for i in SHARDS)
        writes = tuple(len((root / f"writes{i}").read_text().splitlines()) for i in SHARDS)
        return writes, elapsed


def compare():
    modes = ("solo", "two-workers", "saved-script")
    samples = {}
    for rep in range(5):
        for scenario in ("clean", "restart", "changed"):
            for mode in modes[rep % 3:] + modes[:rep % 3]:
                samples.setdefault((scenario, mode), []).append(trial(mode, scenario))
    print("scenario strategy writes[A,B,C,D] accepted_batches median_ms")
    for (scenario, mode), runs in samples.items():
        counts = {counts for counts, _ in runs}
        assert len(counts) == 1
        print(scenario, mode, ",".join(map(str, counts.pop())), len(runs),
              round(statistics.median(t for _, t in runs) * 1000))


if __name__ == "__main__":
    if len(sys.argv) == 1:
        compare()
    elif sys.argv[1] == "migrate":
        migrate(int(sys.argv[2]))
    elif sys.argv[1] == "check":
        sys.exit(not accepts(int(sys.argv[2])))
    else:
        batch(sys.argv[2], "interrupt" in sys.argv[3:])
