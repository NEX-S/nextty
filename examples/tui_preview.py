from pathlib import Path
from subprocess import run
from tempfile import TemporaryDirectory


if __name__ == "__main__":
    with TemporaryDirectory(prefix="nextty-preview-") as directory:
        result = run(["cargo", "run", "--quiet", "--no-default-features", "--features", "ui-preview",
                      "--example", "tui_preview", "--", directory], cwd=Path(__file__).resolve().parents[1])
    raise SystemExit(result.returncode)
