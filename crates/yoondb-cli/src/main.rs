use std::env;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process;
use std::str::FromStr;

use yoondb_cli::agent::{bridge, connect, hook};
use yoondb_cli::maintenance::{run_compact, run_repair, with_repair_hint};
use yoondb_cli::mcp::{dispatch_tool, handle_stdio, EmbedderSpec, McpConfig};
use yoondb_cli::server::{check_not_served, run_server, ServeConfig};
use yoondb_core::{
    default_audit_log_path, read_audit_file, render_diff_capsule, render_snapshot_capsule,
    ActorType, AuditRecord, YoonDb,
};
use yoondb_embed::{sync_pending_embeddings_lock_free, OllamaEmbedder};

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// 지정한 Ollama, 지정한 내장 모델 폴더, 실행 파일 옆에 설치된 내장 모델 순으로 고른다.
fn embedder_from_args(args: &[String]) -> Option<EmbedderSpec> {
    match (arg_value(args, "--ollama-url"), arg_value(args, "--model")) {
        (Some(base_url), Some(model)) => Some(EmbedderSpec::Ollama { base_url, model }),
        _ => local_embedder(arg_value(args, "--model-dir").map(PathBuf::from)),
    }
}

#[cfg(feature = "local-embed")]
fn local_embedder(requested: Option<PathBuf>) -> Option<EmbedderSpec> {
    let dir = match &requested {
        Some(dir) => dir.clone(),
        None => yoondb_embed::LocalEmbedder::default_dir().filter(|d| d.is_dir())?,
    };
    match yoondb_embed::LocalEmbedder::load(&dir) {
        Ok(model) => Some(EmbedderSpec::Local(std::sync::Arc::new(model))),
        Err(e) if requested.is_none() => {
            eprintln!("{e}; searching by words only");
            None
        }
        Err(e) => {
            eprintln!("{e}");
            process::exit(1);
        }
    }
}

#[cfg(not(feature = "local-embed"))]
fn local_embedder(requested: Option<PathBuf>) -> Option<EmbedderSpec> {
    if requested.is_some() {
        eprintln!("{NO_LOCAL_EMBED}");
        process::exit(1);
    }
    None
}

#[cfg(feature = "local-embed")]
fn install_model(args: &[String]) -> Result<String, String> {
    let dir = arg_value(args, "--model-dir")
        .map(PathBuf::from)
        .or_else(yoondb_embed::LocalEmbedder::default_dir)
        .ok_or("cannot find the program folder: pass --model-dir")?;
    yoondb_embed::install_model(&dir).map_err(|e| e.to_string())?;
    Ok(format!("KoEn-E5-Tiny (Apache-2.0) is ready in {}", dir.display()))
}

#[cfg(not(feature = "local-embed"))]
fn install_model(_args: &[String]) -> Result<String, String> {
    Err(NO_LOCAL_EMBED.to_string())
}

#[cfg(not(feature = "local-embed"))]
const NO_LOCAL_EMBED: &str = "this build has no built-in embedding model (build with --features local-embed)";

fn usage_text() -> &'static str {
    "Usage:\n\
  yoondb connect [--root <folder>] [--db <file.ydb>] [--port 4117] [--dry-run] (gives Claude Code and agy your rules in this folder and below)\n\
  yoondb disconnect [--dry-run] (takes YoonDB out of their settings; the memory stays)\n\
  yoondb serve --db <file.ydb> [--host 127.0.0.1] [--port 4100] [--api-key <key>] [--audit-log <path.jsonl>] [--no-audit-log] [--allow-anonymous-writes] [--no-ui] [--require-approval] [--backup-days <n>] [--model-dir <dir> | --ollama-url <url> --model <name>]\n\
  yoondb audit --db <file.ydb> [--actor-id <id>] [--op <op>] [--limit 20] [--audit-log <path.jsonl>] [--endpoint <url>] [--api-key <key>] [--json]\n\
  yoondb mcp --db <file.ydb> [--model-dir <dir> | --ollama-url <url> --model <name>]\n\
  yoondb install-model [--model-dir <dir>] (downloads the built-in Korean/English embedding model next to the program; used automatically from then on)\n\
  yoondb capsule --db <file.ydb> [--branch main] [--from <id> --to <id>]\n\
  yoondb sync --db <file.ydb> --ollama-url <url> --model <name> [--branch main]\n\
  yoondb compact --db <file.ydb> [--drop-history] [--no-backup] [--actor-id <id>] [--endpoint <url>] [--api-key <key>] (--drop-history keeps only each branch's current state and writes <db>.pre-compact-<ts>.bak first)\n\
  yoondb repair --db <file.ydb> (truncates at the first damaged frame; the original is kept as <db>.corrupt-<ts>.bak)\n\
  yoondb commit --db <file.ydb> --json <json|-> [--compact-text <text>] [--actor-id <id>] [--actor-type <type>] [--session-id <id>] [--require-actor-id] [--endpoint <url>] [--api-key <key>] (single-node --compact-text only; use per-node metadata.compact_text for batches)\n\
  yoondb query --db <file.ydb> --json <json|->\n\
  yoondb compile --db <file.ydb> [--json <json|->] [--profile agent|small_llm|compact] [--format markdown|dense|xml] [--max-per-tag N] [--no-1hop] [--stable-prefix] [--actor-id <id>] [--actor-type <type>] [--session-id <id>] [--endpoint <url>] [--api-key <key>]"
}

fn http_proxy_post(
    endpoint: &str,
    path: &str,
    api_key: Option<&str>,
    actor_id: Option<&str>,
    actor_type: Option<&str>,
    session_id: Option<&str>,
    body: &serde_json::Value,
) -> Result<String, String> {
    let url = format!("{}{}", endpoint.trim_end_matches('/'), path);
    let mut req = ureq::post(&url).set("Content-Type", "application/json");
    if let Some(key) = api_key.filter(|s| !s.trim().is_empty()) {
        req = req.set("Authorization", &format!("Bearer {}", key.trim()));
    }
    if let Some(aid) = actor_id.filter(|s| !s.trim().is_empty()) {
        req = req.set("X-YoonDB-Actor-Id", aid.trim());
    }
    if let Some(atype) = actor_type.filter(|s| !s.trim().is_empty()) {
        req = req.set("X-YoonDB-Actor-Type", atype.trim());
    }
    if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
        req = req.set("X-YoonDB-Session-Id", sid.trim());
    }
    match req.send_json(body.clone()) {
        Ok(resp) => resp
            .into_string()
            .map_err(|e| format!("failed to read server response: {e}")),
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            Err(format!("server returned HTTP {code}: {text}"))
        }
        Err(e) => Err(format!("request to {url} failed: {e}")),
    }
}

fn http_proxy_get_audit(
    endpoint: &str,
    api_key: Option<&str>,
    limit: usize,
    actor_id: Option<&str>,
    op: Option<&str>,
) -> Result<Vec<AuditRecord>, String> {
    let mut query = format!("limit={limit}");
    if let Some(aid) = actor_id.filter(|s| !s.trim().is_empty()) {
        query.push_str(&format!("&actor_id={}", aid.trim()));
    }
    if let Some(o) = op.filter(|s| !s.trim().is_empty()) {
        query.push_str(&format!("&op={}", o.trim()));
    }
    let url = format!("{}/v1/audit?{query}", endpoint.trim_end_matches('/'));
    let mut req = ureq::get(&url);
    if let Some(key) = api_key.filter(|s| !s.trim().is_empty()) {
        req = req.set("Authorization", &format!("Bearer {}", key.trim()));
    }
    match req.call() {
        Ok(resp) => {
            let text = resp
                .into_string()
                .map_err(|e| format!("failed to read audit response: {e}"))?;
            serde_json::from_str(&text).map_err(|e| format!("invalid audit JSON: {e}"))
        }
        Err(ureq::Error::Status(code, resp)) => {
            let text = resp.into_string().unwrap_or_default();
            Err(format!("server returned HTTP {code}: {text}"))
        }
        Err(e) => Err(format!("request to {url} failed: {e}")),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("{}", usage_text());
        process::exit(1);
    }
    if has_flag(&args, "--help") || has_flag(&args, "-h") {
        println!("{}", usage_text());
        return;
    }

    let db_path = PathBuf::from(arg_value(&args, "--db").unwrap_or_else(|| "soul.ydb".to_string()));
    let branch = arg_value(&args, "--branch").unwrap_or_else(|| "main".to_string());
    let endpoint = arg_value(&args, "--endpoint")
        .or_else(|| env::var("YOONDB_ENDPOINT").ok())
        .filter(|s| !s.trim().is_empty());
    let api_key = arg_value(&args, "--api-key")
        .or_else(|| env::var("YOONDB_API_KEY").ok())
        .filter(|s| !s.trim().is_empty());
    let actor_id_arg = arg_value(&args, "--actor-id")
        .or_else(|| env::var("YOONDB_ACTOR_ID").ok())
        .filter(|s| !s.trim().is_empty());
    let actor_type_arg = arg_value(&args, "--actor-type").filter(|s| !s.trim().is_empty());
    let session_id_arg = arg_value(&args, "--session-id").filter(|s| !s.trim().is_empty());

    match args[1].as_str() {
        "--version" | "-V" => {
            println!("yoondb {}", env!("CARGO_PKG_VERSION"));
        }
        "install-model" => match install_model(&args) {
            Ok(message) => println!("{message}"),
            Err(e) => {
                eprintln!("install-model error: {e}");
                process::exit(1);
            }
        },
        "serve" => {
            let host = arg_value(&args, "--host").unwrap_or_else(|| "127.0.0.1".to_string());
            let port: u16 = arg_value(&args, "--port")
                .and_then(|s| s.parse().ok())
                .unwrap_or(4100);
            let audit_log_path = arg_value(&args, "--audit-log").map(PathBuf::from);
            let no_audit_log = has_flag(&args, "--no-audit-log");
            let allow_anonymous_writes = has_flag(&args, "--allow-anonymous-writes");
            let no_ui = has_flag(&args, "--no-ui");
            let require_approval = has_flag(&args, "--require-approval");
            let embedder = embedder_from_args(&args);
            let backup_days = match arg_value(&args, "--backup-days").map(|s| s.parse()) {
                None => 14,
                Some(Ok(days)) => days,
                Some(Err(_)) => {
                    eprintln!("--backup-days needs a number (0 turns daily backups off)");
                    process::exit(1);
                }
            };
            let cfg = ServeConfig {
                db_path,
                host,
                port,
                api_key,
                audit_log_path,
                no_audit_log,
                allow_anonymous_writes,
                no_ui,
                require_approval,
                embedder,
                backup_days,
            };
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|e| {
                eprintln!("tokio runtime error: {e}");
                process::exit(1);
            });
            if let Err(e) = rt.block_on(run_server(cfg)) {
                eprintln!("serve error: {e}");
                process::exit(1);
            }
        }
        "audit" => {
            let limit: usize = arg_value(&args, "--limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(20);
            let op_filter = arg_value(&args, "--op");
            let records = match endpoint {
                Some(ep) => http_proxy_get_audit(
                    &ep,
                    api_key.as_deref(),
                    limit,
                    actor_id_arg.as_deref(),
                    op_filter.as_deref(),
                ),
                None => {
                    let log_path = arg_value(&args, "--audit-log")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| default_audit_log_path(&db_path));
                    read_audit_file(
                        &log_path,
                        limit,
                        actor_id_arg.as_deref(),
                        op_filter.as_deref(),
                    )
                    .map_err(|e| format!("audit read error: {e}"))
                }
            };
            match records {
                Ok(list) => {
                    if has_flag(&args, "--json") {
                        println!("{}", serde_json::to_string_pretty(&list).unwrap());
                    } else if list.is_empty() {
                        println!("(no audit entries)");
                    } else {
                        println!(
                            "{:<20}  {:<7}  {:<9}  {:<24}  {:<6}  {}",
                            "TS", "OP", "TRANSPORT", "ACTOR_ID", "STATUS", "NODES/HASH"
                        );
                        for r in list {
                            let detail = if let Some(ph) = r.prefix_hash {
                                format!("prefix={ph}")
                            } else if !r.node_ids.is_empty() {
                                r.node_ids.join(",")
                            } else if let Some(err) = r.error {
                                format!("err={err}")
                            } else {
                                "-".to_string()
                            };
                            println!(
                                "{:<20}  {:<7}  {:<9}  {:<24}  {:<6}  {}",
                                r.ts, r.op, r.transport, r.actor_id, r.status, detail
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    process::exit(1);
                }
            }
        }
        "connect" | "disconnect" => {
            let dry_run = has_flag(&args, "--dry-run");
            let port = arg_value(&args, "--port").map(|s| s.parse());
            let result = match port {
                Some(Err(_)) => Err("--port needs a number".to_string()),
                _ if args[1] == "disconnect" => connect::disconnect(dry_run),
                port => connect::connect(&connect::Options {
                    root: arg_value(&args, "--root").map(PathBuf::from),
                    db: arg_value(&args, "--db").map(PathBuf::from),
                    port: port.and_then(Result::ok),
                    dry_run,
                }),
            };
            if let Err(e) = result {
                eprintln!("{} error: {e}", args[1]);
                process::exit(1);
            }
        }
        "hook" => match args.get(2).and_then(|name| hook::Agent::parse(name)) {
            Some(agent) => hook::run(agent),
            None => {
                eprintln!("usage: yoondb hook <claude|agy>");
                process::exit(2);
            }
        },
        "bridge" => {
            if let Err(e) = bridge::run() {
                eprintln!("bridge error: {e}");
                process::exit(1);
            }
        }
        "mcp" => {
            if let Err(e) = check_not_served(&db_path) {
                eprintln!("{e}");
                process::exit(1);
            }
            let embedder = embedder_from_args(&args);
            let cfg = McpConfig { db_path, embedder };
            let stdin = io::stdin();
            let stdout = io::stdout();
            if let Err(e) = handle_stdio(stdin.lock(), stdout.lock(), &cfg) {
                eprintln!("mcp server error: {e}");
                process::exit(1);
            }
        }
        "capsule" => {
            if let Err(e) = check_not_served(&db_path) {
                eprintln!("{e}");
                process::exit(1);
            }
            let db = YoonDb::open(&db_path).unwrap_or_else(|e| {
                eprintln!("{}", with_repair_hint(&format!("open error: {e}"), &db_path));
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
        "compact" => {
            let drop_history = has_flag(&args, "--drop-history");
            let backup = !has_flag(&args, "--no-backup");
            let result = match &endpoint {
                Some(ep) => http_proxy_post(
                    ep,
                    "/v1/compact",
                    api_key.as_deref(),
                    actor_id_arg.as_deref(),
                    actor_type_arg.as_deref(),
                    session_id_arg.as_deref(),
                    &serde_json::json!({ "drop_history": drop_history, "no_backup": !backup }),
                ),
                None => check_not_served(&db_path).and_then(|()| {
                    if !db_path.exists() {
                        return Err(format!("database not found: {}", db_path.display()));
                    }
                    let mut db = YoonDb::open(&db_path)
                        .map_err(|e| with_repair_hint(&format!("open error: {e}"), &db_path))?;
                    run_compact(&mut db, &db_path, drop_history, backup)
                        .and_then(|v| serde_json::to_string_pretty(&v).map_err(|e| e.to_string()))
                }),
            };
            match result {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("compact error: {e}");
                    process::exit(1);
                }
            }
        }
        "repair" => {
            let result = check_not_served(&db_path).and_then(|()| {
                if !db_path.exists() {
                    return Err(format!("database not found: {}", db_path.display()));
                }
                run_repair(&db_path)
                    .and_then(|v| serde_json::to_string_pretty(&v).map_err(|e| e.to_string()))
            });
            match result {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("repair error: {e}");
                    process::exit(1);
                }
            }
        }
        "sync" => {
            if let Err(e) = check_not_served(&db_path) {
                eprintln!("{e}");
                process::exit(1);
            }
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
            let cmd = args[1].as_str();
            let tool = match cmd {
                "commit" => "ydb_commit",
                "query" => "ydb_query_hybrid",
                _ => "ydb_compile_context",
            };
            let has_compile_flags = cmd == "compile"
                && args.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "--profile"
                            | "--format"
                            | "--project"
                            | "--query"
                            | "--max-per-tag"
                            | "--no-1hop"
                            | "--stable-prefix"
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
            let mut json_args: serde_json::Value =
                serde_json::from_str(&raw_json).unwrap_or_else(|e| {
                    eprintln!("invalid JSON: {e}");
                    process::exit(1);
                });
            if let Some(obj) = json_args.as_object_mut() {
                if cmd == "compile" {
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
                    if let Some(mpt) =
                        arg_value(&args, "--max-per-tag").and_then(|s| s.parse::<usize>().ok())
                    {
                        obj.insert("max_per_tag".to_string(), serde_json::json!(mpt));
                    }
                    if has_flag(&args, "--no-1hop") {
                        obj.insert("include_1hop".to_string(), serde_json::Value::Bool(false));
                    }
                    if has_flag(&args, "--stable-prefix") {
                        obj.insert(
                            "stable_prefix_sort".to_string(),
                            serde_json::Value::Bool(true),
                        );
                    }
                } else if cmd == "commit" {
                    if let Some(ct) =
                        arg_value(&args, "--compact-text").filter(|s| !s.trim().is_empty())
                    {
                        if let Some(nodes) =
                            obj.get_mut("upsert_nodes").and_then(|v| v.as_array_mut())
                        {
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

                if cmd == "commit" || cmd == "compile" {
                    if let Some(aid) = &actor_id_arg {
                        obj.entry("actor_id".to_string())
                            .or_insert_with(|| serde_json::Value::String(aid.clone()));
                    }
                    if let Some(atype) = &actor_type_arg {
                        let parsed = ActorType::from_str(atype).unwrap_or(ActorType::Unknown);
                        obj.entry("actor_type".to_string())
                            .or_insert_with(|| serde_json::Value::String(parsed.as_str().into()));
                    }
                    if let Some(sid) = &session_id_arg {
                        obj.entry("session_id".to_string())
                            .or_insert_with(|| serde_json::Value::String(sid.clone()));
                    }
                }
            }

            if let Some(ep) = &endpoint {
                if cmd == "commit" || cmd == "compile" {
                    let route = if cmd == "commit" {
                        "/v1/commit"
                    } else {
                        "/v1/compile"
                    };
                    match http_proxy_post(
                        ep,
                        route,
                        api_key.as_deref(),
                        actor_id_arg.as_deref(),
                        actor_type_arg.as_deref(),
                        session_id_arg.as_deref(),
                        &json_args,
                    ) {
                        Ok(out) => {
                            println!("{out}");
                            return;
                        }
                        Err(e) => {
                            eprintln!("{cmd} remote error: {e}");
                            process::exit(1);
                        }
                    }
                }
            }

            if cmd == "commit" {
                let has_actor = json_args
                    .get("actor_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some();
                if !has_actor {
                    if has_flag(&args, "--require-actor-id") {
                        eprintln!(
                            "actor_id is required when --require-actor-id is set (pass --actor-id, body.actor_id, or YOONDB_ACTOR_ID)"
                        );
                        process::exit(1);
                    }
                    if let Some(obj) = json_args.as_object_mut() {
                        obj.insert(
                            "actor_id".to_string(),
                            serde_json::Value::String("cli:local".to_string()),
                        );
                    }
                }
            }

            if let Err(e) = check_not_served(&db_path) {
                eprintln!("{e}");
                process::exit(1);
            }

            let embedder = if cmd == "commit" { None } else { embedder_from_args(&args) };
            let cfg = McpConfig { db_path, embedder };
            match dispatch_tool(&cfg, tool, json_args) {
                Ok(out) => println!("{out}"),
                Err(e) => {
                    eprintln!("{}", with_repair_hint(&format!("{tool} error: {e}"), &cfg.db_path));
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
