//! 연결된 기억: 어느 폴더의 규칙이 어느 DB에 있는지, 그리고 그 DB의 서버에 말을 거는 방법.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DEFAULT_PORT: u16 = 4117;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    /// 연결한 작업 폴더. 바로 아래 폴더 하나가 프로젝트 하나다.
    pub root: PathBuf,
    pub db: PathBuf,
    pub port: u16,
}

pub struct Reply {
    pub json: Option<Value>,
    pub text: String,
    pub session: Option<String>,
}

pub fn home_dir() -> Result<PathBuf, String> {
    std::env::home_dir().filter(|h| !h.as_os_str().is_empty()).ok_or_else(|| "cannot find the home folder".to_string())
}

pub fn yoondb_dir(home: &Path) -> PathBuf {
    home.join(".yoondb")
}

pub fn config_path(home: &Path) -> PathBuf {
    yoondb_dir(home).join("config.json")
}

impl Memory {
    /// 연결한 적이 없으면 None.
    pub fn load(home: &Path) -> Result<Option<Self>, String> {
        let path = config_path(home);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("cannot read {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn connected() -> Result<Self, String> {
        Self::load(&home_dir()?)?.ok_or_else(|| "not connected: run `yoondb connect` first".to_string())
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn send(&self, request: ureq::Request, body: Option<&Value>) -> Result<Reply, String> {
        let sent = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        let response = match sent {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(e) => return Err(e.to_string()),
        };
        let session = response.header("mcp-session-id").map(str::to_string);
        let text = response.into_string().map_err(|e| e.to_string())?;
        Ok(Reply { json: serde_json::from_str(&text).ok(), text, session })
    }

    pub fn get(&self, route: &str, timeout: Duration) -> Result<Reply, String> {
        self.send(ureq::get(&(self.base() + route)).timeout(timeout), None)
    }

    pub fn post(&self, route: &str, body: &Value, session: Option<&str>) -> Result<Reply, String> {
        let mut request = ureq::post(&(self.base() + route)).timeout(Duration::from_secs(30));
        if let Some(session) = session {
            request = request.set("Mcp-Session-Id", session);
        }
        self.send(request, Some(body))
    }

    /// 이 DB를 연 서버가 포트에서 응답하면 그 상태. 다른 프로그램이나 다른 DB의 서버면 None.
    pub fn health(&self) -> Option<Value> {
        let health = self.get("/health", Duration::from_millis(700)).ok()?.json?;
        let same_db = health["db"].as_str().is_some_and(|db| same_path(Path::new(db), &self.db));
        (health["status"] == "ok" && same_db).then_some(health)
    }

    /// 서버가 없으면 분리된 프로세스로 띄운다. 여러 에이전트가 동시에 시도해도 파일 잠금으로 하나만 살아남는다.
    pub fn ensure_server(&self, program: &Path) -> Result<(), String> {
        if self.health().is_some() {
            return Ok(());
        }
        let mut command = Command::new(program);
        command
            .arg("serve")
            .arg("--db")
            .arg(&self.db)
            .args(["--port", &self.port.to_string(), "--require-approval"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        detach(&mut command);
        command.spawn().map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(150));
            if self.health().is_some() {
                return Ok(());
            }
        }
        Err(format!(
            "the YoonDB server did not come up on {} for {}. Another program may use the port, or another server may have the database open.",
            self.base(),
            self.db.display()
        ))
    }

    /// 도구 하나를 부른다. client는 감사 로그에 남는 이름이다.
    pub fn call_tool(&self, tool: &str, arguments: &Value, client: &str) -> Result<String, String> {
        let initialize = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": client } } });
        let session = self.post("/mcp", &initialize, None)?.session;
        let call = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": tool, "arguments": arguments } });
        let reply = self.post("/mcp", &call, session.as_deref())?;
        let result = reply.json.as_ref().map(|json| &json["result"]);
        match result.and_then(|r| r["content"][0]["text"].as_str().filter(|_| r["isError"] != true)) {
            Some(text) => Ok(text.to_string()),
            None => Err(reply.text),
        }
    }
}

/// 링크를 거친 이름(macOS의 `/tmp`와 `/private/tmp`)도 같은 경로로 본다.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| {
        let text = p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
        let text = if cfg!(windows) { text.replace('\\', "/").to_lowercase() } else { text };
        text.trim_end_matches('/').to_string()
    };
    plain(a) == plain(b) || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
}

/// 훅이 끝나도 서버는 남아야 한다.
#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

/// 자식은 상속 가능한 핸들을 모두 물려받는다. 훅의 출력 파이프를 서버가 물려받으면
/// 에이전트가 파이프가 닫히기를 계속 기다리므로, 띄우기 전에 상속을 끈다.
#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }
    for handle in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
        // SAFETY: 이 프로세스의 표준 핸들에 플래그만 바꾼다. 핸들이 없거나 잘못됐으면 실패를 돌려줄 뿐이다.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}
