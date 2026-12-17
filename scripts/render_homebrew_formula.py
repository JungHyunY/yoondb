#!/usr/bin/env python3
"""Render Formula/yoondb.rb from SHA256SUMS.txt using Python 3 stdlib only."""

import argparse
import pathlib
import re


def parse_checksums(path: pathlib.Path) -> dict[str, str]:
    mapping: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        line = line.strip()
        if not line:
            continue
        parts = re.split(r"\s+", line, maxsplit=1)
        if len(parts) == 2:
            sha, fname = parts[0].strip(), pathlib.Path(parts[1].strip()).name
            mapping[fname] = sha
    return mapping


def find_sha(checksums: dict[str, str], suffix: str) -> str:
    for fname, sha in checksums.items():
        if fname.endswith(suffix):
            return sha
    raise KeyError(f"Checksum entry ending with '{suffix}' not found in SHA256SUMS.txt")


def render_formula(version: str, repo: str, checksums: dict[str, str]) -> str:
    tag = f"v{version}"
    mac_arm_file = f"yoondb-{tag}-macos-aarch64.tar.gz"
    mac_x64_file = f"yoondb-{tag}-macos-x86_64.tar.gz"
    linux_x64_file = f"yoondb-{tag}-linux-x86_64-gnu.tar.gz"

    mac_arm_sha = find_sha(checksums, "-macos-aarch64.tar.gz")
    mac_x64_sha = find_sha(checksums, "-macos-x86_64.tar.gz")
    linux_x64_sha = find_sha(checksums, "-linux-x86_64-gnu.tar.gz")

    base_url = f"https://github.com/{repo}/releases/download/{tag}"

    return f'''class Yoondb < Formula
  desc "Single-file embedded Rust knowledge graph DBMS & deterministic context compiler"
  homepage "https://github.com/{repo}"
  version "{version}"
  license "MIT"

  on_macos do
    on_arm do
      url "{base_url}/{mac_arm_file}"
      sha256 "{mac_arm_sha}"
    end

    on_intel do
      url "{base_url}/{mac_x64_file}"
      sha256 "{mac_x64_sha}"
    end
  end

  on_linux do
    on_intel do
      url "{base_url}/{linux_x64_file}"
      sha256 "{linux_x64_sha}"
    end
  end

  def install
    bin.install "yoondb"
    if OS.mac?
      lib.install "libyoondb_ffi.dylib"
    else
      lib.install "libyoondb_ffi.so"
    end
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/yoondb --version")
  end
end
'''


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--checksums", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    checksums = parse_checksums(pathlib.Path(args.checksums))
    rb = render_formula(args.version, args.repo, checksums)
    out_path = pathlib.Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(rb, encoding="utf-8")
    print(f"Rendered {out_path} for v{args.version}")


if __name__ == "__main__":
    main()
