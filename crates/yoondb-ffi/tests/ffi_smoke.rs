use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use std::path::PathBuf;
use std::ptr;

use serde_json::Value;
use yoondb_ffi::{
    ydb_close, ydb_commit_json, ydb_compile_context_json, ydb_diff_capsule_json, ydb_free_string,
    ydb_open, ydb_query_json,
};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_ffi_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

#[test]
fn c_abi_full_lifecycle_commit_query_capsule() {
    let path = temp_db_path("lifecycle");
    let c_path = CString::new(path.to_str().unwrap()).unwrap();
    let mut err: *mut c_char = ptr::null_mut();

    unsafe {
        let handle = ydb_open(c_path.as_ptr(), ptr::null(), &mut err);
        assert!(err.is_null());
        assert!(!handle.is_null());

        let commit_req = CString::new(
            r#"{
                "branch": "main",
                "message": "ffi test",
                "upsert_nodes": [{
                    "id": "d-ffi-1",
                    "node_type": "decision",
                    "project": "YoonDB",
                    "title": "C ABI Boundary",
                    "content": "JSON over UTF-8 C string for C# and Python bindings",
                    "tags": ["ffi", "csharp"]
                }]
            }"#,
        )
        .unwrap();

        let commit_res_ptr = ydb_commit_json(handle, commit_req.as_ptr(), &mut err);
        assert!(err.is_null());
        assert!(!commit_res_ptr.is_null());
        let commit_json: Value =
            serde_json::from_str(CStr::from_ptr(commit_res_ptr).to_str().unwrap()).unwrap();
        assert!(commit_json["commit_id"].as_u64().unwrap() > 0);
        ydb_free_string(commit_res_ptr);

        let query_req = CString::new(r#"{"lexical": "C# bindings", "limit": 5}"#).unwrap();
        let query_res_ptr = ydb_query_json(handle, query_req.as_ptr(), &mut err);
        assert!(err.is_null());
        let query_json: Value =
            serde_json::from_str(CStr::from_ptr(query_res_ptr).to_str().unwrap()).unwrap();
        assert_eq!(query_json["hits"][0]["node"]["id"], "d-ffi-1");
        ydb_free_string(query_res_ptr);

        let cap_req = CString::new(r#"{"branch": "main"}"#).unwrap();
        let cap_res_ptr = ydb_diff_capsule_json(handle, cap_req.as_ptr(), &mut err);
        assert!(err.is_null());
        let cap_json: Value =
            serde_json::from_str(CStr::from_ptr(cap_res_ptr).to_str().unwrap()).unwrap();
        assert!(cap_json["markdown"]
            .as_str()
            .unwrap()
            .contains("C ABI Boundary"));
        ydb_free_string(cap_res_ptr);

        let compile_req = CString::new(
            r#"{"profile":"small_llm","project":"YoonDB","query":"C# bindings"}"#,
        )
        .unwrap();
        let compile_res_ptr = ydb_compile_context_json(handle, compile_req.as_ptr(), &mut err);
        assert!(err.is_null());
        let compile_json: Value =
            serde_json::from_str(CStr::from_ptr(compile_res_ptr).to_str().unwrap()).unwrap();
        let md = compile_json["markdown"].as_str().unwrap();
        assert!(md.contains("## [MUST OBEY]"));
        assert!(md.contains("## [CONTEXT]"));
        assert!(md.contains("C ABI Boundary"));
        ydb_free_string(compile_res_ptr);

        ydb_close(handle);
    }

    let _ = fs::remove_file(&path);
}