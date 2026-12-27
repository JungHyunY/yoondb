//! 다른 프로그램의 JSON 설정에서 윤디비 부분만 넣고 뺀다. 나머지는 순서까지 그대로 둔다.

use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{json, Value};

pub const SERVER_NAME: &str = "yoondb-memory";
const TIMEOUT_SECS: u32 = 15;

/// 키의 순서를 지키는 JSON. serde_json의 `preserve_order`는 DB 쪽 출력 순서까지 바꾸므로 쓰지 않는다.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Leaf(Value),
    List(Vec<Json>),
    Map(Vec<(String, Json)>),
}

impl Json {
    /// 설정 파일의 글. 빈 파일은 빈 객체로 본다.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}');
        if text.trim().is_empty() {
            return Ok(Self::Map(Vec::new()));
        }
        match serde_json::from_str(text) {
            Ok(map @ Self::Map(_)) => Ok(map),
            Ok(_) => Err("it is not a JSON object".into()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn to_text(&self, indent: &str) -> String {
        let mut out = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
        self.serialize(&mut serde_json::Serializer::with_formatter(&mut out, formatter)).expect("JSON in memory");
        String::from_utf8(out).expect("JSON is UTF-8")
    }

    fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        match self {
            Self::Map(entries) => entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn set(&mut self, key: &str, value: Self) {
        match (self.get_mut(key), value) {
            (Some(slot), value) => *slot = value,
            (None, value) => {
                if let Self::Map(entries) = self {
                    entries.push((key.to_string(), value));
                }
            }
        }
    }

    fn remove(&mut self, key: &str) -> bool {
        let Self::Map(entries) = self else { return false };
        let before = entries.len();
        entries.retain(|(k, _)| k != key);
        entries.len() < before
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::List(items) => items.is_empty(),
            Self::Map(entries) => entries.is_empty(),
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Leaf(value) => value.as_str(),
            _ => None,
        }
    }
}

impl From<Value> for Json {
    fn from(value: Value) -> Self {
        match value {
            Value::Array(items) => Self::List(items.into_iter().map(Self::from).collect()),
            Value::Object(map) => Self::Map(map.into_iter().map(|(k, v)| (k, Self::from(v))).collect()),
            leaf => Self::Leaf(leaf),
        }
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Leaf(value) => value.serialize(serializer),
            Self::List(items) => items.serialize(serializer),
            Self::Map(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AnyJson;
        impl<'de> Visitor<'de> for AnyJson {
            type Value = Json;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Leaf(Value::Null))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::Leaf(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Json, E> {
                Ok(Json::Leaf(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::Leaf(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Json, E> {
                Ok(Json::Leaf(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::Leaf(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Json::List(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Json::Map(entries))
            }
        }
        deserializer.deserialize_any(AnyJson)
    }
}

/// 파일이 쓰는 들여쓰기. 처음 들여 쓴 줄을 따른다.
pub fn indent_of(text: &str) -> &str {
    text.lines()
        .map(|line| &line[..line.len() - line.trim_start_matches([' ', '\t']).len()])
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
}

// ---- Claude Code: ~/.claude/settings.json의 hooks ------------------------------------------

/// (이벤트, 도구 이름의 조건). 규칙이 필요한 작업을 시작하는 도구에만 붙인다.
const CLAUDE_EVENTS: [(&str, Option<&str>); 3] = [
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("Read|Edit|Write|NotebookEdit|Bash|PowerShell|mcp__yoondb-memory__ydb_commit.*")),
];

/// `connect`가 넣은 훅인가. 프로그램의 위치가 바뀌었어도 알아본다.
fn is_our_hook(hook: &Json) -> bool {
    let program = hook.get("command").and_then(Json::as_str).unwrap_or("");
    let name = program.rsplit(['/', '\\']).next().unwrap_or("");
    let first_arg = match hook.get("args") {
        Some(Json::List(args)) => args.first().and_then(Json::as_str),
        _ => None,
    };
    matches!(name, "yoondb" | "yoondb.exe") && first_arg == Some("hook")
}

pub fn add_claude_hooks(settings: &mut Json, program: &str) -> Result<(), String> {
    remove_claude_hooks(settings);
    if settings.get("hooks").is_none() {
        settings.set("hooks", Json::Map(Vec::new()));
    }
    let hooks = settings.get_mut("hooks").filter(|h| matches!(h, Json::Map(_))).ok_or("\"hooks\" is not an object")?;
    for (event, matcher) in CLAUDE_EVENTS {
        let mut group = Vec::new();
        if let Some(matcher) = matcher {
            group.push(("matcher".to_string(), json!(matcher).into()));
        }
        let hook = json!({ "type": "command", "command": program, "args": ["hook", "claude"], "timeout": TIMEOUT_SECS });
        group.push(("hooks".to_string(), json!([hook]).into()));
        match hooks.get_mut(event) {
            Some(Json::List(groups)) => groups.push(Json::Map(group)),
            Some(_) => return Err(format!("\"hooks.{event}\" is not a list")),
            None => hooks.set(event, Json::List(vec![Json::Map(group)])),
        }
    }
    Ok(())
}

/// 윤디비의 훅을 빼고, 그래서 비게 된 자리만 함께 지운다.
pub fn remove_claude_hooks(settings: &mut Json) {
    let Some(Json::Map(events)) = settings.get_mut("hooks") else { return };
    let had_events = !events.is_empty();
    events.retain_mut(|(_, groups)| {
        let Json::List(groups) = groups else { return true };
        let had_groups = !groups.is_empty();
        groups.retain_mut(|group| {
            let Some(Json::List(hooks)) = group.get_mut("hooks") else { return true };
            let had_hooks = !hooks.is_empty();
            hooks.retain(|hook| !is_our_hook(hook));
            !(had_hooks && hooks.is_empty())
        });
        !(had_groups && groups.is_empty())
    });
    if had_events && events.is_empty() {
        settings.remove("hooks");
    }
}

// ---- agy: ~/.gemini/config/hooks.json ------------------------------------------------------

/// agy의 훅 명령은 셸을 거치므로, 빈칸이 있는 경로는 따옴표로 묶는다.
fn shell_word(program: &str) -> String {
    if program.contains(char::is_whitespace) { format!("\"{program}\"") } else { program.to_string() }
}

pub fn set_agy_hooks(hooks: &mut Json, program: &str) {
    let command = format!("{} hook agy", shell_word(program));
    let entry = json!([{ "type": "command", "command": command, "timeout": TIMEOUT_SECS }]);
    hooks.set(SERVER_NAME, json!({ "SessionStart": entry, "PreInvocation": entry }).into());
}

pub fn remove_agy_hooks(hooks: &mut Json) {
    hooks.remove(SERVER_NAME);
}

// ---- MCP 서버 목록 -------------------------------------------------------------------------

fn server_entry(program: &str) -> Value {
    json!({ "type": "stdio", "command": program, "args": ["bridge"] })
}

pub fn set_server(config: &mut Json, program: &str) -> Result<(), String> {
    if config.get("mcpServers").is_none() {
        config.set("mcpServers", Json::Map(Vec::new()));
    }
    match config.get_mut("mcpServers") {
        Some(servers @ Json::Map(_)) => servers.set(SERVER_NAME, server_entry(program).into()),
        _ => return Err("\"mcpServers\" is not an object".into()),
    }
    Ok(())
}

/// 이 프로그램을 가리키는 항목이 이미 있는가. 다른 도구가 덧붙인 필드는 따지지 않는다.
pub fn has_server(config: &Json, program: &str) -> bool {
    let entry = config.get("mcpServers").and_then(|servers| servers.get(SERVER_NAME));
    entry.is_some_and(|entry| {
        entry.get("command").and_then(Json::as_str) == Some(program) && entry.get("args") == Some(&json!(["bridge"]).into())
    })
}

pub fn knows_server(config: &Json) -> bool {
    config.get("mcpServers").is_some_and(|servers| servers.get(SERVER_NAME).is_some())
}

pub fn remove_server(config: &mut Json) {
    let Some(servers) = config.get_mut("mcpServers") else { return };
    if servers.remove(SERVER_NAME) && servers.is_empty() {
        config.remove("mcpServers");
    }
}
