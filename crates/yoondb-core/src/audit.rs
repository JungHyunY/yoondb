use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{Result, YoonError};
use crate::model::Node;

pub const MAX_ACTOR_ID_LEN: usize = 128;
pub const NODE_STATUS_ACTIVE: &str = "active";
pub const NODE_STATUS_ARCHIVED: &str = "archived";
pub const NODE_STATUS_PROPOSED: &str = "proposed";

/// Returns true when a node's metadata explicitly marks `"status": "archived"`.
/// Nodes without a `"status"` key are treated as active for backward compatibility.
pub fn is_node_archived(metadata: &serde_json::Value) -> bool {
    metadata
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s.eq_ignore_ascii_case(NODE_STATUS_ARCHIVED))
        .unwrap_or(false)
}

/// Returns `"archived"` if either `node.status` is `Archived` or `metadata.status == "archived"`,
/// `"proposed"` for a pending proposal, otherwise `"active"`.
pub fn effective_node_status(node: &Node) -> &'static str {
    if crate::proposal::is_proposal(node) {
        NODE_STATUS_PROPOSED
    } else if node.status == crate::model::NodeStatus::Archived || is_node_archived(&node.metadata) {
        NODE_STATUS_ARCHIVED
    } else {
        NODE_STATUS_ACTIVE
    }
}

/// Preserve `created_by` / `created_at` from a previous node revision into `target.metadata`.
pub fn preserve_creation_metadata(prev_metadata: &serde_json::Value, target: &mut Node) {
    if !target.metadata.is_object() {
        target.metadata = serde_json::json!({});
    }
    let Some(dst) = target.metadata.as_object_mut() else {
        return;
    };
    if !dst.contains_key("created_by") {
        let creator = prev_metadata
            .get("created_by")
            .or_else(|| prev_metadata.get("actor_id"))
            .cloned();
        if let Some(v) = creator {
            dst.insert("created_by".to_string(), v);
        }
    }
    if !dst.contains_key("created_at") {
        let created_at = prev_metadata
            .get("created_at")
            .or_else(|| prev_metadata.get("committed_at"))
            .cloned();
        if let Some(v) = created_at {
            dst.insert("created_at".to_string(), v);
        }
    }
}

/// Stamp archive metadata (`status="archived"`, `archived_at`, `archived_by`, optional `archive_reason`).
pub fn stamp_archive_metadata(
    node: &mut Node,
    actor: &ActorContext,
    ts_rfc3339: &str,
    reason: Option<&str>,
) {
    let prev = node.metadata.clone();
    preserve_creation_metadata(&prev, node);
    node.status = crate::model::NodeStatus::Archived;
    if let Some(obj) = node.metadata.as_object_mut() {
        obj.insert(
            "status".to_string(),
            serde_json::Value::String(NODE_STATUS_ARCHIVED.to_string()),
        );
        obj.insert(
            "archived_at".to_string(),
            serde_json::Value::String(ts_rfc3339.to_string()),
        );
        obj.insert(
            "archived_by".to_string(),
            serde_json::Value::String(actor.actor_id.clone()),
        );
        if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert(
                "archive_reason".to_string(),
                serde_json::Value::String(r.to_string()),
            );
        } else {
            obj.remove("archive_reason");
        }
    }
    actor.stamp_node_metadata(node, ts_rfc3339);
}

/// Stamp restore metadata (`status="active"`, remove archive keys, preserve creation metadata).
pub fn stamp_restore_metadata(node: &mut Node, actor: &ActorContext, ts_rfc3339: &str) {
    let prev = node.metadata.clone();
    preserve_creation_metadata(&prev, node);
    node.status = crate::model::NodeStatus::Active;
    if let Some(obj) = node.metadata.as_object_mut() {
        obj.insert(
            "status".to_string(),
            serde_json::Value::String(NODE_STATUS_ACTIVE.to_string()),
        );
        obj.remove("archived_at");
        obj.remove("archived_by");
        obj.remove("archive_reason");
    }
    actor.stamp_node_metadata(node, ts_rfc3339);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorType {
    Agent,
    Model,
    User,
    Service,
    #[default]
    Unknown,
}

impl ActorType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ActorType::Agent => "agent",
            ActorType::Model => "model",
            ActorType::User => "user",
            ActorType::Service => "service",
            ActorType::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ActorType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ActorType {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let parsed = match s.trim().to_ascii_lowercase().as_str() {
            "agent" => ActorType::Agent,
            "model" => ActorType::Model,
            "user" => ActorType::User,
            "service" => ActorType::Service,
            _ => ActorType::Unknown,
        };
        Ok(parsed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorContext {
    pub actor_id: String,
    #[serde(default)]
    pub actor_type: ActorType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub transport: String,
}

impl ActorContext {
    /// Normalize and validate an actor_id (trim, strip control chars, reject empty, cap 128 chars).
    pub fn new(
        raw_actor_id: &str,
        actor_type: ActorType,
        session_id: Option<String>,
        transport: impl Into<String>,
    ) -> std::result::Result<Self, String> {
        let actor_id = sanitize_actor_id(raw_actor_id)?;
        let clean_session = session_id
            .map(|s| sanitize_optional_field(&s, MAX_ACTOR_ID_LEN))
            .filter(|s| !s.is_empty());
        Ok(Self {
            actor_id,
            actor_type,
            session_id: clean_session,
            transport: transport.into(),
        })
    }

    /// Inject actor tracking metadata into a node while preserving existing user keys.
    pub fn stamp_node_metadata(&self, node: &mut Node, committed_at_rfc3339: &str) {
        if !node.metadata.is_object() {
            node.metadata = serde_json::json!({});
        }
        if let Some(obj) = node.metadata.as_object_mut() {
            obj.insert(
                "actor_id".to_string(),
                serde_json::Value::String(self.actor_id.clone()),
            );
            obj.insert(
                "actor_type".to_string(),
                serde_json::Value::String(self.actor_type.as_str().to_string()),
            );
            obj.insert(
                "committed_at".to_string(),
                serde_json::Value::String(committed_at_rfc3339.to_string()),
            );
            if let Some(sid) = &self.session_id {
                obj.insert(
                    "session_id".to_string(),
                    serde_json::Value::String(sid.clone()),
                );
            } else {
                obj.remove("session_id"); // 앞서 쓴 사람의 세션이 지금 쓴 사람의 것으로 남지 않게 한다
            }
        }
    }
}

pub fn sanitize_actor_id(raw: &str) -> std::result::Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_ACTOR_ID_LEN)
        .collect();
    let final_id = cleaned.trim().to_string();
    if final_id.is_empty() {
        return Err("actor_id must not be empty".to_string());
    }
    Ok(final_id)
}

fn sanitize_optional_field(raw: &str, max_len: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect::<String>()
        .trim()
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub ts: String,
    pub op: String,
    pub transport: String,
    pub actor_id: String,
    #[serde(default)]
    pub actor_type: ActorType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub node_ids: Vec<String>,
    #[serde(default)]
    pub node_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_hash: Option<String>,
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    pub latency_ms: f64,
}

/// 이번 달 기록은 정한 파일에 쓰고, 달이 바뀌면 그 파일을 `<이름>-YYYY-MM.jsonl`로 옮긴다.
#[derive(Clone)]
pub struct AuditLogger {
    path: Option<PathBuf>,
    writer: Arc<Mutex<Option<MonthFile>>>,
}

struct MonthFile {
    month: String,
    file: File,
}

impl MonthFile {
    fn open(path: &Path) -> Result<Self> {
        let month = month_of(&rfc3339_utc_now());
        move_earlier_month(path, &month)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { month, file })
    }
}

impl AuditLogger {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p = path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let writer = MonthFile::open(&p)?;
        Ok(Self {
            path: Some(p),
            writer: Arc::new(Mutex::new(Some(writer))),
        })
    }

    pub fn disabled() -> Self {
        Self {
            path: None,
            writer: Arc::new(Mutex::new(None)),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn log(&self, record: &AuditRecord) -> Result<()> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| YoonError::InvalidQuery("audit logger mutex poisoned".to_string()))?;
        let (Some(writer), Some(path)) = (guard.as_mut(), &self.path) else {
            return Ok(());
        };
        if writer.month != month_of(&rfc3339_utc_now()) {
            *writer = MonthFile::open(path)?;
        }
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        writer.file.write_all(line.as_bytes())?;
        writer.file.flush()?;
        Ok(())
    }

    pub fn read_recent(
        &self,
        limit: usize,
        actor_id_filter: Option<&str>,
        op_filter: Option<&str>,
    ) -> Result<Vec<AuditRecord>> {
        let Some(path) = &self.path else {
            return Ok(Vec::new());
        };
        read_audit_file(path, limit, actor_id_filter, op_filter)
    }
}

/// `YYYY-MM`
fn month_of(ts: &str) -> String {
    ts.chars().take(7).collect()
}

fn is_month(text: &str) -> bool {
    text.len() == 7 && text.char_indices().all(|(i, c)| if i == 4 { c == '-' } else { c.is_ascii_digit() })
}

fn month_path(path: &Path, month: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-{month}.jsonl"))
}

fn move_earlier_month(path: &Path, now: &str) -> Result<()> {
    let first = match File::open(path) {
        Ok(file) => records(file).next(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let Some(month) = first.map(|record| month_of(&record.ts)).filter(|month| is_month(month) && month.as_str() < now) else {
        return Ok(());
    };
    let earlier = month_path(path, &month);
    if earlier.exists() {
        OpenOptions::new().append(true).open(&earlier)?.write_all(&fs::read(path)?)?;
        fs::remove_file(path)?;
    } else {
        fs::rename(path, &earlier)?;
    }
    Ok(())
}

/// 새 파일부터: 지금 쓰는 파일, 그리고 지난달들.
fn files_from_newest(path: &Path) -> Vec<PathBuf> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let prefix = format!("{}-", path.file_stem().unwrap_or_default().to_string_lossy());
    let month = |name: &str| name.strip_prefix(&prefix)?.strip_suffix(".jsonl").filter(|m| is_month(m)).map(str::to_string);
    let mut months: Vec<String> =
        fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|entry| month(&entry.file_name().to_string_lossy())).collect();
    months.sort_unstable_by(|a, b| b.cmp(a));
    let current = Some(path.to_path_buf()).filter(|p| p.exists());
    current.into_iter().chain(months.iter().map(|m| month_path(path, m))).collect()
}

/// 읽을 수 없는 줄은 건너뛴다. 쓰다가 전원이 꺼지면 줄이 잘릴 수 있다.
fn records(file: File) -> impl Iterator<Item = AuditRecord> {
    BufReader::new(file).split(b'\n').map_while(std::result::Result::ok).filter_map(|line| serde_json::from_slice(&line).ok())
}

pub fn default_audit_log_path(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push(".audit.jsonl");
    PathBuf::from(s)
}

pub fn default_lock_path(db_path: &Path) -> PathBuf {
    let mut s = db_path.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// 최근 기록부터 돌려준다. 지난달 파일도 읽는다.
pub fn read_audit_file(
    path: &Path,
    limit: usize,
    actor_id_filter: Option<&str>,
    op_filter: Option<&str>,
) -> Result<Vec<AuditRecord>> {
    let passes = |filter: Option<&str>, value: &str| filter.is_none_or(|f| f.is_empty() || f == value);
    let mut recent = Vec::new();
    for file in files_from_newest(path) {
        if recent.len() >= limit {
            break;
        }
        let mut matched: Vec<AuditRecord> = records(File::open(file)?)
            .filter(|r| passes(actor_id_filter, &r.actor_id) && passes(op_filter, &r.op))
            .collect();
        matched.reverse();
        matched.truncate(limit - recent.len());
        recent.append(&mut matched);
    }
    Ok(recent)
}

/// Format current system time as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn rfc3339_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_rfc3339(secs)
}

/// Convert Unix epoch seconds to RFC 3339 UTC string without external date crates.
pub fn format_unix_secs_rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let sod = unix_secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}
