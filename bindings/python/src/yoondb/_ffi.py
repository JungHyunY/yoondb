"""Thin ctypes wrapper around yoondb_ffi C-ABI with strict pointer freeing."""

from __future__ import annotations

import ctypes
import pathlib
import sys
from typing import Optional


class YoonDbError(RuntimeError):
    """Raised when a native yoondb_ffi call returns an error."""


def _native_lib_name() -> str:
    if sys.platform == "win32":
        return "yoondb_ffi.dll"
    if sys.platform == "darwin":
        return "libyoondb_ffi.dylib"
    return "libyoondb_ffi.so"


def _load_library() -> ctypes.CDLL:
    lib_path = pathlib.Path(__file__).resolve().parent / "bin" / _native_lib_name()
    if not lib_path.exists():
        raise YoonDbError(f"Native library not found: {lib_path}")
    lib = ctypes.CDLL(str(lib_path))

    lib.ydb_open.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
    lib.ydb_open.restype = ctypes.c_void_p

    lib.ydb_close.argtypes = [ctypes.c_void_p]
    lib.ydb_close.restype = None

    lib.ydb_free_string.argtypes = [ctypes.c_void_p]
    lib.ydb_free_string.restype = None

    for fn_name in (
        "ydb_commit_json",
        "ydb_branch_json",
        "ydb_query_json",
        "ydb_compile_context_json",
        "ydb_diff_capsule_json",
    ):
        fn = getattr(lib, fn_name)
        fn.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
        fn.restype = ctypes.c_void_p

    return lib


_LIB: Optional[ctypes.CDLL] = None


def get_lib() -> ctypes.CDLL:
    global _LIB
    if _LIB is None:
        _LIB = _load_library()
    return _LIB


def consume_c_str(lib: ctypes.CDLL, ptr: int) -> Optional[str]:
    if not ptr:
        return None
    try:
        raw = ctypes.cast(ptr, ctypes.c_char_p).value
        return raw.decode("utf-8") if raw is not None else None
    finally:
        lib.ydb_free_string(ptr)


def open_handle(path: str, config_json: Optional[str] = None) -> int:
    lib = get_lib()
    err_ptr = ctypes.c_void_p()
    cfg_bytes = config_json.encode("utf-8") if config_json is not None else None
    handle = lib.ydb_open(path.encode("utf-8"), cfg_bytes, ctypes.byref(err_ptr))
    try:
        err_msg = consume_c_str(lib, err_ptr.value or 0)
    except Exception:
        if handle:
            lib.ydb_close(handle)
        raise
    if not handle:
        raise YoonDbError(err_msg or "Failed to open YoonDB")
    return int(handle)


def call_json(handle: int, fn_name: str, req_json: str) -> str:
    lib = get_lib()
    fn = getattr(lib, fn_name)
    err_ptr = ctypes.c_void_p()
    res_ptr = fn(ctypes.c_void_p(handle), req_json.encode("utf-8"), ctypes.byref(err_ptr))
    res_str: Optional[str] = None
    err_str: Optional[str] = None
    try:
        res_str = consume_c_str(lib, res_ptr or 0)
    finally:
        err_str = consume_c_str(lib, err_ptr.value or 0)
    if res_str is None:
        raise YoonDbError(err_str or f"{fn_name} failed")
    return res_str


def close_handle(handle: int) -> None:
    if handle:
        get_lib().ydb_close(ctypes.c_void_p(handle))
