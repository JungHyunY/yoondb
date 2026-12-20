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

#[derive(Clone)]
pub struct AuditLogger {
    path: Option<PathBuf>,
    writer: Arc<Mutex<Option<File>>>,
}

impl AuditLogger {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p = path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(&p)?;
        Ok(Self {
            path: Some(p),
            writer: Arc::new(Mutex::new(Some(file))),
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
        let Some(file) = guard.as_mut() else {
            return Ok(());
        };
        let mut line = serde_json::to_string(record)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.flush()?;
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

pub fn read_audit_file(
    path: &Path,
    limit: usize,
    actor_id_filter: Option<&str>,
    op_filter: Option<&str>,
) -> Result<Vec<AuditRecord>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut matched = Vec::new();
    for line_res in reader.lines() {
        let line = line_res?;
        if line.trim().is_empty() {
            continue;
        }
        let rec: AuditRecord = serde_json::from_str(&line)?;
        if let Some(actor_f) = actor_id_filter.filter(|s| !s.is_empty()) {
            if rec.actor_id != actor_f {
                continue;
            }
        }
        if let Some(op_f) = op_filter.filter(|s| !s.is_empty()) {
            if rec.op != op_f {
                continue;
            }
        }
        matched.push(rec);
    }
    matched.reverse();
    matched.truncate(limit);
    Ok(matched)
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
