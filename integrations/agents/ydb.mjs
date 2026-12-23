#!/usr/bin/env node
// 공용 YoonDB 메모리 진입점. Claude Code, agy, codex 등 모든 에이전트가 같은 서버와 같은 DB를 쓴다.
//
//   node ydb.mjs bridge                      stdio MCP <-> 서버 HTTP MCP 중계 (MCP 클라이언트 등록용)
//   node ydb.mjs hook                        Claude Code 훅 (SessionStart / UserPromptSubmit)
//   node ydb.mjs recall "<질의>" [--project p]            관련 규칙 조회 (셸 전용 에이전트용)
//   node ydb.mjs remember --actor <이름> --type <종류> --id <id> --title <제목> --content <본문> [--project p] [--tags a,b]
//   node ydb.mjs call <mcp_tool> '<json>'    MCP 도구를 셸에서 직접 호출
//   node ydb.mjs status                      서버 상태 확인 (없으면 기동)

import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import path from "node:path";
import { fileURLToPath } from "node:url";

const TOOLS_DIR = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(TOOLS_DIR, "..");
const EXE = process.env.YOONDB_EXE || path.join(TOOLS_DIR, "yoondb.exe");
const DB = process.env.YOONDB_MEMORY_DB || path.join(ROOT, "memory.ydb");
const PORT = process.env.YOONDB_MEMORY_PORT || "4117";
const BASE = `http://127.0.0.1:${PORT}`;
const GLOBAL_PROJECT = "*";
// 에이전트의 쓰기는 사용자가 Studio에서 승인할 때까지 제안으로 보관한다.
const SERVE_OPTIONS = ["--require-approval"];

const samePath = (a, b) =>
  path.resolve(a).replaceAll("\\", "/").toLowerCase() === path.resolve(b).replaceAll("\\", "/").toLowerCase();

async function http(method, route, body, headers = {}, timeoutMs = 8000) {
  const res = await fetch(BASE + route, {
    method,
    headers: { "Content-Type": "application/json", ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeoutMs),
  });
  const text = await res.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    /* 본문이 JSON이 아니면 text로만 다룬다 */
  }
  return { status: res.status, headers: res.headers, json, text };
}

async function serverIsOurs() {
  try {
    const { json } = await http("GET", "/health", undefined, {}, 700);
    return Boolean(json && json.status === "ok" && samePath(json.db, DB));
  } catch {
    return false;
  }
}

/** 서버가 없으면 분리된 프로세스로 띄운다. 여러 에이전트가 동시에 시도해도 파일 잠금으로 하나만 살아남는다. */
async function ensureServer() {
  if (await serverIsOurs()) return;
  spawn(EXE, ["serve", "--db", DB, "--port", PORT, ...SERVE_OPTIONS], {
    detached: true,
    stdio: "ignore",
    windowsHide: true,
  }).unref();
  for (let i = 0; i < 40; i++) {
    await new Promise((r) => setTimeout(r, 150));
    if (await serverIsOurs()) return;
  }
  throw new Error(`yoondb memory server did not come up on ${BASE} (db: ${DB})`);
}

/** 작업 폴더가 D:\projects\<name>\... 이면 <name>, 루트면 전역(*). */
function projectFromCwd(cwd) {
  const rel = path.relative(ROOT, path.resolve(cwd || process.cwd()));
  if (!rel || rel.startsWith("..") || path.isAbsolute(rel)) return GLOBAL_PROJECT;
  return rel.split(path.sep)[0];
}

async function compile(request) {
  const { status, json, text } = await http("POST", "/v1/compile", request);
  if (status !== 200 || !json) throw new Error(`compile failed (HTTP ${status}): ${text}`);
  return json;
}

function flag(args, name) {
  const i = args.indexOf(name);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
}

async function readStdin() {
  let data = "";
  for await (const chunk of process.stdin) data += chunk;
  return data;
}

// ---- bridge: stdio MCP <-> HTTP MCP -------------------------------------------------------

// MCP initialize 응답의 instructions로 전달된다. 에이전트별 지침 파일 없이 사용 규칙을 공유하는 통로다.
const MCP_INSTRUCTIONS = [
  "Shared long-term memory for every agent working under D:\\projects (one database, all agents read and write it).",
  "READ before starting work: call ydb_compile_context with project = the folder name under D:\\projects (use \"*\" at the root) to get the standing rules. Entries with project \"*\" apply everywhere.",
  "LOOK UP anything else with recall: query = your question in plain words, project = the folder name.",
  "WRITE as soon as it is settled, with ydb_commit_node: decisions the user confirmed and why (decision), corrections and prohibitions from the user or pitfalls likely to recur (constraint / antipattern), environment facts not visible in code or git (fact).",
  "Do NOT write progress notes, one-off task logs, things readable from the code, guesses, or secrets.",
  "Node ids are lowercase kebab-case with a kind prefix (rule-, anti-, decision-, fact-, example-); project-scoped ids put the project name after the prefix. Update an entry by reusing its id; do not create near-duplicates.",
  "Always pass your own agent name as actor_id.",
  "Your writes are saved as proposals and are not used until the user approves them in Studio (http://127.0.0.1:4117). Tell the user when you have proposed something, and do not submit it again.",
].join("\n");

async function runBridge() {
  let sessionId = null;
  let queue = Promise.resolve();
  const reply = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");

  const handle = async (line) => {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    // 알림(id 없음)에는 응답하지 않는다. 서버는 알림을 모르므로 전달하지도 않는다.
    if (msg.id === undefined || msg.id === null) return;
    try {
      await ensureServer();
      const headers = sessionId ? { "Mcp-Session-Id": sessionId } : {};
      const res = await http("POST", "/mcp", msg, headers, 30000);
      const issued = res.headers.get("mcp-session-id");
      if (issued) sessionId = issued;
      if (msg.method === "initialize" && res.json?.result) res.json.result.instructions = MCP_INSTRUCTIONS;
      reply(res.json ?? { jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: res.text } });
    } catch (e) {
      reply({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: String(e.message || e) } });
    }
  };

  const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on("line", (line) => {
    if (line.trim()) queue = queue.then(() => handle(line));
  });
  await new Promise((resolve) => rl.on("close", resolve));
  await queue;
}

// ---- hook: Claude Code 컨텍스트 자동 주입 -----------------------------------------------

/** 마크다운 불릿 중 이미 나온 노드([id])를 뺀다. 불릿 뒤의 이어지는 줄은 그 불릿에 속한다. */
function dropSeenEntries(markdown, seen) {
  const out = [];
  let skipping = false;
  for (const line of markdown.split("\n")) {
    const bullet = line.match(/^- \*\*\[([^\]]+)\]/);
    if (bullet) skipping = seen.has(bullet[1]);
    else if (/^(#|[A-Z]:$)/.test(line)) skipping = false;
    if (!skipping) out.push(line);
  }
  return out.join("\n");
}

/**
 * 전역(*) 항목과 프로젝트 항목을 각각 컴파일해 합친다.
 * 컴파일러의 질의 채널은 project를 정확히 일치시키므로, 한 번의 호출로는 전역 항목이 빠진다.
 */
async function compileScoped(project, globalRequest, projectRequest) {
  const actor = { actor_id: "hook:claude-code", actor_type: "agent" };
  const global = await compile({ ...globalRequest, ...actor, project: GLOBAL_PROJECT });
  const parts = [];
  const ids = new Set(global.included_ids || []);
  if (ids.size) parts.push(global.markdown);
  if (project !== GLOBAL_PROJECT && projectRequest) {
    const scoped = await compile({ ...projectRequest, ...actor, project });
    const fresh = (scoped.included_ids || []).filter((id) => !ids.has(id));
    if (fresh.length) {
      parts.push(`### project: ${project}\n` + dropSeenEntries(scoped.markdown, ids));
      fresh.forEach((id) => ids.add(id));
    }
  }
  return { text: parts.join("\n\n"), ids };
}

async function mcpCall(tool, args, clientName) {
  const init = await http("POST", "/mcp", {
    jsonrpc: "2.0",
    id: 1,
    method: "initialize",
    params: { clientInfo: { name: clientName } },
  });
  const sid = init.headers.get("mcp-session-id");
  const res = await http(
    "POST",
    "/mcp",
    { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: tool, arguments: args } },
    sid ? { "Mcp-Session-Id": sid } : {},
    30000,
  );
  const result = res.json?.result;
  if (!result || result.isError) throw new Error(res.json?.error?.message || result?.content?.[0]?.text || res.text);
  return result.content[0].text;
}

// 상시 규칙(constraint, antipattern)은 세션 시작 때 주입하므로, 프롬프트에서는 나머지 종류만 찾는다.
const RECALL_TYPES = ["fact", "decision", "exemplar", "note", "artifact"];
// 하한은 yoondb의 bench/usability 질문으로 정했다. 의미 점수가 없으면(임베딩 서버 없이 실행) 단어 점수로 거른다.
const RECALL_MIN_SEMANTIC = 0.5;
const RECALL_MIN_LEXICAL = 6.0;
const RECALL_MAX_HITS = 5;

const isRelevant = (hit) =>
  hit.semantic_score == null ? (hit.lexical_score || 0) >= RECALL_MIN_LEXICAL : hit.semantic_score >= RECALL_MIN_SEMANTIC;

/** recall 도구와 같은 검색이다. 도구는 항상 가까운 순으로 돌려주므로, 관련 없는 항목을 거르려면 점수가 필요하다. */
async function recallForPrompt(project, prompt) {
  const hits = JSON.parse(
    await mcpCall(
      "ydb_query_hybrid",
      {
        lexical: prompt,
        semantic_text: prompt,
        fusion: { score_sum: { lexical_weight: 0.1 } },
        // 종류 필터는 서버에 넘기지 않는다. 넘기면 단어 점수의 기준 문서 집합이 작아진다.
        filter: { projects: [...new Set([GLOBAL_PROJECT, project])], statuses: ["active"] },
        limit: 30,
      },
      "hook:claude-code",
    ),
  );
  return hits
    .filter((h) => RECALL_TYPES.includes(h.node.node_type) && isRelevant(h))
    .slice(0, RECALL_MAX_HITS)
    .map((h) => `- **[${h.node.id}] ${h.node.title}** (${h.node.node_type}, ${h.node.project}): ${h.node.content}`);
}

async function runHook() {
  // 훅은 어떤 경우에도 사용자의 작업을 막지 않는다. 실패하면 조용히 빈 출력으로 끝낸다.
  try {
    const input = JSON.parse((await readStdin()) || "{}");
    const event = input.hook_event_name;
    const project = projectFromCwd(input.cwd);
    await ensureServer();

    const scope = project === GLOBAL_PROJECT ? "global" : `global + project ${project}`;
    const full = { profile: "agent", format: "markdown", max_node_tokens: 4000 };
    let heading;
    let body;

    if (event === "SessionStart") {
      // 에이전트 규칙의 원본이 이 메모리이므로 상시 규칙은 빠짐없이 주입한다.
      const standing = { ...full, max_tokens: 12000, max_rules: 500, max_antipatterns: 100 };
      const { text, ids } = await compileScoped(project, { ...standing, max_context: 0 }, { ...standing, max_context: 100 });
      if (!ids.size) return;
      heading = `[YoonDB shared memory | ${scope} | ${ids.size} standing entries. These are the user's instructions for every agent and must be followed.]`;
      body = text;
    } else if (event === "UserPromptSubmit") {
      const prompt = String(input.prompt || "").trim();
      if (!prompt || prompt.startsWith("/")) return;
      const related = await recallForPrompt(project, prompt.slice(0, 500));
      if (!related.length) return;
      heading = `[YoonDB shared memory | ${scope} | entries related to this prompt]`;
      body = related.join("\n");
    } else {
      return;
    }

    process.stdout.write(
      JSON.stringify({ hookSpecificOutput: { hookEventName: event, additionalContext: `${heading}\n${body}` } }),
    );
  } catch {
    /* 무시 */
  }
}

// ---- 셸 전용 에이전트용 명령 ---------------------------------------------------------------

async function runRecall(args) {
  const query = args[0] && !args[0].startsWith("--") ? args[0] : undefined;
  const project = flag(args, "--project") || projectFromCwd();
  await ensureServer();
  const out = await compile({
    profile: "agent",
    format: "markdown",
    project,
    query,
    actor_id: process.env.YOONDB_ACTOR_ID || "cli:recall",
  });
  console.log(out.markdown);
}

async function runRemember(args) {
  const actor = flag(args, "--actor") || process.env.YOONDB_ACTOR_ID;
  const required = { "--actor": actor, "--type": flag(args, "--type"), "--id": flag(args, "--id") };
  required["--title"] = flag(args, "--title");
  required["--content"] = flag(args, "--content");
  const missing = Object.entries(required).filter(([, v]) => !v).map(([k]) => k);
  if (missing.length) throw new Error(`missing ${missing.join(", ")}`);

  await ensureServer();
  const node = {
    id: required["--id"],
    node_type: required["--type"],
    project: flag(args, "--project") || projectFromCwd(),
    title: required["--title"],
    content: required["--content"],
    tags: (flag(args, "--tags") || "").split(",").map((t) => t.trim()).filter(Boolean),
  };
  const { status, text } = await http("POST", "/v1/commit", {
    actor_id: actor,
    actor_type: "agent",
    message: `remember ${node.id}`,
    upsert_nodes: [node],
  });
  if (status !== 200) throw new Error(`commit failed (HTTP ${status}): ${text}`);
  console.log(text);
}

async function runCall(args) {
  const [tool, rawJson] = args;
  if (!tool) throw new Error("usage: call <mcp_tool> '<json>'");
  await ensureServer();
  console.log(await mcpCall(tool, JSON.parse(rawJson || "{}"), process.env.YOONDB_ACTOR_ID || "cli:call"));
}

async function runStatus() {
  await ensureServer();
  const { json } = await http("GET", "/health");
  console.log(JSON.stringify({ ...json, endpoint: BASE, studio: `${BASE}/` }, null, 2));
}

const [mode, ...rest] = process.argv.slice(2);
const modes = { bridge: runBridge, hook: runHook, recall: runRecall, remember: runRemember, call: runCall, status: runStatus };
if (!modes[mode]) {
  console.error(`usage: node ydb.mjs <${Object.keys(modes).join("|")}> ...`);
  process.exit(2);
}
modes[mode](rest).catch((e) => {
  console.error(`ydb ${mode} error: ${e.message || e}`);
  process.exit(1);
});
