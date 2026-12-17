"""YoonDB Python SDK backed by native yoondb_ffi C-ABI."""

from __future__ import annotations

import json
import pathlib
from typing import Any, Optional, Union

from ._ffi import YoonDbError, call_json, close_handle, open_handle

__all__ = ["YoonDb", "YoonDbError"]


class YoonDb:
    """Context-managed YoonDB handle."""

    def __init__(self, handle: int) -> None:
        self._handle = handle

    @classmethod
    def open(cls, path: Union[str, pathlib.Path], config: Optional[dict[str, Any]] = None) -> "YoonDb":
        db_path = pathlib.Path(path)
        db_path.parent.mkdir(parents=True, exist_ok=True)
        cfg_json = json.dumps(config) if config is not None else None
        return cls(open_handle(str(db_path), cfg_json))

    def _invoke(self, fn_name: str, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        if not self._handle:
            raise YoonDbError("YoonDb handle is closed")
        req_json = payload if isinstance(payload, str) else json.dumps(payload)
        return json.loads(call_json(self._handle, fn_name, req_json))

    def commit(self, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        return self._invoke("ydb_commit_json", payload)

    def branch(self, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        return self._invoke("ydb_branch_json", payload)

    def query_hybrid(self, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        return self._invoke("ydb_query_json", payload)

    def compile_context(self, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        return self._invoke("ydb_compile_context_json", payload)

    def diff_capsule(self, payload: Union[dict[str, Any], str]) -> dict[str, Any]:
        return self._invoke("ydb_diff_capsule_json", payload)

    def close(self) -> None:
        if self._handle:
            close_handle(self._handle)
            self._handle = 0

    def __enter__(self) -> "YoonDb":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
