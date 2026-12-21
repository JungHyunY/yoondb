use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use serde_json::Value;
use yoondb_cli::mcp::{handle_stdio, McpConfig};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_mcp_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

#[test]
fn mcp_stdio_initialize_commit_query_and_capsule() {
    let path = temp_db_path("stdio");
    let cfg = McpConfig {
        db_path: path.clone(),
        embedder: None,
    };

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#, "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ydb_commit","arguments":{"branch":"main","message":"mcp seed","upsert_nodes":[{"id":"m1","node_type":"decision","project":"YoonDB","title":"MCP Native","content":"stdio JSON-RPC 2.0 direct integration","tags":["mcp"]}]}}}"#, "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ydb_query_hybrid","arguments":{"lexical":"JSON-RPC stdio"}}}"#, "\n",
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ydb_diff_capsule","arguments":{"branch":"main"}}}"#, "\n"
    );

    let mut output = Vec::new();
    handle_stdio(Cursor::new(input.as_bytes()), &mut output, &cfg).unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let lines: Vec<Value> = out_str
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();

    // notification 1건은 무응답 -> 총 5개 응답
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "yoondb");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 7);
    assert_eq!(lines[2]["result"]["isError"], false);

    let query_text = lines[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(query_text.contains("\"id\": \"m1\""));

    let capsule_text = lines[4]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(capsule_text.contains("# YoonDB Capsule"));
    assert!(capsule_text.contains("MCP Native"));

    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(yoondb_core::default_audit_log_path(&path));
}