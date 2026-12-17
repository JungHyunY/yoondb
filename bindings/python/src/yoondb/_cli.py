"""Python CLI entrypoint delegating to bundled native yoondb binary."""

from __future__ import annotations

import pathlib
import subprocess
import sys


def main() -> int:
    exe_name = "yoondb.exe" if sys.platform == "win32" else "yoondb"
    bin_path = pathlib.Path(__file__).resolve().parent / "bin" / exe_name
    if not bin_path.exists():
        print(f"yoondb native binary not found: {bin_path}", file=sys.stderr)
        return 1
    proc = subprocess.run([str(bin_path), *sys.argv[1:]])
    return proc.returncode


if __name__ == "__main__":
    raise SystemExit(main())
