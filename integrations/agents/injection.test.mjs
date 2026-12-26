import assert from "node:assert/strict";
import { test } from "node:test";
import { agyReply, commonWords, conditionsFor, fitEntries, fromAgy, isAutomated, mainProjectOf, pickEntries, relatedEntries, withAllRules } from "./injection.mjs";

const hit = (id, project, title, lexical_score, extra = {}) => ({
  lexical_score,
  node: { id, project, title, tags: [], content: "", ...extra.node },
  ...extra.hit,
});
const ids = (hits) => hits.map((h) => h.node.id);

test("messages that no person typed are automated", () => {
  assert.equal(isAutomated("<task-notification>\n<task-id>b1</task-id>"), true);
  assert.equal(isAutomated("<system-reminder>\n[SYSTEM NOTIFICATION - NOT USER INPUT]"), true);
  assert.equal(isAutomated("<local-command-stdout>Set model</local-command-stdout>"), true);
  assert.equal(isAutomated("This session is being continued from a previous conversation that ran"), true);
  assert.equal(isAutomated("<div>가 왜 안 보여?"), false);
  assert.equal(isAutomated("빌드 실패"), false);
});

test("a shared entry needs a prompt word in its title, id or tags", () => {
  const gch = hit("decision-gch-merged", "*", "GCH 모드를 없애고 공통 규칙으로 통합", 6.2);
  const alias = hit("fact-blue-bird-alias", "*", "용어: '블루 앱'는 BlueBird", 16.7);
  assert.deepEqual(ids(relatedEntries("gch가 뭐였지?", [alias, gch])), ["decision-gch-merged"]);
  assert.deepEqual(ids(relatedEntries("아니지 대상이 전국인데 내 llm을 붙이면 안되지", [alias, gch])), []);
});

test("Korean words match without their particles, Latin words only as whole words", () => {
  const blue = hit("fact-blue-bird-alias", "*", "용어: '블루 앱'는 BlueBird", 12);
  const sap = hit("fact-map-sap", "*", "회사 업무 시스템", 7, { node: { tags: ["company"] } });
  assert.deepEqual(ids(relatedEntries("블루버드은 어떻게 돼?", [blue])), ["fact-blue-bird-alias"]);
  assert.deepEqual(ids(relatedEntries("agent blue 고도화하자", [blue, sap])), ["fact-blue-bird-alias"]);
});

test("a shared entry also matches on two English words of its content", () => {
  const gch = hit("decision-gch-merged", "*", "GCH 모드를 없애고 통합", 8, { node: { content: "'GCH'(GEMINI CODING HELPER) 모드는 폐지" } });
  assert.deepEqual(ids(relatedEntries("is the Gemini coding helper mode still a thing", [gch])), ["decision-gch-merged"]);
  assert.deepEqual(ids(relatedEntries("what is Gemini", [gch])), []);
});

test("an entry of the current project needs only the score", () => {
  const own = hit("decision-app-camera", "app", "카메라 장면", 6.5);
  const weak = hit("decision-app-sound", "app", "효과음", 5.9);
  assert.deepEqual(ids(relatedEntries("리플레이 재생은?", [own, weak])), ["decision-app-camera"]);
});

test("a word that many entries use does not name a shared entry", () => {
  const nodes = ["에이전트 메모리", "에이전트가 쓰는 규칙", "맥북 모델", "포트"].map((title, i) => ({ id: `fact-${i}`, title, tags: [], content: "" }));
  const common = commonWords(nodes, 0.3);
  const memory = hit("fact-memory", "*", "공용 에이전트 메모리", 14);
  const mac = hit("fact-mac", "*", "맥북 에이전트", 14);
  assert.deepEqual(ids(relatedEntries("에이전트가 왜 그래?", [memory, mac], common)), []);
  assert.deepEqual(ids(relatedEntries("맥북에 에이전트 깔아줘", [memory, mac], common)), ["fact-mac"]);
});

test("a common word still finds an entry of the current project", () => {
  const own = hit("decision-app-agent", "app", "에이전트 역할", 9);
  assert.deepEqual(ids(relatedEntries("에이전트가 왜 그래?", [own], new Set(["에이"]))), ["decision-app-agent"]);
});

test("a meaning score, when there is one, decides alone", () => {
  const near = hit("fact-a", "*", "무관한 제목", 0, { hit: { semantic_score: 0.6 } });
  const far = hit("fact-b", "*", "질문 단어", 9, { hit: { semantic_score: 0.4 } });
  assert.deepEqual(ids(relatedEntries("질문 단어", [near, far])), ["fact-a"]);
});

test("tool calls name the kind of work", () => {
  const read = (file_path) => conditionsFor({ tool_name: "Read", tool_input: { file_path } });
  assert.deepEqual(read("D:/projects/x/src/main.rs"), ["code"]);
  assert.deepEqual(read("D:\\projects\\x\\App.tsx"), ["code", "ui"]);
  assert.deepEqual(read("D:/projects/x/README.md"), []);
  const bash = (command) => conditionsFor({ tool_name: "Bash", tool_input: { command } });
  assert.deepEqual(bash("sed -n 1,20p src/a.py"), ["code"]);
  assert.deepEqual(bash("git add -A && git commit -m x"), ["commit"]);
  assert.deepEqual(bash("git log --oneline"), []);
  assert.deepEqual(conditionsFor({ tool_name: "mcp__yoondb-memory__ydb_commit_node", tool_input: {} }), ["memory"]);
});

test("prompts name the kind of work", () => {
  assert.deepEqual(conditionsFor({ prompt: "UI개선좀" }), ["ui"]);
  assert.deepEqual(conditionsFor({ prompt: "CBO 프로그램 ABAP으로 짜줘" }), ["sap"]);
  assert.deepEqual(conditionsFor({ prompt: "매일 데이터 수집해서 배치로 돌려줘" }), ["automation"]);
  assert.deepEqual(conditionsFor({ prompt: "이 버그 고치고 커밋해" }), ["code", "commit"]);
  assert.deepEqual(conditionsFor({ prompt: "go" }), ["code", "plan"]);
  assert.deepEqual(conditionsFor({ prompt: "gch가 뭐였지?" }), []);
  assert.deepEqual(conditionsFor({ prompt: "build guide 어디 있어?" }), []);
});

test("entries can be picked out of compiled markdown", () => {
  const markdown = "## [MUST OBEY]\n- **[rule-a] A**: one\n  more\n- **[rule-b] B**: two\n\n## [AVOID]\n(none)";
  assert.equal(pickEntries(markdown, (id) => id !== "rule-a"), "## [MUST OBEY]\n- **[rule-b] B**: two\n");
  assert.equal(pickEntries(markdown, (id) => id === "rule-a"), "## [MUST OBEY]\n- **[rule-a] A**: one\n  more");
});

const STANDING_MARKDOWN = [
  "## [MUST OBEY]",
  "- **[rule-a] A**: " + "r".repeat(50),
  "## [CONTEXT]",
  "- **[decision-long] Long**: " + "x".repeat(200) + "\n  second line",
  "- **[decision-short] Short**: " + "y".repeat(20),
].join("\n");
const isRule = (id) => id.startsWith("rule-");

test("entries that fit are left as they are", () => {
  assert.deepEqual(fitEntries(STANDING_MARKDOWN, 1000, isRule), { text: STANDING_MARKDOWN, shortened: [] });
});

test("the longest entry is cut to its title first", () => {
  const { text, shortened } = fitEntries(STANDING_MARKDOWN, 250, isRule);
  assert.deepEqual(shortened, ["decision-long"]);
  assert.match(text, /^- \*\*\[decision-long\] Long\*\*$/m);
  assert.doesNotMatch(text, /second line/);
  assert.match(text, /y{20}/);
});

test("rules are never shortened, even when nothing else is left to cut", () => {
  const { text, shortened } = fitEntries(STANDING_MARKDOWN, 10, isRule);
  assert.deepEqual(shortened, ["decision-long", "decision-short"]);
  assert.match(text, /r{50}/);
});

test("a git worktree belongs to the project it was made from", () => {
  assert.equal(mainProjectOf("gitdir: D:/projects/yoondb/.git/worktrees/yoondb-feat\n"), "yoondb");
  assert.equal(mainProjectOf("gitdir: D:\\projects\\BlueBird\\.git\\worktrees\\audit"), "BlueBird");
  assert.equal(mainProjectOf("gitdir: ../.git/modules/lib"), null);
});

test("a request for less than all the rules is raised, the rest of it is kept", () => {
  const request = withAllRules({ project: "app", max_tokens: 1500, max_rules: 900 });
  assert.equal(request.project, "app");
  assert.ok(request.max_tokens >= 100000);
  assert.equal(request.max_rules, 900);
  assert.ok(request.max_antipatterns >= 500);
});

test("agy events are read as the same events as Claude Code", () => {
  const common = { conversationId: "c-1", cwd: "D:/projects/app", lastUserInput: "버그 고쳐줘" };
  assert.deepEqual(fromAgy({ ...common, hookEventName: "SessionStart" }), {
    hook_event_name: "SessionStart",
    session_id: "c-1",
    cwd: "D:/projects/app",
    prompt: "버그 고쳐줘",
  });
  assert.equal(fromAgy({ ...common, hookEventName: "PreInvocation", invocationNum: 0 }).hook_event_name, "UserPromptSubmit");
  assert.equal(fromAgy({ ...common, hookEventName: "PreInvocation" }).hook_event_name, "UserPromptSubmit");
});

test("agy asks before every model call, only the first of a turn is a prompt", () => {
  assert.equal(fromAgy({ hookEventName: "PreInvocation", invocationNum: 1 }), null);
});

test("without a working folder agy's workspace is used", () => {
  assert.equal(fromAgy({ hookEventName: "SessionStart", workspacePaths: ["D:/projects/app"] }).cwd, "D:/projects/app");
});

test("agy gets the text as one system message, or an empty object", () => {
  assert.deepEqual(agyReply("규칙"), { injectSteps: [{ systemMessage: { systemMessage: "규칙" } }] });
  assert.deepEqual(agyReply(""), {});
});
