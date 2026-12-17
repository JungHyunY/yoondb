use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use yoondb_core::{
    format_node_for_embedding, render_diff_capsule, render_snapshot_capsule, Edge, EmbedStatus,
    Node, NodeStatus, NodeType, QueryIr, TxMutation, VectorPatch, YoonDb,
};
use yoondb_embed::{
    query_with_text, sync_pending_embeddings_in_process, EmbeddingProvider, OllamaEmbedder,
    OpenAiCompatEmbedder,
};

pub struct YdbHandle {
    db: YoonDb,
    embedder: Option<Box<dyn EmbeddingProvider>>,
}

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
enum EmbedderConfigDto {
    Ollama {
        base_url: String,
        model: String,
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
    },
    Openai {
        base_url: String,
        model: String,
        #[serde(default)]
        api_key: Option<String>,
        #[serde(default = "default_timeout")]
        timeout_secs: u64,
    },
}

#[derive(Deserialize)]
struct OpenConfigDto {
    #[serde(default)]
    embedder: Option<EmbedderConfigDto>,
}

fn default_timeout() -> u64 {
    15
}
fn default_branch() -> String {
    "main".to_string()
}
fn default_commit_msg() -> String {
    "commit".to_string()
}
fn default_node_type() -> NodeType {
    NodeType::Note
}
fn default_node_status() -> NodeStatus {
    NodeStatus::Active
}
fn default_project() -> String {
    "default".to_string()
}
fn default_embed_status() -> EmbedStatus {
    EmbedStatus::Pending
}
fn default_metadata() -> serde_json::Value {
    json!({})
}

#[derive(Deserialize)]
struct NodeInputDto {
    id: String,
    #[serde(default = "default_node_type")]
    node_type: NodeType,
    #[serde(default = "default_node_status")]
    status: NodeStatus,
    #[serde(default = "default_project")]
    project: String,
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default = "default_metadata")]
    metadata: serde_json::Value,
    #[serde(default = "default_embed_status")]
    embed_status: EmbedStatus,
    #[serde(default)]
    updated_at_ms: Option<u64>,
}

impl From<NodeInputDto> for Node {
    fn from(dto: NodeInputDto) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            id: dto.id,
            node_type: dto.node_type,
            status: dto.status,
            project: dto.project,
            title: dto.title,
            content: dto.content,
            tags: dto.tags,
            metadata: dto.metadata,
            embed_status: dto.embed_status,
            updated_at_ms: dto.updated_at_ms.unwrap_or(now),
        }
    }
}

#[derive(Deserialize)]
struct CommitRequestDto {
    #[serde(default = "default_branch")]
    branch: String,
    #[serde(default = "default_commit_msg")]
    message: String,
    #[serde(default)]
    upsert_nodes: Vec<NodeInputDto>,
    #[serde(default)]
    delete_nodes: Vec<String>,
    #[serde(default)]
    upsert_edges: Vec<Edge>,
    #[serde(default)]
    delete_edges: Vec<String>,
}

#[derive(Deserialize)]
struct BranchRequestDto {
    new_branch: String,
    from_commit: u64,
}

#[derive(Deserialize)]
struct QueryRequestDto {
    #[serde(flatten)]
    ir: QueryIr,
    #[serde(default)]
    semantic_text: Option<String>,
}

#[derive(Deserialize)]
struct CapsuleRequestDto {
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    from_commit: Option<u64>,
    #[serde(default)]
    to_commit: Option<u64>,
}

fn reset_err(err_out: *mut *mut c_char) {
    if !err_out.is_null() {
        unsafe {
            *err_out = ptr::null_mut();
        }
    }
}

fn write_err(err_out: *mut *mut c_char, msg: impl Into<String>) {
    if !err_out.is_null() {
        let sanitized = msg.into().replace('\0', " ");
        if let Ok(cstr) = CString::new(sanitized) {
            unsafe {
                *err_out = cstr.into_raw();
            }
        }
    }
}

fn into_c_json<T: Serialize>(value: &T, err_out: *mut *mut c_char) -> *mut c_char {
    match serde_json::to_string(value) {
        Ok(s) => match CString::new(s.replace('\0', " ")) {
            Ok(c) => c.into_raw(),
            Err(e) => {
                write_err(err_out, e.to_string());
                ptr::null_mut()
            }
        },
        Err(e) => {
            write_err(err_out, e.to_string());
            ptr::null_mut()
        }
    }
}

unsafe fn read_c_str<'a>(ptr: *const c_char) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err("null pointer argument".to_string());
    }
    CStr::from_ptr(ptr)
        .to_str()
        .map_err(|e| format!("invalid UTF-8 string: {e}"))
}

fn build_embedder(cfg: EmbedderConfigDto) -> Box<dyn EmbeddingProvider> {
    match cfg {
        EmbedderConfigDto::Ollama {
            base_url,
            model,
            timeout_secs,
        } => Box::new(OllamaEmbedder::new(base_url, model, timeout_secs)),
        EmbedderConfigDto::Openai {
            base_url,
            model,
            api_key,
            timeout_secs,
        } => Box::new(OpenAiCompatEmbedder::new(
            base_url,
            model,
            api_key,
            timeout_secs,
        )),
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_open(
    path: *const c_char,
    config_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut YdbHandle {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<YdbHandle, String> {
        let path_str = read_c_str(path)?;
        let embedder = if config_json.is_null() {
            None
        } else {
            let raw = read_c_str(config_json)?;
            if raw.trim().is_empty() {
                None
            } else {
                let parsed: OpenConfigDto =
                    serde_json::from_str(raw).map_err(|e| format!("invalid config_json: {e}"))?;
                parsed.embedder.map(build_embedder)
            }
        };

        let db = YoonDb::open(path_str).map_err(|e| e.to_string())?;
        Ok(YdbHandle { db, embedder })
    }));

    match result {
        Ok(Ok(handle)) => Box::into_raw(Box::new(handle)),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic across FFI boundary in ydb_open");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_close(handle: *mut YdbHandle) {
    if !handle.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(handle));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(CString::from_raw(ptr));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_commit_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle
            .as_mut()
            .ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: CommitRequestDto =
            serde_json::from_str(raw).map_err(|e| format!("invalid commit JSON: {e}"))?;

        let mut mutations = Vec::new();
        for n in req.upsert_nodes {
            mutations.push(TxMutation::UpsertNode(n.into()));
        }
        for id in req.delete_nodes {
            mutations.push(TxMutation::DeleteNode(id));
        }
        for e in req.upsert_edges {
            mutations.push(TxMutation::UpsertEdge(e));
        }
        for id in req.delete_edges {
            mutations.push(TxMutation::DeleteEdge(id));
        }

        let commit_id = h
            .db
            .commit(&req.branch, req.message, mutations)
            .map_err(|e| e.to_string())?;
        Ok(json!({ "commit_id": commit_id, "branch": req.branch }))
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_commit_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_branch_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle
            .as_mut()
            .ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: BranchRequestDto =
            serde_json::from_str(raw).map_err(|e| format!("invalid branch JSON: {e}"))?;
        let commit_id = h
            .db
            .create_branch(&req.new_branch, req.from_commit)
            .map_err(|e| e.to_string())?;
        Ok(json!({ "branch": req.new_branch, "commit_id": commit_id }))
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_branch_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_query_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle
            .as_ref()
            .ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: QueryRequestDto =
            serde_json::from_str(raw).map_err(|e| format!("invalid query JSON: {e}"))?;
        let provider_ref = h.embedder.as_ref().map(|b| b.as_ref());
        let resp = query_with_text(&h.db, req.ir, req.semantic_text.as_deref(), provider_ref)
            .map_err(|e| e.to_string())?;
        serde_json::to_value(resp).map_err(|e| e.to_string())
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_query_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_diff_capsule_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle
            .as_ref()
            .ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: CapsuleRequestDto =
            serde_json::from_str(raw).map_err(|e| format!("invalid capsule JSON: {e}"))?;

        let markdown = match (req.from_commit, req.to_commit) {
            (Some(from_c), Some(to_c)) => {
                let diff = h.db.diff(from_c, to_c).map_err(|e| e.to_string())?;
                render_diff_capsule(&diff)
            }
            _ => {
                let branch = req.branch.unwrap_or_else(default_branch);
                let snap = h.db.snapshot_branch(&branch).map_err(|e| e.to_string())?;
                render_snapshot_capsule(&branch, &snap)
            }
        };
        Ok(json!({ "markdown": markdown }))
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_diff_capsule_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_sync_embeddings(
    handle: *mut YdbHandle,
    branch: *const c_char,
    batch_size: u32,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle
            .as_mut()
            .ok_or_else(|| "null handle".to_string())?;
        let branch_str = if branch.is_null() {
            "main"
        } else {
            read_c_str(branch)?
        };
        let provider = h
            .embedder
            .as_ref()
            .ok_or_else(|| "embedding provider not configured".to_string())?;
        let report = sync_pending_embeddings_in_process(
            &mut h.db,
            branch_str,
            provider.as_ref(),
            batch_size as usize,
        )
        .map_err(|e| e.to_string())?;
        serde_json::to_value(report).map_err(|e| e.to_string())
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_sync_embeddings");
            ptr::null_mut()
        }
    }
}

#[derive(Deserialize)]
struct PendingEmbedRequestDto {
    #[serde(default = "default_branch")]
    branch: String,
    model_id: String,
    #[serde(default = "default_batch_size")]
    batch_size: usize,
}

fn default_batch_size() -> usize {
    8
}

#[derive(Deserialize)]
struct VectorPatchInputDto {
    node_id: String,
    node_lsn: u64,
    model_id: String,
    values: Vec<f32>,
}

#[no_mangle]
pub unsafe extern "C" fn ydb_pending_embeddings_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle.as_ref().ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: PendingEmbedRequestDto =
            serde_json::from_str(raw).map_err(|e| format!("invalid pending request: {e}"))?;
        let pending = h
            .db
            .pending_embeddings(&req.branch, &req.model_id, req.batch_size)
            .map_err(|e| e.to_string())?;
        let items: Vec<serde_json::Value> = pending
            .into_iter()
            .map(|(lsn, node)| {
                json!({
                    "node_lsn": lsn,
                    "node_id": node.id,
                    "text": format_node_for_embedding(&node),
                })
            })
            .collect();
        Ok(json!({ "items": items }))
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_pending_embeddings_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_apply_vector_patches_json(
    handle: *mut YdbHandle,
    patches_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle.as_mut().ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(patches_json)?;
        let items: Vec<VectorPatchInputDto> =
            serde_json::from_str(raw).map_err(|e| format!("invalid patches JSON: {e}"))?;
        let patches: Vec<VectorPatch> = items
            .into_iter()
            .map(|p| VectorPatch::from_f32(p.node_id, p.node_lsn, p.model_id, &p.values))
            .collect();
        let count = patches.len();
        let receipt = h.db.apply_vector_patches(patches).map_err(|e| e.to_string())?;
        Ok(json!({ "processed": count, "committed_generation": receipt.generation }))
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_apply_vector_patches_json");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydb_compile_context_json(
    handle: *mut YdbHandle,
    req_json: *const c_char,
    err_out: *mut *mut c_char,
) -> *mut c_char {
    reset_err(err_out);
    let result = catch_unwind(AssertUnwindSafe(|| -> Result<serde_json::Value, String> {
        let h = handle.as_ref().ok_or_else(|| "null handle".to_string())?;
        let raw = read_c_str(req_json)?;
        let req: yoondb_core::CompileRequest =
            serde_json::from_str(raw).map_err(|e| format!("invalid compile request: {e}"))?;
        let compiled = h.db.compile_context(&req).map_err(|e| e.to_string())?;
        serde_json::to_value(compiled).map_err(|e| e.to_string())
    }));

    match result {
        Ok(Ok(val)) => into_c_json(&val, err_out),
        Ok(Err(msg)) => {
            write_err(err_out, msg);
            ptr::null_mut()
        }
        Err(_) => {
            write_err(err_out, "panic in ydb_compile_context_json");
            ptr::null_mut()
        }
    }
}