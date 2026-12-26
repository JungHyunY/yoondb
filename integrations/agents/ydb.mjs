#!/usr/bin/env node
// 공용 YoonDB 메모리 진입점. Claude Code, agy, codex 등 모든 에이전트가 같은 서버와 같은 DB를 쓴다.
//
//   node ydb.mjs bridge                      stdio MCP <-> 서버 HTTP MCP 중계 (MCP 클라이언트 등록용)
//   node ydb.mjs hook                        Claude Code 훅 (SessionStart / UserPromptSubmit / PreToolUse)
//   node ydb.mjs hook agy                    agy 훅 (SessionStart / PreInvocation)
//   node ydb.mjs recall "<질의>" [--project p]            관련 규칙 조회 (셸 전용 에이전트용)
//   node ydb.mjs remember --actor <이름> --type <종류> --id <id> --title <제목> --content <본문> [--project p] [--tags a,b]
//   node ydb.mjs call <mcp_tool> '<json>'    MCP 도구를 셸에서 직접 호출
//   node ydb.mjs status                      서버 상태 확인 (없으면 기동)

import { spawn } from "node:child_process";
import fs from "node:fs";
import { createInterface } from "node:readline";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { agyReply, commonWords, CONDITION_NAMES, CONDITION_TAG, conditionsFor, fitEntries, fromAgy, isAutomated, mainProjectOf, pickEntries, relatedEntries, withAllRules } from "./injection.mjs";

const TOOLS_DIR = path.dirname(fileURLToPath(import.meta.url));
const ROOT = process.env.YOONDB_ROOT || path.resolve(TOOLS_DIR, "..");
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

/** 작업 폴더가 D:\projects\<name>\... 이면 <name>, 그 폴더가 git 워크트리면 원래 프로젝트, 루트면 전역(*). */
function projectFromCwd(cwd) {
  const rel = path.relative(ROOT, path.resolve(cwd || process.cwd()));
  if (!rel || rel.startsWith("..") || path.isAbsolute(rel)) return GLOBAL_PROJECT;
  const name = rel.split(path.sep)[0];
  const git = path.join(ROOT, name, ".git");
  const isWorktree = fs.statSync(git, { throwIfNoEntry: false })?.isFile();
  return (isWorktree && mainProjectOf(fs.readFileSync(git, "utf8"))) || name;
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
  "For a rule or a decision, user_said = the user's own words copied exactly (\"\" if the user did not say it) and agent_added = everything in the entry beyond those words: your reading of an unclear word, methods, file names. The user compares the two before approving. Never write \"the user asked for\" about something you added.",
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
      if (msg.method === "tools/call" && msg.params?.name === "ydb_compile_context") {
        msg.params.arguments = withAllRules(msg.params.arguments || {});
      }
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

// ---- hook: Claude Code와 agy의 컨텍스트 자동 주입 -----------------------------------------

const IS_AGY = process.argv[3] === "agy";
const HOOK_ACTOR = IS_AGY ? "hook:agy" : "hook:claude-code";

/**
 * 전역(*) 항목과 프로젝트 항목을 각각 컴파일해 합친다.
 * 컴파일러의 질의 채널은 project를 정확히 일치시키므로, 한 번의 호출로는 전역 항목이 빠진다.
 */
async function compileScoped(project, globalRequest, projectRequest) {
  const actor = { actor_id: HOOK_ACTOR, actor_type: "agent" };
  const global = await compile({ ...globalRequest, ...actor, project: GLOBAL_PROJECT });
  const parts = [];
  const ids = new Set(global.included_ids || []);
  if (ids.size) parts.push(global.markdown);
  if (project !== GLOBAL_PROJECT && projectRequest) {
    const scoped = await compile({ ...projectRequest, ...actor, project });
    const fresh = (scoped.included_ids || []).filter((id) => !ids.has(id));
    if (fresh.length) {
      parts.push(`### project: ${project}\n` + pickEntries(scoped.markdown, (id) => !ids.has(id)));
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

/** recall 도구와 같은 검색이다. 도구는 항상 가까운 순으로 돌려주므로, 관련 없는 항목을 거르려면 점수가 필요하다. */
async function recallForPrompt(input, project, prompt) {
  const search = mcpCall(
    "ydb_query_hybrid",
    {
      lexical: prompt,
      semantic_text: prompt,
      fusion: { score_sum: { lexical_weight: 0.1 } },
      // 종류 필터는 서버에 넘기지 않는다. 넘기면 단어 점수의 기준 문서 집합이 작아진다.
      filter: { projects: [...new Set([GLOBAL_PROJECT, project])], statuses: ["active"] },
      limit: 30,
    },
    HOOK_ACTOR,
  );
  const [nodes, found] = await Promise.all([activeNodes(), search]);
  const hits = JSON.parse(found).filter((h) => RECALL_TYPES.includes(h.node.node_type));
  const related = relatedEntries(prompt, hits, commonWords(nodes));
  const fresh = new Set(claimOnce(input, related.map((h) => entryKey(h.node.id))));
  return related
    .filter((h) => fresh.has(entryKey(h.node.id)))
    .map((h) => `- **[${h.node.id}] ${h.node.title}** (${h.node.node_type}, ${h.node.project}): ${h.node.content}`);
}

const STANDING = withAllRules({ profile: "agent", format: "markdown" });

const compileStanding = (project) =>
  compileScoped(project, { ...STANDING, max_context: 0 }, { ...STANDING, max_context: 100 });

const activeNodes = async () => (await http("GET", "/v1/nodes?status=active&limit=500")).json ?? [];

/** 조건부 규칙의 id와 그 조건들. */
async function conditionalEntries() {
  const nodes = await activeNodes();
  return new Map(
    nodes
      .map((n) => [n.id, (n.tags || []).filter((t) => t.startsWith(CONDITION_TAG)).map((t) => t.slice(CONDITION_TAG.length))])
      .filter(([, conditions]) => conditions.length),
  );
}

/** 이 세션에 이미 넣은 것(조건, 항목)을 파일로 기억한다. 도구 훅은 동시에 여러 개가 돌므로 파일 생성으로 하나만 통과시킨다. */
const STATE_DIR = path.join(os.tmpdir(), "yoondb-hook");
const STATE_KEEP_MS = 30 * 24 * 3600 * 1000;
const deliveredDir = (input) => path.join(STATE_DIR, String(input.session_id).replace(/[^\w-]/g, "_"));

function removeOldState() {
  if (!fs.existsSync(STATE_DIR)) return;
  for (const name of fs.readdirSync(STATE_DIR)) {
    const dir = path.join(STATE_DIR, name);
    if (Date.now() - fs.statSync(dir).mtimeMs > STATE_KEEP_MS) fs.rmSync(dir, { recursive: true, force: true });
  }
}

const entryKey = (id) => `entry-${id.replace(/[^\w-]/g, "_")}`;

function claimOnce(input, names) {
  if (!names.length) return [];
  const dir = deliveredDir(input);
  fs.mkdirSync(dir, { recursive: true });
  return names.filter((name) => {
    try {
      fs.closeSync(fs.openSync(path.join(dir, name), "wx"));
      return true;
    } catch {
      return false;
    }
  });
}

/** 지금 시작한 작업에 해당하는 규칙. 한 세션에 한 번만 넣는다. */
async function rulesForWork(input, project) {
  if (input.agent_id) return ""; // 하위 에이전트가 가져가면 본 대화에는 들어오지 않는다
  const claimed = claimOnce(input, conditionsFor(input));
  if (!claimed.length) return "";
  try {
    await ensureServer();
    const conditional = await conditionalEntries();
    const { text } = await compileStanding(project);
    return pickEntries(text, (id) => conditional.get(id)?.some((c) => claimed.includes(c)));
  } catch (e) {
    claimed.forEach((name) => fs.rmSync(path.join(deliveredDir(input), name), { force: true }));
    throw e;
  }
}

async function pendingNotice() {
  const { json } = await http("GET", "/v1/proposals");
  const count = (json?.proposals ?? json ?? []).length;
  return count ? `[YoonDB: ${count} proposals wait for the user's approval in Studio (${BASE}). Tell the user once.]` : "";
}

/** Claude Code는 훅 출력이 10,000자를 넘으면 파일로 빼고 앞부분만 보여준다. 머리말과 알림의 자리를 남긴다. */
const STANDING_LIMIT = IS_AGY ? Infinity : 9000;
const RULE_ID = /^(rule|anti|constraint)-/;

async function onSessionStart(input, project, scope) {
  if (input.source !== "resume") fs.rmSync(deliveredDir(input), { recursive: true, force: true });
  removeOldState();
  await ensureServer();
  // agy의 도구 훅은 규칙을 넣을 수 없으므로, 작업별 규칙도 시작할 때 모두 넣는다.
  if (IS_AGY) claimOnce(input, CONDITION_NAMES);
  const [{ text, ids }, conditional, pending] = await Promise.all([
    compileStanding(project),
    IS_AGY ? new Map() : conditionalEntries(),
    pendingNotice(),
  ]);
  const always = [...ids].filter((id) => !conditional.has(id));
  const later = [...new Set([...ids].flatMap((id) => conditional.get(id) || []))];
  const heading = `[YoonDB shared memory | ${scope} | ${always.length} standing entries. These are the user's instructions for every agent and must be followed.]`;
  const footer = later.length ? `[More of the user's rules are added when that kind of work starts: ${later.join(", ")}.]` : "";
  const fitted = fitEntries(pickEntries(text, (id) => !conditional.has(id)), STANDING_LIMIT, (id) => RULE_ID.test(id));
  // 본문까지 넣은 항목은 이 세션의 질문마다 다시 넣지 않는다.
  claimOnce(input, [...ids].filter((id) => !fitted.shortened.includes(id)).map(entryKey));
  const titlesOnly = fitted.shortened.length
    ? `[${fitted.shortened.length} entries above are titles only. Before work that one of them covers, read it with the recall tool: query = its title, project = ${project}.]`
    : "";
  return [ids.size && heading, ids.size && fitted.text, titlesOnly, footer, pending].filter(Boolean).join("\n");
}

async function onPrompt(input, project, scope) {
  const prompt = String(input.prompt || "").trim();
  if (!prompt || prompt.startsWith("/") || isAutomated(prompt)) return "";
  await ensureServer();
  const [related, rules] = await Promise.all([recallForPrompt(input, project, prompt.slice(0, 500)), rulesForWork(input, project)]);
  return [
    related.length && `[YoonDB shared memory | ${scope} | entries related to this prompt]\n${related.join("\n")}`,
    rules && `${WORK_HEADING}\n${rules}`,
  ]
    .filter(Boolean)
    .join("\n\n");
}

const WORK_HEADING = "[YoonDB shared memory | the user's rules for this kind of work. They must be followed.]";

async function onToolUse(input, project) {
  const rules = await rulesForWork(input, project);
  return rules && `${WORK_HEADING}\n${rules}`;
}

const HOOKS = { SessionStart: onSessionStart, UserPromptSubmit: onPrompt, PreToolUse: onToolUse };

const claudeReply = (event, additionalContext) =>
  additionalContext ? { hookSpecificOutput: { hookEventName: event, additionalContext } } : null;

async function runHook() {
  // 훅은 어떤 경우에도 사용자의 작업을 막지 않는다. 실패하면 조용히 빈 출력으로 끝낸다.
  try {
    const received = JSON.parse((await readStdin()) || "{}");
    const input = IS_AGY ? fromAgy(received) : received;
    if (!input) return process.stdout.write(JSON.stringify(agyReply("")));
    const event = input.hook_event_name;
    const project = projectFromCwd(input.cwd);
    const scope = project === GLOBAL_PROJECT ? "global" : `global + project ${project}`;
    const text = await HOOKS[event]?.(input, project, scope);
    const reply = IS_AGY ? agyReply(text) : claudeReply(event, text);
    if (reply) process.stdout.write(JSON.stringify(reply));
  } catch {
    /* 무시 */
  }
}

// ---- 셸 전용 에이전트용 명령 ---------------------------------------------------------------

async function runRecall(args) {
  const query = args[0] && !args[0].startsWith("--") ? args[0] : undefined;
  const project = flag(args, "--project") || projectFromCwd();
  await ensureServer();
  const out = await compile(
    withAllRules({ profile: "agent", format: "markdown", project, query, actor_id: process.env.YOONDB_ACTOR_ID || "cli:recall" }),
  );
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
    user_said: flag(args, "--user-said"),
    agent_added: flag(args, "--agent-added"),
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
