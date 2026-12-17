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
                "Usage:\n  yoondb mcp --db <file.ydb> [--ollama-url <url> --model <name>]\n  yoondb capsule --db <file.ydb> [--branch main] [--from <id> --to <id>]\n  yoondb sync --db <file.ydb> --ollama-url <url> --model <name> [--branch main]\n  yoondb commit --db <file.ydb> --json <json|->\n  yoondb query --db <file.ydb> --json <json|->\n  yoondb compile --db <file.ydb> --json <json|->"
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
            let raw_json = match arg_value(&args, "--json") {
                Some(s) if s != "-" => s,
                _ => {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf).unwrap_or_else(|e| {
                        eprintln!("stdin error: {e}");
                        process::exit(1);
                    });
                    buf
                }
            };
            let json_args: serde_json::Value = serde_json::from_str(&raw_json).unwrap_or_else(|e| {
                eprintln!("invalid JSON: {e}");
                process::exit(1);
            });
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