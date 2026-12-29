//! 에이전트의 컨텍스트에 무엇을 넣을지 정한다. 프로젝트 폴더의 `.git`을 읽는 것 말고는 입출력이 없다.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};

use super::names::{is_spoken, squeeze};

pub const GLOBAL_PROJECT: &str = "*";
const MIN_SEMANTIC: f64 = 0.5;
const MIN_LEXICAL: f64 = 6.0;
/// 프로젝트의 항목은 제목에 질문의 단어가 없어도 본문이 이만큼 맞으면 넣는다.
const STRONG_LEXICAL: f64 = 13.0;
const MAX_RELATED: usize = 5;
pub const COMMON_SHARE: f64 = 0.15;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Node {
    pub id: String,
    pub node_type: String,
    pub project: String,
    pub title: String,
    pub tags: Vec<String>,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Hit {
    pub node: Node,
    pub lexical_score: Option<f64>,
    pub semantic_score: Option<f64>,
}

/// Claude Code의 훅 입력 중 쓰는 것만. agy의 입력도 이 모양으로 바꿔서 다룬다.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HookInput {
    pub hook_event_name: String,
    pub session_id: String,
    pub cwd: Option<String>,
    pub prompt: String,
    pub source: Option<String>,
    pub agent_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_input: Value,
}

/// 사람이 쓰지 않은 입력(백그라운드 작업 알림 등)인가.
pub fn is_automated(prompt: &str) -> bool {
    static AUTOMATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(<(task-notification|system-reminder|local-command-[a-z]+|command-[a-z]+)>|\[SYSTEM NOTIFICATION|\[Request interrupted|This session is being continued)",
        )
        .unwrap()
    });
    AUTOMATED.is_match(prompt.trim_start())
}

fn is_hangul(c: char) -> bool {
    ('가'..='힣').contains(&c)
}

/// 두 글자 이상인 영문·숫자 단어와 한글 단어.
fn words_of(text: &str) -> Vec<String> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-z0-9]{2,}|[가-힣]{2,}").unwrap());
    WORD.find_iter(&text.to_lowercase()).map(|m| m.as_str().to_string()).collect()
}

/// 한글은 조사가 붙으므로 앞 두 글자가 같으면 같은 단어로 본다.
fn stems_of(text: &str) -> HashSet<String> {
    words_of(text)
        .into_iter()
        .map(|word| if word.starts_with(is_hangul) { word.chars().take(2).collect() } else { word })
        .collect()
}

fn name_of(node: &Node) -> String {
    format!("{} {} {}", node.title, node.id, node.tags.join(" "))
}

/// 이 단어를 쓰는 항목이 전체의 share보다 많은가. 항목이 많아도 빠르도록 본문을 단어로 나누지 않고 찾는다.
pub fn is_common_word(stem: &str, nodes: &[Node], share: f64) -> bool {
    let uses = |text: &str| has_stem(&text.to_ascii_lowercase(), stem);
    let count = nodes.iter().filter(|n| uses(&n.content) || uses(&n.title) || uses(&n.id) || n.tags.iter().any(|tag| uses(tag))).count();
    count as f64 > nodes.len() as f64 * share
}

/// `stems_of(text)`에 이 단어가 있는가. 글은 소문자여야 한다.
fn has_stem(text: &str, stem: &str) -> bool {
    let is_latin = |c: char| c.is_ascii_alphanumeric();
    text.match_indices(stem).any(|(at, _)| {
        let (before, after) = (text[..at].chars().next_back(), text[at + stem.len()..].chars().next());
        if stem.starts_with(is_hangul) {
            !before.is_some_and(is_hangul)
        } else {
            !before.is_some_and(is_latin) && !after.is_some_and(is_latin)
        }
    })
}

/// 질문이 항목을 가리키는가. 제목, id, 태그의 흔하지 않은 단어 하나 또는 본문의 영어 단어 둘이 질문에 있으면 그렇다고 본다.
fn names_entry(prompt: &str, node: &Node, is_common: &impl Fn(&str) -> bool) -> bool {
    let project = squeeze(&node.project);
    // 프로젝트 이름은 그 프로젝트의 모든 항목에 붙으므로 어느 항목도 가리키지 않는다.
    let names: HashSet<String> = stems_of(&name_of(node)).into_iter().filter(|name| !project.contains(name.as_str())).collect();
    if stems_of(prompt).iter().any(|stem| names.contains(stem) && !is_common(stem)) {
        return true;
    }
    let words = words_of(prompt);
    let is_heard = |name: &String| name.is_ascii() && words.iter().any(|word| is_spoken(name, word));
    if names.iter().any(|name| is_heard(name) && !is_common(name)) {
        return true;
    }
    let content: HashSet<String> = words_of(&node.content).into_iter().collect();
    let shared: HashSet<String> = words
        .into_iter()
        .filter(|word| word.len() >= 4 && word.chars().all(|c| c.is_ascii_lowercase()) && content.contains(word))
        .collect();
    shared.len() >= 2
}

/// 질문과 관련된 항목만 남긴다. 단어 점수는 질문이 길수록 커져서 그것만으로는 거를 수 없다.
/// 공용 항목은 모든 프로젝트의 모든 질문과 비교되므로, 질문이 그 항목의 이름을 언급할 때만 넣는다.
pub fn related_entries<'a>(prompt: &str, hits: &'a [Hit], is_common: impl Fn(&str) -> bool) -> Vec<&'a Hit> {
    hits.iter()
        .filter(|hit| match hit.semantic_score {
            Some(score) => score >= MIN_SEMANTIC,
            None => {
                let score = hit.lexical_score.unwrap_or(0.0);
                let is_strong = hit.node.project != GLOBAL_PROJECT && score >= STRONG_LEXICAL;
                score >= MIN_LEXICAL && (is_strong || names_entry(prompt, &hit.node, &is_common))
            }
        })
        .take(MAX_RELATED)
        .collect()
}

/// 조건부 규칙의 태그. `when:ui`가 붙은 규칙은 UI 작업을 시작할 때 들어간다. 태그가 없으면 항상 들어간다.
pub const CONDITION_TAG: &str = "when:";

struct Condition {
    name: &'static str,
    tool: Regex,
    prompt: Regex,
}

/// `\b`는 영문 기준이어야 한다. 유니코드 기준이면 "commit해"의 commit이 단어로 잡히지 않는다.
static CONDITIONS: LazyLock<Vec<Condition>> = LazyLock::new(|| {
    [
        (
            "code",
            r"(?i)\.(rs|[cm]?[jt]sx?|vue|svelte|py|java|kts?|cs|go|rb|php|swift|dart|abap|luau?|sql|c|cc|cpp|h|hpp)\b",
            r"(?i)구현|코드|코딩|버그|리팩|고치|고쳐|개발|테스트|\b(implement|refactor|fix|bug|tdd)\b|^go$",
        ),
        (
            "ui",
            r"(?i)\.(tsx|jsx|vue|svelte|css|scss|html|xaml)\b",
            r"(?i)화면|디자인|레이아웃|버튼|테마|(^|[^a-z])(ui|ux|css)([^a-z]|$)",
        ),
        ("commit", r"\bgit\b[^|;&\n]*\bcommit\b", r"(?i)커밋|\bcommit\b"),
        (
            "sap",
            r"(?i)\.abap\b",
            r"(?i)(^|[^a-z])(sap|abap|s/4|s4hana|btp|cbo|bapi|rfc)([^a-z]|$)|클린코어",
        ),
        ("automation", r"(?i)\bn8n\b", r"(?i)자동화|파이프라인|배치|수집|크롤링|\bn8n\b"),
        ("plan", r"(?i)\bplan\.md\b", r"(?i)^go$|\bplan\.md\b"),
        ("memory", r"ydb_commit|ydb\.mjs remember", r"(?i)윤디비에|윤db에|기억해|메모리에"),
    ]
    .map(|(name, tool, prompt)| {
        let regex = |pattern: &str| Regex::new(&pattern.replace(r"\b", r"(?-u:\b)")).unwrap();
        Condition { name, tool: regex(tool), prompt: regex(prompt) }
    })
    .into()
});

pub fn condition_names() -> Vec<&'static str> {
    CONDITIONS.iter().map(|c| c.name).collect()
}

/// 훅 입력(질문 또는 도구 호출)이 어떤 작업인지 알려 준다.
pub fn conditions_for(input: &HookInput) -> Vec<&'static str> {
    let matching = |is_match: &dyn Fn(&Condition) -> bool| {
        CONDITIONS.iter().filter(|c| is_match(c)).map(|c| c.name).collect()
    };
    match &input.tool_name {
        Some(tool) => {
            let field = |name: &str| input.tool_input[name].as_str().unwrap_or("");
            let target = [tool, field("file_path"), field("command")].join("\n");
            matching(&|c| c.tool.is_match(&target))
        }
        None => matching(&|c| c.prompt.is_match(input.prompt.trim())),
    }
}

/// 항목이 시작하는 줄이면 (id, 제목까지의 글). 예: `- **[rule-a] 제목**: 본문`
fn entry_start(line: &str) -> Option<(&str, &str)> {
    static ENTRY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(- \*\*\[([^\]]+)\].*?\*\*)").unwrap());
    let found = ENTRY.captures(line)?;
    Some((found.get(2)?.as_str(), found.get(1)?.as_str()))
}

/// 컴파일된 마크다운에서 조건에 맞는 항목과 그 제목만 남긴다. 불릿 뒤의 이어지는 줄은 그 항목에 속한다.
pub fn pick_entries(markdown: &str, keep: impl Fn(&str) -> bool) -> String {
    let mut out = Vec::new();
    let mut heading = None;
    let mut keeping = false;
    for line in markdown.split('\n') {
        if line.starts_with('#') {
            heading = Some(line);
            keeping = false;
        } else if let Some((id, _)) = entry_start(line) {
            keeping = keep(id);
            if keeping {
                out.extend(heading.take());
            }
        }
        if keeping {
            out.push(line);
        }
    }
    out.join("\n")
}

/// 항목 한 개의 줄 묶음. 제목(#) 줄은 id가 없는 묶음이 된다.
struct Block {
    id: Option<String>,
    title: String,
    text: String,
}

fn blocks_of(markdown: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    for line in markdown.split('\n') {
        let entry = entry_start(line);
        match blocks.last_mut() {
            Some(last) if entry.is_none() && !line.starts_with('#') => {
                last.text.push('\n');
                last.text.push_str(line);
            }
            _ => blocks.push(Block {
                id: entry.map(|(id, _)| id.to_string()),
                title: entry.map(|(_, title)| title.to_string()).unwrap_or_default(),
                text: line.to_string(),
            }),
        }
    }
    blocks
}

pub struct Fitted {
    pub text: String,
    pub shortened: Vec<String>,
}

pub fn is_rule(id: &str) -> bool {
    ["rule-", "anti-", "constraint-"].iter().any(|prefix| id.starts_with(prefix))
}

/// 글이 limit자를 넘으면 긴 항목부터 제목만 남긴다. keep_whole인 항목은 줄이지 않는다.
pub fn fit_entries(markdown: &str, limit: usize, keep_whole: impl Fn(&str) -> bool) -> Fitted {
    let size = |text: &str| text.chars().count();
    let mut blocks = blocks_of(markdown);
    let mut longest_first: Vec<usize> = (0..blocks.len())
        .filter(|&i| blocks[i].id.as_deref().is_some_and(|id| !keep_whole(id)))
        .collect();
    longest_first.sort_by_key(|&i| std::cmp::Reverse(size(&blocks[i].text)));
    let mut length = size(markdown);
    let mut shortened = Vec::new();
    for i in longest_first {
        if length <= limit {
            break;
        }
        let block = &mut blocks[i];
        length -= size(&block.text) - size(&block.title);
        block.text = block.title.clone();
        shortened.extend(block.id.clone());
    }
    let text = blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>().join("\n");
    Fitted { text, shortened }
}

/// git 워크트리의 `.git` 파일 내용에서 원래 프로젝트의 폴더 이름을 찾는다. 워크트리가 아니면 None.
pub fn main_project_of(git_file: &str) -> Option<String> {
    static WORKTREE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^gitdir:.*?([^\\/\n]+)[\\/]\.git[\\/]worktrees[\\/]").unwrap());
    Some(WORKTREE.captures(git_file)?[1].to_string())
}

/// 경로의 조각들. Windows에서는 대소문자와 구분자 표기가 달라도 같은 경로다.
fn path_parts(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy();
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    text.split(separators).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

/// 작업 폴더가 `root/<name>/...`이면 <name>, 그 폴더가 git 워크트리면 원래 프로젝트, root면 전역(*).
/// root 밖이면 None. 이름이 달라도 링크를 따라가면 root 안일 수 있다.
pub fn project_of(root: &Path, cwd: &Path) -> Option<String> {
    project_below(root, cwd).or_else(|| project_below(&root.canonicalize().ok()?, &cwd.canonicalize().ok()?))
}

fn project_below(root: &Path, cwd: &Path) -> Option<String> {
    let same = |a: &String, b: &String| if cfg!(windows) { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let (base, parts) = (path_parts(root), path_parts(cwd));
    if parts.len() < base.len() || !base.iter().zip(&parts).all(|(a, b)| same(a, b)) {
        return None;
    }
    let Some(name) = parts.get(base.len()) else {
        return Some(GLOBAL_PROJECT.to_string());
    };
    let main = std::fs::read_to_string(root.join(name).join(".git")).ok().and_then(|text| main_project_of(&text));
    Some(main.unwrap_or_else(|| name.clone()))
}

/// 규칙이 모두 들어가는 컴파일 한도. 서버의 기본 한도(2,000토큰)에서는 규칙 대부분이 표시 없이 빠진다.
/// 에이전트가 더 작은 값을 넘겨도 규칙이 빠지지 않도록 하한으로 쓴다.
const ALL_RULES: [(&str, u64); 3] = [("max_tokens", 100_000), ("max_rules", 500), ("max_antipatterns", 500)];

pub fn with_all_rules(mut request: Value) -> Value {
    for (name, least) in ALL_RULES {
        request[name] = json!(request[name].as_u64().unwrap_or(0).max(least));
    }
    request
}

/// agy의 훅 입력을 Claude Code의 훅 입력으로 바꾼다. 처리할 일이 없으면 None.
/// agy의 PreInvocation은 모델을 부를 때마다 실행되므로, 차례의 첫 호출만 사용자의 질문으로 본다.
pub fn from_agy(input: &Value) -> Option<HookInput> {
    let text = |value: &Value| value.as_str().map(str::to_string);
    let event = text(&input["hookEventName"]).unwrap_or_default();
    let is_prompt = event == "PreInvocation";
    if is_prompt && input["invocationNum"].as_u64().unwrap_or(0) > 0 {
        return None;
    }
    Some(HookInput {
        hook_event_name: if is_prompt { "UserPromptSubmit".into() } else { event },
        session_id: text(&input["conversationId"]).unwrap_or_default(),
        cwd: text(&input["cwd"]).filter(|cwd| !cwd.is_empty()).or_else(|| text(&input["workspacePaths"][0])),
        prompt: text(&input["lastUserInput"]).unwrap_or_default(),
        ..HookInput::default()
    })
}

/// agy는 모르는 필드가 있으면 출력 전체를 버린다.
pub fn agy_reply(text: &str) -> Value {
    if text.is_empty() {
        return json!({});
    }
    json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
}
