use std::env;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process;

use yoondb_cli::mcp::{dispatch_tool, handle_stdio, EmbedderSpec, McpConfig};
use yoondb_core::{render_diff_capsule, render_snapshot_capsule, YoonDb};
use yoondb_embed::{sync_pending_embeddings_lock_free, OllamaEmbedder};

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "Usage:\n  yoondb mcp --db <file.ydb> [--ollama-url <url> --model <name>]\n  yoondb capsule --db <file.ydb> [--branch main] [--from <id> --to <id>]\n  yoondb sync --db <file.ydb> --ollama-url <url> --model <name> [--branch main]"
        );
        process::exit(1);
    }

    let db_path = PathBuf::from(arg_value(&args, "--db").unwrap_or_else(|| "soul.ydb".to_string()));
    let branch = arg_value(&args, "--branch").unwrap_or_else(|| "main".to_string());

    match args[1].as_str() {
        "--version" | "-V" => {
            println!("yoondb {}", env!("CARGO_PKG_VERSION"));
        }
        "--help" | "-h" => {
            println!(
                "Usage:\n  yoondb mcp --db <file.ydb> [--ollama-url <url> --model <name>]\n  yoondb capsule --db <file.ydb> [--branch main] [--from <id> --to <id>]\n  yoondb sync --db <file.ydb> --ollama-url <url> --model <name> [--branch main]\n  yoondb commit --db <file.ydb> --json <json|-> [--compact-text <text>] (single-node commit only; use per-node metadata.compact_text for batches)\n  yoondb query --db <file.ydb> --json <json|->\n  yoondb compile --db <file.ydb> [--json <json|->] [--profile agent|small_llm|compact] [--format markdown|dense|xml] [--max-per-tag N] [--no-1hop] [--stable-prefix]"
            );
        }
        "mcp" => {
            let embedder = match (arg_value(&args, "--ollama-url"), arg_value(&args, "--model")) {
                (Some(base_url), Some(model)) => Some(EmbedderSpec::Ollama { base_url, model }),
                _ => None,
            };
            let cfg = McpConfig { db_path, embedder };
            let stdin = io::stdin();
            let stdout = io::stdout();
            if let Err(e) = handle_stdio(stdin.lock(), stdout.lock(), &cfg) {
                eprintln!("mcp server error: {e}");
                process::exit(1);
            }
        }
        "capsule" => {
            let db = YoonDb::open(&db_path).unwrap_or_else(|e| {
                eprintln!("open error: {e}");
                process::exit(1);
            });
            let from = arg_value(&args, "--from").and_then(|s| s.parse::<u64>().ok());
            let to = arg_value(&args, "--to").and_then(|s| s.parse::<u64>().ok());
            let md = match (from, to) {
                (Some(f), Some(t)) => render_diff_capsule(&db.diff(f, t).unwrap()),
                _ => render_snapshot_capsule(&branch, &db.snapshot_branch(&branch).unwrap()),
            };
            println!("{md}");
        }
        "sync" => {
            let base_url =
                arg_value(&args, "--ollama-url").unwrap_or_else(|| "http://127.0.0.1:11434".into());
            let model = arg_value(&args, "--model").unwrap_or_else(|| "bge-m3".into());
            let batch: usize = arg_value(&args, "--batch")
                .and_then(|s| s.parse().ok())
                .unwrap_or(32);
            let provider = OllamaEmbedder::new(base_url, model, 30);
            match sync_pending_embeddings_lock_free(&db_path, &branch, &provider, batch) {
                Ok(rep) => println!("{}", serde_json::to_string_pretty(&rep).unwrap()),
                Err(e) => {
                    eprintln!("sync error: {e}");
                    process::exit(1);
                }
            }
        }
        "commit" | "query" | "compile" => {
            let tool = match args[1].as_str() {
                "commit" => "ydb_commit",
                "query" => "ydb_query_hybrid",
                _ => "ydb_compile_context",
            };
            let has_compile_flags = args[1] == "compile"
                && args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "--profile" | "--format" | "--project" | "--query" | "--max-per-tag" | "--no-1hop" | "--stable-prefix"
                    )
                });
            let raw_json = match arg_value(&args, "--json") {
                Some(s) if s != "-" => s,
                None if has_compile_flags => "{}".to_string(),
                _ => {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf).unwrap_or_else(|e| {
                        eprintln!("stdin error: {e}");
                        process::exit(1);
                    });
                    buf
                }
            };
            let mut json_args: serde_json::Value = serde_json::from_str(&raw_json).unwrap_or_else(|e| {
                eprintln!("invalid JSON: {e}");
                process::exit(1);
            });
            if let Some(obj) = json_args.as_object_mut() {
                if args[1] == "compile" {
                    if let Some(p) = arg_value(&args, "--profile") {
                        obj.insert("profile".to_string(), serde_json::Value::String(p));
                    }
                    if let Some(f) = arg_value(&args, "--format") {
                        obj.insert("format".to_string(), serde_json::Value::String(f));
                    }
                    if let Some(proj) = arg_value(&args, "--project") {
                        obj.insert("project".to_string(), serde_json::Value::String(proj));
                    }
                    if let Some(q) = arg_value(&args, "--query") {
                        obj.insert("query".to_string(), serde_json::Value::String(q));
                    }
                    if let Some(mpt) = arg_value(&args, "--max-per-tag").and_then(|s| s.parse::<usize>().ok()) {
                        obj.insert("max_per_tag".to_string(), serde_json::json!(mpt));
                    }
                    if args.iter().any(|a| a == "--no-1hop") {
                        obj.insert("include_1hop".to_string(), serde_json::Value::Bool(false));
                    }
                    if args.iter().any(|a| a == "--stable-prefix") {
                        obj.insert("stable_prefix_sort".to_string(), serde_json::Value::Bool(true));
                    }
                } else if args[1] == "commit" {
                    if let Some(ct) = arg_value(&args, "--compact-text").filter(|s| !s.trim().is_empty()) {
                        if let Some(nodes) = obj.get_mut("upsert_nodes").and_then(|v| v.as_array_mut()) {
                            if nodes.len() > 1 {
                                eprintln!(
                                    "--compact-text applies a single summary and cannot be used with multi-node batch commits (got {} nodes). Set per-node \"metadata.compact_text\" inside the payload JSON instead.",
                                    nodes.len()
                                );
                                process::exit(1);
                            }
                            if let Some(n_obj) = nodes.first_mut().and_then(|v| v.as_object_mut()) {
                                let meta = n_obj
                                    .entry("metadata")
                                    .or_insert_with(|| serde_json::json!({}));
                                if let Some(m_obj) = meta.as_object_mut() {
                                    m_obj
                                        .entry("compact_text")
                                        .or_insert_with(|| serde_json::Value::String(ct));
                                }
                            }
                        }
                    }
                }
            }
            let embedder = match (arg_value(&args, "--ollama-url"), arg_value(&args, "--model")) {
                (Some(base_url), Some(model)) => Some(EmbedderSpec::Ollama { base_url, model }),
                _ => None,
            };
            let cfg = McpConfig { db_path, embedder };
            match dispatch_tool(&cfg, tool, json_args) {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("{tool} error: {e}");
                    process::exit(1);
                }
            }
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            process::exit(1);
        }
    }
}