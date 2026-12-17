import os
import pathlib
import tempfile
import unittest

from yoondb import YoonDb, YoonDbError


class TestYoonDbPython(unittest.TestCase):
    def test_open_commit_compile_and_close(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            db_path = pathlib.Path(tmp) / "py_smoke.ydb"
            with YoonDb.open(db_path) as db:
                commit_res = db.commit(
                    {
                        "branch": "main",
                        "message": "python ffi smoke",
                        "upsert_nodes": [
                            {
                                "id": "c-py-1",
                                "node_type": "constraint",
                                "project": "PyTest",
                                "title": "Always Free C Strings",
                                "content": "Free every returned pointer and err_out via ydb_free_string.",
                            },
                            {
                                "id": "d-py-1",
                                "node_type": "decision",
                                "project": "PyTest",
                                "title": "ctypes FFI Wrapper",
                                "content": "Use ctypes CDLL without PyO3.",
                            },
                        ],
                    }
                )
                self.assertGreater(commit_res["commit_id"], 0)

                compiled = db.compile_context(
                    {
                        "profile": "small_llm",
                        "project": "PyTest",
                        "query": "ctypes FFI",
                    }
                )
                self.assertIn("## [MUST OBEY]", compiled["markdown"])
                self.assertIn("Always Free C Strings", compiled["markdown"])
                self.assertIn("ctypes FFI Wrapper", compiled["markdown"])

            with self.assertRaises(YoonDbError):
                db.compile_context({"project": "PyTest"})


if __name__ == "__main__":
    unittest.main()
