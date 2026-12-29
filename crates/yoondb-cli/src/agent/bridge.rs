//! `yoondb bridge`: 에이전트의 stdio MCP를 공용 서버의 HTTP MCP로 잇는다. 여러 에이전트가 한 DB를 함께 쓴다.

use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

use super::injection::with_all_rules;
use super::memory::{home_dir, Memory};
use super::session::SessionFile;

/// MCP initialize 응답의 instructions로 전달된다. 에이전트별 지침 파일 없이 사용 규칙을 공유하는 통로다.
fn instructions(memory: &Memory) -> String {
    let (root, base) = (memory.root.display(), memory.base());
    [
        format!("Shared long-term memory for every agent working under {root} (one database, all agents read and write it)."),
        format!("READ before starting work: call ydb_compile_context with project = the folder name under {root} (use \"*\" at the root) to get the standing rules. Entries with project \"*\" apply everywhere."),
        "LOOK UP anything else with recall: query = your question in plain words, project = the folder name.".into(),
        "WRITE as soon as it is settled, with ydb_commit_node: decisions the user confirmed and why (decision), corrections and prohibitions from the user or pitfalls likely to recur (constraint / antipattern), environment facts not visible in code or git (fact).".into(),
        "For a rule or a decision, user_said = the user's own words copied exactly (\"\" if the user did not say it) and agent_added = everything in the entry beyond those words: your reading of an unclear word, methods, file names. The user compares the two before approving. Never write \"the user asked for\" about something you added.".into(),
        "Do NOT write progress notes, one-off task logs, things readable from the code, guesses, or secrets.".into(),
        "Node ids are lowercase kebab-case with a kind prefix (rule-, anti-, decision-, fact-, example-); project-scoped ids put the project name after the prefix. Update an entry by reusing its id; do not create near-duplicates.".into(),
        "Each project has one introduction, fact-<project>-overview. If the user calls the project by another name, add that name to its tags as alias:<name>.".into(),
        "Always pass your own agent name as actor_id.".into(),
        format!("Your writes are saved as proposals and are not used until the user approves them in Studio ({base}). Tell the user when you have proposed something, and do not submit it again."),
    ]
    .join("\n")
}

pub fn run() -> Result<(), String> {
    let memory = Memory::connected()?;
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let agent = SessionFile::of_agent(&home_dir()?);
    let at_launch = std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|id| !id.is_empty());
    let mut session = None;
    for line in io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else { continue };
        // 알림(id 없음)에는 응답하지 않는다. 서버는 알림을 모르므로 전달하지도 않는다.
        if message["id"].is_null() {
            continue;
        }
        let id = message["id"].clone();
        if let Some(talk) = agent.as_ref().and_then(SessionFile::read).or_else(|| at_launch.clone()) {
            sign_write(&mut message, &talk);
        }
        let reply = memory
            .ensure_server(&program)
            .and_then(|()| forward(&memory, message, &mut session))
            .unwrap_or_else(|e| json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": e } }));
        let mut out = io::stdout().lock();
        writeln!(out, "{reply}").and_then(|()| out.flush()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 어느 대화에서 쓴 것인지는 증거이므로, 에이전트가 적은 값이 있어도 실제 값으로 바꾼다.
fn sign_write(message: &mut Value, session_id: &str) {
    let is_write = message["params"]["name"].as_str().is_some_and(|name| name.starts_with("ydb_commit"));
    if let Some(arguments) = message["params"]["arguments"].as_object_mut().filter(|_| is_write) {
        arguments.insert("session_id".to_string(), json!(session_id));
    }
}

fn forward(memory: &Memory, mut message: Value, session: &mut Option<String>) -> Result<Value, String> {
    if message["method"] == "tools/call" && message["params"]["name"] == "ydb_compile_context" {
        let arguments = match message["params"]["arguments"].take() {
            Value::Null => json!({}),
            arguments => arguments,
        };
        message["params"]["arguments"] = with_all_rules(arguments);
    }
    let reply = memory.post("/mcp", &message, session.as_deref())?;
    if reply.session.is_some() {
        *session = reply.session;
    }
    let mut answer = reply.json.ok_or(reply.text)?;
    if message["method"] == "initialize" && answer["result"].is_object() {
        answer["result"]["instructions"] = json!(instructions(memory));
    }
    Ok(answer)
}
