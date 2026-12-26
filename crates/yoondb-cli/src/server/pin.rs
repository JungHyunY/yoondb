//! 사용자 확인: `actor_type: user`는 호출자가 스스로 밝히는 값이라, 승인 모드에서는 PIN으로 연 세션만 사용자로 인정한다.
//!
//! PIN은 해시로만 DB 옆 파일에 남는다. 이 파일을 고칠 수 있는 프로그램까지 막는 장치는 아니다.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use yoondb_core::{ActorContext, ActorType, AuditRecord, rfc3339_utc_now};

use super::AppState;
use super::actor::header_str;
use super::security::constant_time_eq;

const TOKEN_HEADER: &str = "x-yoondb-user-token";
const MIN_PIN_CHARS: usize = 4;
const HASH_ROUNDS: u32 = 20_000;
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);

pub struct UserPin {
    path: PathBuf,
    inner: Mutex<Inner>,
}

struct Inner {
    /// `<salt hex>:<hash hex>`. 없으면 아직 PIN을 정하지 않은 것이다.
    record: Option<String>,
    tokens: HashSet<String>,
    failures: u32,
    locked_until: Option<Instant>,
}

type PinError = (StatusCode, String);

impl UserPin {
    pub fn load(db_path: &Path) -> Result<Self, String> {
        let mut os: OsString = db_path.to_path_buf().into_os_string();
        os.push(".pin");
        let path = PathBuf::from(os);
        let record = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text.trim().to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
        };
        let inner = Inner { record, tokens: HashSet::new(), failures: 0, locked_until: None };
        Ok(Self { path, inner: Mutex::new(inner) })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_set(&self) -> bool {
        self.inner().record.is_some()
    }

    fn knows(&self, token: &str) -> bool {
        self.inner().tokens.contains(token)
    }

    /// PIN을 처음 정하고 세션을 연다. 이미 있으면 바꾸지 않는다.
    fn set(&self, pin: &str) -> Result<String, PinError> {
        let pin = pin.trim();
        if pin.chars().count() < MIN_PIN_CHARS {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("the PIN needs at least {MIN_PIN_CHARS} characters"),
            ));
        }
        let mut inner = self.inner();
        if inner.record.is_some() {
            return Err((StatusCode::CONFLICT, "a PIN is already set".to_string()));
        }
        let salt = random_hex()?;
        let record = format!("{salt}:{}", hash_pin(&salt, pin));
        std::fs::write(&self.path, &record).map_err(|e| {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to write {}: {e}", self.path.display()))
        })?;
        inner.record = Some(record);
        inner.open_session()
    }

    fn unlock(&self, pin: &str) -> Result<String, PinError> {
        let mut inner = self.inner();
        if let Some(left) = inner.locked_until.and_then(|t| t.checked_duration_since(Instant::now())) {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!("too many wrong PINs: try again in {} seconds", left.as_secs() + 1),
            ));
        }
        let matches = match inner.record.as_deref().and_then(|r| r.split_once(':')) {
            Some((salt, hash)) => constant_time_eq(hash_pin(salt, pin.trim()).as_bytes(), hash.as_bytes()),
            None => return Err((StatusCode::CONFLICT, "no PIN is set yet".to_string())),
        };
        if !matches {
            inner.failures += 1;
            if inner.failures >= MAX_FAILURES {
                inner.failures = 0;
                inner.locked_until = Some(Instant::now() + LOCKOUT);
            }
            return Err((StatusCode::FORBIDDEN, "wrong PIN".to_string()));
        }
        inner.failures = 0;
        inner.open_session()
    }
}

impl Inner {
    fn open_session(&mut self) -> Result<String, PinError> {
        let token = random_hex()?;
        self.tokens.insert(token.clone());
        Ok(token)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex() -> Result<String, PinError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(hex(&bytes))
}

fn hash_pin(salt: &str, pin: &str) -> String {
    let mut digest = Sha256::digest(format!("{salt}:{pin}"));
    for _ in 0..HASH_ROUNDS {
        digest = Sha256::new().chain_update(digest).chain_update(salt).finalize();
    }
    hex(&digest)
}

/// 승인 모드에서 사용자라고 밝힌 HTTP 요청이 PIN으로 연 세션이 아니면 거절 응답을 돌려준다.
pub(super) fn unconfirmed_user(state: &AppState, headers: &HeaderMap, actor: &ActorContext) -> Option<Response> {
    let claims_user = state.require_approval && actor.actor_type == ActorType::User;
    if !claims_user || header_str(headers, TOKEN_HEADER).is_some_and(|t| state.pin.knows(t)) {
        return None;
    }
    let (code, error) = if state.pin.is_set() {
        ("pin_required", "only the user can do this: enter the PIN in Studio")
    } else {
        ("pin_not_set", "only the user can do this: set a PIN in Studio first")
    };
    let _ = state.audit.log(&AuditRecord {
        ts: rfc3339_utc_now(),
        op: "unconfirmed_user".to_string(),
        transport: actor.transport.clone(),
        actor_id: actor.actor_id.clone(),
        actor_type: ActorType::Unknown,
        session_id: actor.session_id.clone(),
        node_ids: Vec::new(),
        node_count: 0,
        prefix_hash: None,
        status: "error".to_string(),
        error: Some(error.to_string()),
        latency_ms: 0.0,
    });
    Some((StatusCode::FORBIDDEN, Json(json!({ "error": error, "code": code }))).into_response())
}

#[derive(Deserialize)]
pub(super) struct PinRequest {
    pin: String,
}

pub(super) async fn handle_set_pin(State(state): State<AppState>, Json(req): Json<PinRequest>) -> Response {
    respond(state, "set_pin", move |pin| pin.set(&req.pin)).await
}

pub(super) async fn handle_unlock(State(state): State<AppState>, Json(req): Json<PinRequest>) -> Response {
    respond(state, "unlock", move |pin| pin.unlock(&req.pin)).await
}

/// 해시 계산이 길어 별도 스레드에서 실행한다. 시도는 성공과 실패 모두 감사 로그에 남기고, PIN은 남기지 않는다.
async fn respond(
    state: AppState,
    op: &str,
    run: impl FnOnce(&UserPin) -> Result<String, PinError> + Send + 'static,
) -> Response {
    let started = Instant::now();
    let pin = state.pin.clone();
    let outcome = tokio::task::spawn_blocking(move || run(&pin))
        .await
        .unwrap_or_else(|e| Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())));
    let _ = state.audit.log(&AuditRecord {
        ts: rfc3339_utc_now(),
        op: op.to_string(),
        transport: "http".to_string(),
        actor_id: "studio".to_string(),
        actor_type: ActorType::Unknown,
        session_id: None,
        node_ids: Vec::new(),
        node_count: 0,
        prefix_hash: None,
        status: if outcome.is_ok() { "ok" } else { "error" }.to_string(),
        error: outcome.as_ref().err().map(|(_, e)| e.clone()),
        latency_ms: started.elapsed().as_secs_f64() * 1000.0,
    });
    match outcome {
        Ok(token) => (StatusCode::OK, Json(json!({ "token": token }))).into_response(),
        Err((code, e)) => (code, Json(json!({ "error": e }))).into_response(),
    }
}
