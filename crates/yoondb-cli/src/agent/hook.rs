//! `yoondb hook claude|agy`: 세션 시작, 질문, 도구 호출 때 사용자의 규칙을 에이전트의 컨텍스트에 넣는다.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::injection::*;
use super::memory::{home_dir, Memory};
use super::names::{named_projects, Named};
use super::session::SessionFile;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Agent {
    Claude,
    Agy,
}

impl Agent {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "agy" => Some(Self::Agy),
            _ => None,
        }
    }

    fn actor(self) -> &'static str {
        match self {
            Self::Claude => "hook:claude-code",
            Self::Agy => "hook:agy",
        }
    }

    /// Claude Code는 훅 출력이 10,000자를 넘으면 파일로 빼고 앞부분만 보여준다. 머리말과 알림의 자리를 남긴다.
    fn standing_limit(self) -> usize {
        match self {
            Self::Claude => 9000,
            Self::Agy => usize::MAX,
        }
    }

    fn reply(self, event: &str, text: &str) -> Option<Value> {
        match self {
            Self::Agy => Some(agy_reply(text)),
            Self::Claude if text.is_empty() => None,
            Self::Claude => Some(json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } })),
        }
    }
}

/// 훅은 어떤 경우에도 사용자의 작업을 막지 않는다. 실패하면 조용히 빈 출력으로 끝낸다.
pub fn run(agent: Agent) {
    std::panic::set_hook(Box::new(|_| {}));
    if let Ok(Ok(Some(reply))) = std::panic::catch_unwind(|| answer(agent)) {
        print!("{reply}");
    }
}

fn answer(agent: Agent) -> Result<Option<Value>, String> {
    let mut received = String::new();
    std::io::stdin().read_to_string(&mut received).map_err(|e| e.to_string())?;
    let input = match agent {
        Agent::Claude => serde_json::from_str(&received).map_err(|e| e.to_string())?,
        Agent::Agy => {
            let received = serde_json::from_str(&received).map_err(|e| e.to_string())?;
            match from_agy(&received) {
                Some(input) => input,
                None => return Ok(agent.reply("", "")),
            }
        }
    };
    if ["SessionStart", "UserPromptSubmit"].contains(&input.hook_event_name.as_str()) {
        if let Some(file) = SessionFile::of_agent(&home_dir()?) {
            file.write(&input.session_id);
        }
    }
    let memory = Memory::connected()?;
    let cwd = match &input.cwd {
        Some(cwd) => PathBuf::from(cwd),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let Some(project) = project_of(&memory.root, &cwd) else {
        return Ok(agent.reply("", ""));
    };
    let text = Hook { agent, memory, input: &input, project }.text()?;
    Ok(agent.reply(&input.hook_event_name, &text))
}

/// 컴파일된 규칙과 거기 들어간 항목의 id(순서대로).
struct Compiled {
    text: String,
    ids: Vec<String>,
}

struct Hook<'a> {
    agent: Agent,
    memory: Memory,
    input: &'a HookInput,
    project: String,
}

const WORK_HEADING: &str = "[YoonDB shared memory | the user's rules for this kind of work. They must be followed.]";
/// 상시 규칙은 세션 시작 때 넣으므로, 질문에서는 나머지 종류만 찾는다.
const RECALL_TYPES: [&str; 5] = ["fact", "decision", "exemplar", "note", "artifact"];
/// 질문이 다른 프로젝트를 부를 때 넣는 그 프로젝트 항목들의 글자 수.
const NAMED_LIMIT: usize = 4500;

impl Hook<'_> {
    fn text(&self) -> Result<String, String> {
        match self.input.hook_event_name.as_str() {
            "SessionStart" => self.on_session_start(),
            "UserPromptSubmit" => self.on_prompt(),
            "PreToolUse" => Ok(work_section(self.rules_for_work()?)),
            _ => Ok(String::new()),
        }
    }

    fn scope(&self) -> String {
        if self.project == GLOBAL_PROJECT { "global".into() } else { format!("global + project {}", self.project) }
    }

    fn ensure_server(&self) -> Result<(), String> {
        self.memory.ensure_server(&std::env::current_exe().map_err(|e| e.to_string())?)
    }

    fn on_session_start(&self) -> Result<String, String> {
        let delivered = self.delivered();
        if self.input.source.as_deref() != Some("resume") {
            delivered.forget();
        }
        remove_old_state();
        self.ensure_server()?;
        let conditional = self.conditional(&self.active_nodes()?);
        if self.agent == Agent::Agy {
            delivered.claim(condition_names().into_iter().map(str::to_string).collect());
        }
        let own: Vec<String> = Some(self.project.clone()).filter(|p| p != GLOBAL_PROJECT).into_iter().collect();
        let Compiled { text, ids } = self.compile_standing(&own)?;
        let fitted = fit_entries(&pick_entries(&text, |id| !conditional.contains_key(id)), self.agent.standing_limit(), is_rule);
        // 본문까지 넣은 항목은 이 세션의 질문마다 다시 넣지 않는다.
        delivered.claim(ids.iter().filter(|id| !fitted.shortened.contains(id)).map(|id| entry_key(id)).collect());

        let mut parts = Vec::new();
        if !ids.is_empty() {
            let always = ids.iter().filter(|id| !conditional.contains_key(*id)).count();
            parts.push(format!(
                "[YoonDB shared memory | {} | {always} standing entries. These are the user's instructions for every agent and must be followed.]",
                self.scope()
            ));
            parts.push(fitted.text.clone());
        }
        parts.push(titles_only_notice(&fitted, &self.project));
        let mut later: Vec<&str> = Vec::new();
        for condition in ids.iter().filter_map(|id| conditional.get(id)).flatten() {
            if !later.contains(&condition.as_str()) {
                later.push(condition);
            }
        }
        if !later.is_empty() {
            parts.push(format!("[More of the user's rules are added when that kind of work starts: {}.]", later.join(", ")));
        }
        parts.push(self.pending_notice()?);
        Ok(join_filled(&parts, "\n"))
    }

    fn on_prompt(&self) -> Result<String, String> {
        let prompt = self.input.prompt.trim();
        if prompt.is_empty() || prompt.starts_with('/') || is_automated(prompt) {
            return Ok(String::new());
        }
        self.ensure_server()?;
        let prompt: String = prompt.chars().take(500).collect();
        let nodes = self.active_nodes()?;
        let Named { by_name, by_topic } = named_projects(&prompt, &nodes, &self.project);
        let mut parts = self.open_named(by_name, &nodes)?;
        let related = self.recall(&prompt, &nodes, by_topic)?;
        let related = if related.is_empty() {
            String::new()
        } else {
            format!("[YoonDB shared memory | {} | entries related to this prompt]\n{}", self.scope(), related.join("\n"))
        };
        parts.extend([related, work_section(self.rules_for_work()?)]);
        Ok(join_filled(&parts, "\n\n"))
    }

    /// 질문이 다른 프로젝트를 부르면, 그 폴더에서 시작했을 때 받는 항목을 넣는다. 한 세션에 프로젝트마다 한 번이다.
    fn open_named(&self, named: Vec<String>, nodes: &[Node]) -> Result<Vec<String>, String> {
        let delivered = self.delivered();
        let named: Vec<String> = named
            .into_iter()
            .filter(|project| !delivered.claim(vec![project_key(project)]).is_empty())
            .collect();
        let section = |project: &String| {
            let compiled = self.compile(project, 100)?;
            let conditional = self.conditional(nodes);
            let own: HashSet<&str> = nodes.iter().filter(|n| n.project == *project).map(|n| n.id.as_str()).collect();
            let picked = pick_entries(&compiled.text, |id| own.contains(id) && !conditional.contains_key(id));
            let fitted = fit_entries(&picked, NAMED_LIMIT / named.len(), is_rule);
            let whole = |id: &&String| own.contains(id.as_str()) && !fitted.shortened.contains(id);
            delivered.claim(compiled.ids.iter().filter(whole).map(|id| entry_key(id)).collect());
            let heading = format!("[YoonDB shared memory | project {project}, which this prompt names]");
            Ok(join_filled(&[heading, fitted.text.clone(), titles_only_notice(&fitted, project)], "\n"))
        };
        named
            .iter()
            .map(section)
            .collect::<Result<_, String>>()
            .inspect_err(|_| delivered.release(&named.iter().map(|p| project_key(p)).collect::<Vec<_>>()))
    }

    /// 이 세션에서 쓰는 프로젝트들: 작업 폴더의 것과 질문이 부른 것.
    fn projects(&self, nodes: &[Node]) -> Vec<String> {
        let delivered = self.delivered();
        let named: BTreeSet<&String> = nodes.iter().map(|n| &n.project).filter(|p| delivered.has(&project_key(p))).collect();
        let own = Some(&self.project).filter(|p| *p != GLOBAL_PROJECT);
        own.into_iter().chain(named).cloned().collect()
    }

    fn conditional(&self, nodes: &[Node]) -> HashMap<String, Vec<String>> {
        match self.agent {
            Agent::Claude => conditional_entries(nodes),
            // agy의 도구 훅은 규칙을 넣을 수 없으므로, 작업별 규칙도 처음부터 모두 넣는다.
            Agent::Agy => HashMap::new(),
        }
    }

    /// 지금 시작한 작업에 해당하는 규칙. 한 세션에 한 번만 넣는다.
    fn rules_for_work(&self) -> Result<String, String> {
        if self.input.agent_id.is_some() {
            return Ok(String::new()); // 하위 에이전트가 가져가면 본 대화에는 들어오지 않는다
        }
        let conditions = conditions_for(self.input).into_iter().map(str::to_string).collect();
        let delivered = self.delivered();
        let claimed = delivered.claim(conditions);
        if claimed.is_empty() {
            return Ok(String::new());
        }
        let rules = || {
            self.ensure_server()?;
            let nodes = self.active_nodes()?;
            let conditional = conditional_entries(&nodes);
            let compiled = self.compile_standing(&self.projects(&nodes))?;
            Ok(pick_entries(&compiled.text, |id| {
                conditional.get(id).is_some_and(|conditions| conditions.iter().any(|c| claimed.contains(c)))
            }))
        };
        rules().inspect_err(|_| delivered.release(&claimed))
    }

    /// recall 도구와 같은 검색이다. 도구는 항상 가까운 순으로 돌려주므로, 관련 없는 항목을 거르려면 점수가 필요하다.
    fn recall(&self, prompt: &str, nodes: &[Node], topics: Vec<String>) -> Result<Vec<String>, String> {
        let mut projects = vec![GLOBAL_PROJECT.to_string()];
        projects.extend(self.projects(nodes));
        projects.extend(topics);
        let query = json!({
            "lexical": prompt,
            "semantic_text": prompt,
            "fusion": { "score_sum": { "lexical_weight": 0.1 } },
            // 종류 필터는 서버에 넘기지 않는다. 넘기면 단어 점수의 기준 문서 집합이 작아진다.
            "filter": { "projects": projects, "statuses": ["active"] },
            "limit": 30,
        });
        let found = self.memory.call_tool("ydb_query_hybrid", &query, self.agent.actor())?;
        let mut hits: Vec<Hit> = serde_json::from_str(&found).map_err(|e| e.to_string())?;
        hits.retain(|hit| RECALL_TYPES.contains(&hit.node.node_type.as_str()));
        let related = related_entries(prompt, &hits, |word| is_common_word(word, nodes, COMMON_SHARE));
        let fresh: HashSet<String> =
            self.delivered().claim(related.iter().map(|hit| entry_key(&hit.node.id)).collect()).into_iter().collect();
        Ok(related
            .iter()
            .map(|hit| &hit.node)
            .filter(|node| fresh.contains(&entry_key(&node.id)))
            .map(|n| format!("- **[{}] {}** ({}, {}): {}", n.id, n.title, n.node_type, n.project, n.content))
            .collect())
    }

    fn active_nodes(&self) -> Result<Vec<Node>, String> {
        let reply = self.memory.get("/v1/nodes?status=active&brief=true&limit=100000", Duration::from_secs(8))?;
        serde_json::from_str(&reply.text).map_err(|e| e.to_string())
    }

    fn compile(&self, project: &str, max_context: u32) -> Result<Compiled, String> {
        let request = with_all_rules(json!({
            "profile": "agent",
            "format": "markdown",
            "project": project,
            "max_context": max_context,
            "actor_id": self.agent.actor(),
            "actor_type": "agent",
        }));
        let reply = self.memory.post("/v1/compile", &request, None)?;
        let compiled = reply.json.filter(|json| json["markdown"].is_string()).ok_or(reply.text)?;
        let ids = compiled["included_ids"].as_array().into_iter().flatten().filter_map(|id| id.as_str().map(str::to_string));
        Ok(Compiled { ids: ids.collect(), text: compiled["markdown"].as_str().unwrap_or_default().to_string() })
    }

    /// 전역(*) 항목과 프로젝트 항목을 각각 컴파일해 합친다.
    /// 컴파일러의 질의 채널은 project를 정확히 일치시키므로, 한 번의 호출로는 전역 항목이 빠진다.
    fn compile_standing(&self, projects: &[String]) -> Result<Compiled, String> {
        let global = self.compile(GLOBAL_PROJECT, 0)?;
        let mut parts = Vec::new();
        let mut ids = global.ids;
        if !ids.is_empty() {
            parts.push(global.text);
        }
        for project in projects {
            let scoped = self.compile(project, 100)?;
            let fresh: Vec<String> = scoped.ids.into_iter().filter(|id| !ids.contains(id)).collect();
            if !fresh.is_empty() {
                let picked = pick_entries(&scoped.text, |id| !ids.iter().any(|known| known == id));
                parts.push(format!("### project: {project}\n{picked}"));
                ids.extend(fresh);
            }
        }
        Ok(Compiled { text: parts.join("\n\n"), ids })
    }

    fn pending_notice(&self) -> Result<String, String> {
        let reply = self.memory.get("/v1/proposals", Duration::from_secs(8))?.json.unwrap_or_default();
        let count = reply["proposals"].as_array().or(reply.as_array()).map_or(0, Vec::len);
        if count == 0 {
            return Ok(String::new());
        }
        Ok(format!(
            "[YoonDB: {count} proposals wait for the user's approval in Studio ({}). Tell the user once.]",
            self.memory.base()
        ))
    }

    fn delivered(&self) -> Delivered {
        Delivered { dir: state_dir().join(file_name(&self.input.session_id)) }
    }
}

fn titles_only_notice(fitted: &Fitted, project: &str) -> String {
    if fitted.shortened.is_empty() {
        return String::new();
    }
    format!(
        "[{} entries above are titles only. Before work that one of them covers, read it with the recall tool: query = its title, project = {project}.]",
        fitted.shortened.len()
    )
}

fn work_section(rules: String) -> String {
    if rules.is_empty() { rules } else { format!("{WORK_HEADING}\n{rules}") }
}

fn join_filled(parts: &[String], separator: &str) -> String {
    parts.iter().filter(|p| !p.is_empty()).map(String::as_str).collect::<Vec<_>>().join(separator)
}

/// 조건부 규칙의 id와 그 조건들.
fn conditional_entries(nodes: &[Node]) -> HashMap<String, Vec<String>> {
    nodes
        .iter()
        .map(|node| {
            let conditions = node.tags.iter().filter_map(|tag| tag.strip_prefix(CONDITION_TAG)).map(str::to_string);
            (node.id.clone(), conditions.collect::<Vec<_>>())
        })
        .filter(|(_, conditions)| !conditions.is_empty())
        .collect()
}

fn state_dir() -> PathBuf {
    std::env::temp_dir().join("yoondb-hook")
}

fn file_name(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn project_key(project: &str) -> String {
    format!("project-{}", file_name(project))
}

fn entry_key(id: &str) -> String {
    format!("entry-{}", file_name(id))
}

/// 이 세션에 이미 넣은 것(조건, 항목)을 파일로 기억한다. 도구 훅은 동시에 여러 개가 돌므로 파일 생성으로 하나만 통과시킨다.
struct Delivered {
    dir: PathBuf,
}

impl Delivered {
    /// 아직 넣지 않은 이름만 돌려주고, 넣은 것으로 기억한다.
    fn claim(&self, names: Vec<String>) -> Vec<String> {
        if names.is_empty() || fs::create_dir_all(&self.dir).is_err() {
            return Vec::new();
        }
        let is_first = |name: &String| fs::OpenOptions::new().write(true).create_new(true).open(self.dir.join(name)).is_ok();
        names.into_iter().filter(is_first).collect()
    }

    fn has(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    fn release(&self, names: &[String]) {
        for name in names {
            let _ = fs::remove_file(self.dir.join(name));
        }
    }

    fn forget(&self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn remove_old_state() {
    const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
    let is_old = |path: &Path| {
        let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
        modified.and_then(|m| m.elapsed().ok()).is_some_and(|age| age > KEEP)
    };
    for entry in fs::read_dir(state_dir()).into_iter().flatten().flatten() {
        if is_old(&entry.path()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
