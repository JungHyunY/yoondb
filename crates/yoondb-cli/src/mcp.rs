use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};
use yoondb_core::{
    default_audit_log_path, render_diff_capsule, render_snapshot_capsule, rfc3339_utc_now,
    ActorContext, ActorType, AuditLogger, AuditRecord, CompileRequest, Edge, EmbedStatus, Node,
    NodeStatus, NodeType, QueryIr, TxMutation, YoonDb,
};
use crate::recall::{recall, RecallArgs};
use yoondb_embed::{
    compile_context_lock_free, query_with_text_lock_free, sync_pending_embeddings_lock_free,
    EmbeddingProvider, OllamaEmbedder, OpenAiCompatEmbedder,
};

#[derive(Debug, Clone)]
pub enum EmbedderSpec {
    Ollama {
        base_url: String,
        model: String,
    },
    OpenAi {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    #[cfg(feature = "local-embed")]
    Local(std::sync::Arc<yoondb_embed::LocalEmbedder>),
}

impl EmbedderSpec {
    pub fn model(&self) -> &str {
        match self {
            EmbedderSpec::Ollama { model, .. } | EmbedderSpec::OpenAi { model, .. } => model,
            #[cfg(feature = "local-embed")]
            EmbedderSpec::Local(model) => model.model_id(),
        }
    }

    pub fn build_provider(&self, timeout_secs: u64) -> Box<dyn EmbeddingProvider> {
        match self {
            EmbedderSpec::Ollama { base_url, model } => {
                Box::new(OllamaEmbedder::new(base_url, model, timeout_secs))
            }
            EmbedderSpec::OpenAi {
                base_url,
                model,
                api_key,
            } => Box::new(OpenAiCompatEmbedder::new(
                base_url,
                model,
                api_key.clone(),
                timeout_secs,
            )),
            #[cfg(feature = "local-embed")]
            EmbedderSpec::Local(model) => Box::new(model.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpConfig {
    pub db_path: PathBuf,
    pub embedder: Option<EmbedderSpec>,
}

impl McpConfig {
    pub fn build_provider(&self) -> Option<Box<dyn EmbeddingProvider>> {
        self.embedder.as_ref().map(|spec| spec.build_provider(15))
    }
}

fn default_branch() -> String {
    "main".to_string()
}
fn default_node_status() -> NodeStatus {
    NodeStatus::Active
}

#[derive(Deserialize)]
struct CommitArgs {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    actor_id: Option<String>,
    #[serde(default)]
    actor_type: Option<ActorType>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    upsert_nodes: Vec<NodeArg>,
    #[serde(default)]
    delete_nodes: Vec<String>,
    #[serde(default)]
    upsert_edges: Vec<Edge>,
    #[serde(default)]
    delete_edges: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct NodeArg {
    pub(crate) id: String,
    node_type: Option<NodeType>,
    #[serde(default = "default_node_status")]
    status: NodeStatus,
    project: Option<String>,
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    metadata: Option<Value>,
    user_said: Option<String>,
    agent_added: Option<String>,
}

impl NodeArg {
    pub(crate) fn into_node(self, updated_at_ms: u64) -> Result<Node, String> {
        let (node_type, project) = require_destination(&self.id, self.node_type, self.project)?;
        let mut metadata = self.metadata.unwrap_or_else(|| json!({}));
        for (field, text) in [(USER_SAID, self.user_said), (AGENT_ADDED, self.agent_added)] {
            if let (Some(text), Some(fields)) = (text, metadata.as_object_mut()) {
                fields.insert(field.to_string(), json!(text.trim()));
            }
        }
        Ok(Node {
            id: self.id,
            node_type,
            status: self.status,
            project,
            title: self.title,
            content: self.content,
            tags: self.tags,
            metadata,
            embed_status: EmbedStatus::Pending,
            updated_at_ms,
        })
    }
}

#[derive(Deserialize)]
struct BranchArgs {
    new_branch: String,
    from_commit: u64,
}

#[derive(Deserialize)]
struct QueryArgs {
    #[serde(flatten)]
    ir: QueryIr,
    #[serde(default)]
    semantic_text: Option<String>,
}

#[derive(Deserialize)]
struct CapsuleArgs {
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    from_commit: Option<u64>,
    #[serde(default)]
    to_commit: Option<u64>,
}

#[derive(Deserialize)]
struct SyncArgs {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default = "default_batch")]
    batch_size: usize,
}

#[derive(Deserialize)]
struct CompileArgs {
    #[serde(flatten)]
    req: CompileRequest,
    #[serde(default)]
    semantic_text: Option<String>,
}

fn default_batch() -> usize {
    32
}

pub fn handle_stdio<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    cfg: &McpConfig,
) -> std::io::Result<()> {
    for line_res in reader.lines() {
        let line = line_res?;
        if line.trim().is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(writer, "{err_resp}")?;
                writer.flush()?;
                continue;
            }
        };

        // JSON-RPC 알림(id 없음)은 응답하지 않음
        let Some(id) = req.get("id").cloned() else {
            continue;
        };

        let method = req
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or_default();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "yoondb", "version": env!("CARGO_PKG_VERSION") }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match dispatch_tool(cfg, name, args) {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }),
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": err_msg }],
                            "isError": true
                        }
                    }),
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }),
        };

        writeln!(writer, "{resp}")?;
        writer.flush()?;
    }

    Ok(())
}

pub fn dispatch_tool(cfg: &McpConfig, name: &str, args: Value) -> Result<String, String> {
    match name {
        "ydb_commit" | "ydb_commit_node" => {
            let started = std::time::Instant::now();
            let normalized = if name == "ydb_commit_node" {
                let branch = args.get("branch").cloned().unwrap_or_else(|| json!("main"));
                let message = args.get("message").cloned().unwrap_or_else(|| json!(""));
                let actor_id = args.get("actor_id").cloned();
                let actor_type = args.get("actor_type").cloned();
                let session_id = args.get("session_id").cloned();
                let node_obj = args.get("node").cloned().unwrap_or_else(|| args.clone());
                let mut payload = json!({
                    "branch": branch,
                    "message": message,
                    "upsert_nodes": [node_obj],
                });
                if let Some(m) = payload.as_object_mut() {
                    if let Some(v) = actor_id {
                        m.insert("actor_id".to_string(), v);
                    }
                    if let Some(v) = actor_type {
                        m.insert("actor_type".to_string(), v);
                    }
                    if let Some(v) = session_id {
                        m.insert("session_id".to_string(), v);
                    }
                }
                payload
            } else {
                args
            };
            let parsed: CommitArgs =
                serde_json::from_value(normalized).map_err(|e| format!("invalid arguments: {e}"))?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let ts_rfc3339 = rfc3339_utc_now();

            let env_actor = std::env::var("YOONDB_ACTOR_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let raw_actor = parsed
                .actor_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(env_actor.as_deref())
                .unwrap_or("mcp-stdio");
            let actor = ActorContext::new(
                raw_actor,
                parsed.actor_type.unwrap_or(ActorType::Unknown),
                parsed.session_id.clone(),
                "mcp-stdio",
            )?;

            let mut node_ids = Vec::with_capacity(parsed.upsert_nodes.len());
            let mut mutations = Vec::new();
            for n in parsed.upsert_nodes {
                let mut node = n.into_node(now)?;
                node_ids.push(node.id.clone());
                actor.stamp_node_metadata(&mut node, &ts_rfc3339);
                mutations.push(TxMutation::UpsertNode(node));
            }
            for id in parsed.delete_nodes {
                mutations.push(TxMutation::DeleteNode(id));
            }
            for e in parsed.upsert_edges {
                mutations.push(TxMutation::UpsertEdge(e));
            }
            for id in parsed.delete_edges {
                mutations.push(TxMutation::DeleteEdge(id));
            }

            let node_count = node_ids.len();
            let mut db = YoonDb::open(&cfg.db_path).map_err(|e| e.to_string())?;
            let commit_res = db.commit(&parsed.branch, parsed.message, mutations);
            let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
            let logger = AuditLogger::open(default_audit_log_path(&cfg.db_path)).ok();
            match commit_res {
                Ok(commit_id) => {
                    if let Some(log) = logger {
                        let _ = log.log(&AuditRecord {
                            ts: ts_rfc3339,
                            op: "commit".to_string(),
                            transport: actor.transport.clone(),
                            actor_id: actor.actor_id.clone(),
                            actor_type: actor.actor_type,
                            session_id: actor.session_id.clone(),
                            node_ids: node_ids.clone(),
                            node_count,
                            prefix_hash: None,
                            status: "ok".to_string(),
                            error: None,
                            latency_ms,
                        });
                    }
                    Ok(json!({
                        "commit_id": commit_id,
                        "branch": parsed.branch,
                        "node_ids": node_ids,
                        "actor_id": actor.actor_id
                    })
                    .to_string())
                }
                Err(e) => {
                    let msg = e.to_string();
                    if let Some(log) = logger {
                        let _ = log.log(&AuditRecord {
                            ts: ts_rfc3339,
                            op: "commit".to_string(),
                            transport: actor.transport.clone(),
                            actor_id: actor.actor_id.clone(),
                            actor_type: actor.actor_type,
                            session_id: actor.session_id.clone(),
                            node_ids,
                            node_count,
                            prefix_hash: None,
                            status: "error".to_string(),
                            error: Some(msg.clone()),
                            latency_ms,
                        });
                    }
                    Err(msg)
                }
            }
        }
        "ydb_branch" => {
            let parsed: BranchArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            let mut db = YoonDb::open(&cfg.db_path).map_err(|e| e.to_string())?;
            let commit_id = db
                .create_branch(&parsed.new_branch, parsed.from_commit)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "branch": parsed.new_branch, "commit_id": commit_id }).to_string())
        }
        "ydb_query_hybrid" => {
            let parsed: QueryArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            let provider = cfg.build_provider();
            let resp = query_with_text_lock_free(
                &cfg.db_path,
                parsed.ir,
                parsed.semantic_text.as_deref(),
                provider.as_ref().map(|b| b.as_ref()),
            )
            .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())
        }
        "recall" => {
            let parsed: RecallArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            parsed.validate()?;
            let embedded = cfg.build_provider().and_then(|p| {
                let vector = p.embed_query(&parsed.query).ok()?;
                Some((p.model_id().to_string(), vector))
            });
            let db = YoonDb::open_read_only(&cfg.db_path).map_err(|e| e.to_string())?;
            recall(&db, &parsed, embedded).map(|r| r.text)
        }
        "ydb_diff_capsule" => {
            let parsed: CapsuleArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            let db = YoonDb::open_read_only(&cfg.db_path).map_err(|e| e.to_string())?;
            match (parsed.from_commit, parsed.to_commit) {
                (Some(from_c), Some(to_c)) => {
                    let diff = db.diff(from_c, to_c).map_err(|e| e.to_string())?;
                    Ok(render_diff_capsule(&diff))
                }
                _ => {
                    let branch = parsed.branch.unwrap_or_else(default_branch);
                    let snap = db.snapshot_branch(&branch).map_err(|e| e.to_string())?;
                    Ok(render_snapshot_capsule(&branch, &snap))
                }
            }
        }
        "ydb_sync_embeddings" => {
            let parsed: SyncArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            let provider = cfg
                .build_provider()
                .ok_or_else(|| "embedding endpoint not configured (--ollama-url)".to_string())?;
            let report = sync_pending_embeddings_lock_free(
                &cfg.db_path,
                &parsed.branch,
                provider.as_ref(),
                parsed.batch_size,
            )
            .map_err(|e| e.to_string())?;
            serde_json::to_string(&report).map_err(|e| e.to_string())
        }
        "ydb_compile_context" => {
            let parsed: CompileArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))?;
            let provider = cfg.build_provider();
            let compiled = compile_context_lock_free(
                &cfg.db_path,
                parsed.req,
                parsed.semantic_text.as_deref(),
                provider.as_ref().map(|b| b.as_ref()),
            )
            .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&compiled).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

pub(crate) const USER_SAID: &str = "user_said";
pub(crate) const AGENT_ADDED: &str = "agent_added";

/// 규칙과 결정은 사용자의 말에서 나온다. 에이전트가 잘못 풀거나 덧붙인 것을 승인할 때 알아볼 수 있도록
/// 사용자가 한 말과 에이전트가 보탠 것을 따로 밝히게 한다. 사용자가 한 말이 없으면 빈 글로 밝힌다.
pub(crate) fn require_origin(node: &Node) -> Result<(), String> {
    if !matches!(node.node_type, NodeType::Constraint | NodeType::Antipattern | NodeType::Decision) {
        return Ok(());
    }
    let id = &node.id;
    let said = node.metadata.get(USER_SAID).and_then(Value::as_str).ok_or_else(|| {
        format!("{id}: user_said is missing. Copy the user's own words exactly, without translating or rewording. If the user did not say this, set it to \"\"")
    })?;
    if !said.is_empty() && node.metadata.get(AGENT_ADDED).is_none() {
        return Err(format!(
            "{id}: agent_added is missing. List what the entry says beyond the user's words: your reading of an unclear word, methods, file names, numbers. If nothing, set it to \"\""
        ));
    }
    Ok(())
}

/// 종류를 빼면 규칙으로, 프로젝트를 빼면 어느 프로젝트에도 전달되지 않는다. 조용히 기본값을 넣지 않고 되묻는다.
fn require_destination(
    id: &str,
    node_type: Option<NodeType>,
    project: Option<String>,
) -> Result<(NodeType, String), String> {
    let kinds = || ENTRY_KINDS.map(|(kind, _)| kind).join(", ");
    // note도 규칙으로 전달되지 않으므로 종류를 빼먹은 것과 같다.
    let node_type = node_type
        .filter(|kind| *kind != NodeType::Note)
        .ok_or_else(|| format!("{id}: node_type is missing or \"note\". Set it to one of: {}", kinds()))?;
    let project = project.filter(|p| !p.trim().is_empty()).ok_or_else(|| {
        format!("{id}: project is missing. Set it to the project folder name, or * for every project")
    })?;
    Ok((node_type, project))
}

const ENTRY_KINDS: [(&str, &str); 5] = [
    ("constraint", "a rule that must be followed"),
    ("antipattern", "something that must not be done"),
    ("decision", "what the user decided and why"),
    ("fact", "background that is not visible in the code"),
    ("exemplar", "an example of input and output"),
];

fn entry_schema() -> Value {
    json!({
        "type": "object",
        "required": ["id", "node_type", "project", "title", "content"],
        "properties": {
            "id": { "type": "string", "description": "Reuse the id of an entry to update it" },
            "node_type": {
                "type": "string",
                "enum": ENTRY_KINDS.map(|(kind, _)| kind),
                "description": ENTRY_KINDS.map(|(kind, meaning)| format!("{kind}: {meaning}")).join("; ")
            },
            "project": { "type": "string", "description": "Project folder name, or * for every project" },
            "title": { "type": "string" },
            "content": { "type": "string" },
            "user_said": { "type": "string", "description": "Required for constraint, antipattern and decision: the user's own words, copied exactly. \"\" if the user did not say this" },
            "agent_added": { "type": "string", "description": "Required with user_said: what the entry says beyond those words (your reading of an unclear word, methods, file names, numbers), in the user's language. \"\" if nothing" },
            "tags": { "type": "array", "items": { "type": "string" } },
            "metadata": { "type": "object" }
        }
    })
}

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "recall",
            "description": "Look up what is already known: rules, decisions and facts, both shared and for one project. Use this first for any question.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "What you want to know, in plain words" },
                    "project": { "type": "string", "description": "Project folder name. Leave out to search shared entries only" },
                    "limit": { "type": "integer", "default": 5, "maximum": 20 }
                }
            }
        },
        {
            "name": "ydb_commit",
            "description": "Atomically commit node/edge mutations to a YoonDB branch. Include actor_id and actor_type for audit attribution.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "branch": { "type": "string", "default": "main" },
                    "message": { "type": "string" },
                    "actor_id": { "type": "string", "description": "Unique agent or model identifier (e.g. claude-code:sonnet-4, ollama:gemma4:31b)" },
                    "actor_type": { "type": "string", "enum": ["agent", "model", "user", "service", "unknown"], "default": "unknown" },
                    "session_id": { "type": "string" },
                    "upsert_nodes": { "type": "array", "items": entry_schema() },
                    "delete_nodes": { "type": "array", "items": { "type": "string" } },
                    "upsert_edges": { "type": "array" },
                    "delete_edges": { "type": "array", "items": { "type": "string" } }
                }
            }
        },
        {
            "name": "ydb_commit_node",
            "description": "Commit a single node with required actor_id attribution for audit logging.",
            "inputSchema": {
                "type": "object",
                "required": ["node"],
                "properties": {
                    "branch": { "type": "string", "default": "main" },
                    "message": { "type": "string" },
                    "actor_id": { "type": "string", "description": "Unique agent or model identifier (e.g. claude-code:sonnet-4, ollama:gemma4:31b)" },
                    "actor_type": { "type": "string", "enum": ["agent", "model", "user", "service", "unknown"], "default": "unknown" },
                    "session_id": { "type": "string" },
                    "node": entry_schema()
                }
            }
        },
        {
            "name": "ydb_branch",
            "description": "Create a CoW branch from a specific commit_id.",
            "inputSchema": {
                "type": "object",
                "required": ["new_branch", "from_commit"],
                "properties": {
                    "new_branch": { "type": "string" },
                    "from_commit": { "type": "integer" }
                }
            }
        },
        {
            "name": "ydb_query_hybrid",
            "description": "Run structured filter + BM25 + semantic vector RRF hybrid search.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "branch": { "type": "string", "default": "main" },
                    "as_of": { "type": "integer" },
                    "filter": { "type": "object" },
                    "lexical": { "type": "string" },
                    "semantic_text": { "type": "string" },
                    "limit": { "type": "integer", "default": 10 }
                }
            }
        },
        {
            "name": "ydb_diff_capsule",
            "description": "Export Spartan Markdown context capsule for a branch snapshot or commit diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "branch": { "type": "string", "default": "main" },
                    "from_commit": { "type": "integer" },
                    "to_commit": { "type": "integer" }
                }
            }
        },
        {
            "name": "ydb_sync_embeddings",
            "description": "Embed pending nodes outside DB lock and commit VectorPatch frames.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "branch": { "type": "string", "default": "main" },
                    "batch_size": { "type": "integer", "default": 32 }
                }
            }
        },
        {
            "name": "ydb_compile_context",
            "description": "Compile deterministic, token-budgeted context (Constraint, Antipattern, Exemplar, Core Context) in Markdown, Dense, or Xml format.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "profile": { "type": "string", "enum": ["agent", "small_llm", "compact"], "default": "agent" },
                    "format": { "type": "string", "enum": ["markdown", "dense", "xml"] },
                    "branch": { "type": "string", "default": "main" },
                    "as_of": { "type": "integer" },
                    "project": { "type": "string" },
                    "query": { "type": "string" },
                    "semantic_text": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "max_rules": { "type": "integer" },
                    "limit": { "type": "integer", "default": 6 },
                    "max_context": { "type": "integer" },
                    "max_antipatterns": { "type": "integer", "default": 3 },
                    "max_exemplars": { "type": "integer", "default": 2 },
                    "max_per_tag": { "type": "integer" },
                    "include_1hop": { "type": "boolean" },
                    "max_hops": { "type": "integer", "default": 1 },
                    "max_tokens": { "type": "integer", "default": 1500 },
                    "stable_prefix_sort": { "type": "boolean" },
                    "max_node_tokens": { "type": "integer" },
                    "prefer_compact_text": { "type": "boolean" }
                }
            }
        }
    ])
}