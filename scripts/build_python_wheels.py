#!/usr/bin/env python3
"""Build PEP 427 platform wheels for yoondb using Python 3 stdlib only."""

import argparse
import base64
import hashlib
import pathlib
import zipfile

TARGETS = {
    "win_amd64": {
        "artifact_dir": "raw-bin-windows-x86_64",
        "cli_bin": "yoondb.exe",
        "ffi_lib": "yoondb_ffi.dll",
        "unix_exec": False,
    },
    "macosx_11_0_arm64": {
        "artifact_dir": "raw-bin-macos-aarch64",
        "cli_bin": "yoondb",
        "ffi_lib": "libyoondb_ffi.dylib",
        "unix_exec": True,
    },
    "macosx_10_12_x86_64": {
        "artifact_dir": "raw-bin-macos-x86_64",
        "cli_bin": "yoondb",
        "ffi_lib": "libyoondb_ffi.dylib",
        "unix_exec": True,
    },
    "manylinux_2_28_x86_64": {
        "artifact_dir": "raw-bin-linux-x86_64-gnu",
        "cli_bin": "yoondb",
        "ffi_lib": "libyoondb_ffi.so",
        "unix_exec": True,
    },
}


def record_entry(arcname: str, data: bytes) -> str:
    digest = hashlib.sha256(data).digest()
    b64 = base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")
    return f"{arcname},sha256={b64},{len(data)}"


def write_zip_bytes(zf: zipfile.ZipFile, arcname: str, data: bytes, executable: bool = False) -> str:
    info = zipfile.ZipInfo(arcname)
    info.compress_type = zipfile.ZIP_DEFLATED
    if executable:
        info.external_attr = (0o100755 & 0xFFFF) << 16
    else:
        info.external_attr = (0o100644 & 0xFFFF) << 16
    zf.writestr(info, data)
    return record_entry(arcname, data)


def build_wheel(
    version: str,
    plat_tag: str,
    spec: dict,
    root_dir: pathlib.Path,
    artifacts_dir: pathlib.Path | None,
    out_dir: pathlib.Path,
) -> pathlib.Path:
    dist_info = f"yoondb-{version}.dist-info"
    whl_name = f"yoondb-{version}-py3-none-{plat_tag}.whl"
    whl_path = out_dir / whl_name

    py_src = root_dir / "bindings" / "python" / "src" / "yoondb"
    readme_path = root_dir / "README.md"
    readme_text = readme_path.read_text(encoding="utf-8") if readme_path.exists() else ""

    if artifacts_dir is not None:
        bin_dir = artifacts_dir / spec["artifact_dir"]
    else:
        bin_dir = root_dir / "target" / "release"

    cli_path = bin_dir / spec["cli_bin"]
    ffi_path = bin_dir / spec["ffi_lib"]
    if not cli_path.exists():
        raise FileNotFoundError(f"Missing CLI binary: {cli_path}")
    if not ffi_path.exists():
        raise FileNotFoundError(f"Missing FFI library: {ffi_path}")

    records: list[str] = []
    with zipfile.ZipFile(whl_path, "w") as zf:
        for fname in ("__init__.py", "_ffi.py", "_cli.py"):
            data = (py_src / fname).read_bytes()
            records.append(write_zip_bytes(zf, f"yoondb/{fname}", data, executable=False))

        records.append(
            write_zip_bytes(
                zf,
                f"yoondb/bin/{spec['cli_bin']}",
                cli_path.read_bytes(),
                executable=spec["unix_exec"],
            )
        )
        records.append(
            write_zip_bytes(
                zf,
                f"yoondb/bin/{spec['ffi_lib']}",
                ffi_path.read_bytes(),
                executable=spec["unix_exec"],
            )
        )

        metadata = (
            "Metadata-Version: 2.1\n"
            "Name: yoondb\n"
            f"Version: {version}\n"
            "Summary: Single-file embedded Rust knowledge graph DBMS & deterministic context compiler\n"
            "License: MIT\n"
            "Requires-Python: >=3.9\n"
            "Description-Content-Type: text/markdown\n"
            "\n"
            f"{readme_text}"
        ).encode("utf-8")
        records.append(write_zip_bytes(zf, f"{dist_info}/METADATA", metadata))

        wheel_meta = (
            "Wheel-Version: 1.0\n"
            "Generator: yoondb-wheel-builder (0.2.0)\n"
            "Root-Is-Purelib: false\n"
            f"Tag: py3-none-{plat_tag}\n"
        ).encode("utf-8")
        records.append(write_zip_bytes(zf, f"{dist_info}/WHEEL", wheel_meta))

        entry_points = "[console_scripts]\nyoondb = yoondb._cli:main\n".encode("utf-8")
        records.append(write_zip_bytes(zf, f"{dist_info}/entry_points.txt", entry_points))

        records.append(f"{dist_info}/RECORD,,")
        record_bytes = ("\n".join(records) + "\n").encode("utf-8")
        write_zip_bytes(zf, f"{dist_info}/RECORD", record_bytes)

    return whl_path


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--version", required=True)
    parser.add_argument("--artifacts-dir", default=None)
    parser.add_argument("--out-dir", default="dist/pypi")
    parser.add_argument("--target", default=None, choices=list(TARGETS.keys()))
    parser.add_argument("--skip-macos", action="store_true")
    args = parser.parse_args()

    root_dir = pathlib.Path.cwd()
    out_dir = (root_dir / args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    artifacts_dir = (root_dir / args.artifacts_dir).resolve() if args.artifacts_dir else None

    if args.target:
        selected = {args.target: TARGETS[args.target]}
    elif args.skip_macos:
        selected = {k: v for k, v in TARGETS.items() if not k.startswith("macosx_")}
    else:
        selected = TARGETS
    built = []
    for plat_tag, spec in selected.items():
        whl = build_wheel(args.version, plat_tag, spec, root_dir, artifacts_dir, out_dir)
        built.append(str(whl))
        print(f"Built wheel: {whl}")


if __name__ == "__main__":
    main()
