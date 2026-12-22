//! 유지보수 명령(`compact`, `repair`)의 공용 로직. CLI와 서버 핸들러가 함께 쓴다.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use yoondb_core::{repair_database, CompactOptions, YoonDb};

/// `<db>.<label>-<unix_secs>.bak` 형태의 백업 경로. 이전 백업을 덮어쓰지 않도록 시각을 붙인다.
pub fn backup_sibling_path(db_path: &Path, label: &str) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut os: OsString = db_path.to_path_buf().into_os_string();
    os.push(format!(".{label}-{secs}.bak"));
    PathBuf::from(os)
}

/// 컴팩션을 실행한다. 이력을 버리는 경우에는 되돌릴 수 없으므로 기본적으로 백업을 먼저 남긴다.
pub fn run_compact(
    db: &mut YoonDb,
    db_path: &Path,
    drop_history: bool,
    backup: bool,
) -> Result<Value, String> {
    let backup_path = if drop_history && backup {
        let dest = backup_sibling_path(db_path, "pre-compact");
        db.backup_to(&dest)
            .map_err(|e| format!("backup to {} failed: {e}", dest.display()))?;
        Some(dest)
    } else {
        None
    };

    let report = db
        .compact(&CompactOptions { drop_history })
        .map_err(|e| e.to_string())?;

    let mut out = serde_json::to_value(report).map_err(|e| e.to_string())?;
    out["backup_path"] = match backup_path {
        Some(p) => json!(p.display().to_string()),
        None => Value::Null,
    };
    Ok(out)
}

/// 손상 복구를 실행한다. 손상이 발견된 경우에만 원본을 백업 경로에 남긴다.
pub fn run_repair(db_path: &Path) -> Result<Value, String> {
    let dest = backup_sibling_path(db_path, "corrupt");
    let report = repair_database(db_path, Some(&dest)).map_err(|e| e.to_string())?;

    let mut out = serde_json::to_value(report).map_err(|e| e.to_string())?;
    out["backup_path"] = if report.backup_written {
        json!(dest.display().to_string())
    } else {
        Value::Null
    };
    Ok(out)
}

/// 파일 손상으로 보이는 오류 메시지에 복구 명령 안내를 덧붙인다.
pub fn with_repair_hint(message: &str, db_path: &Path) -> String {
    let looks_corrupted = ["checksum mismatch", "truncated frame", "superblocks", "unknown frame type"]
        .iter()
        .any(|needle| message.contains(needle));
    if looks_corrupted {
        format!(
            "{message}\nhint: the file looks damaged; run `yoondb repair --db {}` to salvage it (a backup is kept)",
            db_path.display()
        )
    } else {
        message.to_string()
    }
}
