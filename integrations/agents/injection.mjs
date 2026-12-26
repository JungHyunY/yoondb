// 에이전트의 컨텍스트에 무엇을 넣을지 정한다. 입출력이 없어 단독으로 시험할 수 있다.

const GLOBAL_PROJECT = "*";
const MIN_SEMANTIC = 0.5;
const MIN_LEXICAL = 6.0;
const MAX_RELATED = 5;
const COMMON_SHARE = 0.15;

const AUTOMATED =
  /^(<(task-notification|system-reminder|local-command-\w+|command-\w+)>|\[SYSTEM NOTIFICATION|\[Request interrupted|This session is being continued)/;

/** 사람이 쓰지 않은 입력(백그라운드 작업 알림 등)인가. */
export const isAutomated = (prompt) => AUTOMATED.test(prompt.trimStart());

const wordsOf = (text) => text.toLowerCase().match(/[a-z0-9]{2,}|[가-힣]{2,}/g) || [];

/** 한글은 조사가 붙으므로 앞 두 글자가 같으면 같은 단어로 본다. */
const stemsOf = (text) => new Set(wordsOf(text).map((word) => (/[가-힣]/.test(word) ? word.slice(0, 2) : word)));

const nameOf = (node) => [node.title, node.id, ...(node.tags || [])].join(" ");

/** 전체 항목 중 share보다 많은 곳에 나오는 단어. "에이전트"처럼 흔한 말은 어느 항목도 가리키지 않는다. */
export function commonWords(nodes, share = COMMON_SHARE) {
  const counts = new Map();
  for (const node of nodes) {
    for (const stem of stemsOf(`${nameOf(node)} ${node.content}`)) counts.set(stem, (counts.get(stem) || 0) + 1);
  }
  return new Set([...counts].filter(([, count]) => count > nodes.length * share).map(([stem]) => stem));
}

/** 질문이 항목을 가리키는가. 제목, id, 태그의 흔하지 않은 단어 하나 또는 본문의 영어 단어 둘이 질문에 있으면 그렇다고 본다. */
function namesEntry(prompt, node, common) {
  const names = stemsOf(nameOf(node));
  if ([...stemsOf(prompt)].some((stem) => names.has(stem) && !common.has(stem))) return true;
  const promptWords = wordsOf(prompt);
  const content = new Set(wordsOf(node.content));
  return new Set(promptWords.filter((word) => /^[a-z]{4,}$/.test(word) && content.has(word))).size >= 2;
}

/**
 * 질문과 관련된 항목만 남긴다. 단어 점수는 질문이 길수록 커져서 그것만으로는 거를 수 없다.
 * 공용 항목은 모든 프로젝트의 모든 질문과 비교되므로, 질문이 그 항목의 이름을 언급할 때만 넣는다.
 */
export function relatedEntries(prompt, hits, common = new Set()) {
  return hits
    .filter(({ node, lexical_score, semantic_score }) => {
      if (semantic_score != null) return semantic_score >= MIN_SEMANTIC;
      if ((lexical_score || 0) < MIN_LEXICAL) return false;
      return node.project !== GLOBAL_PROJECT || namesEntry(prompt, node, common);
    })
    .slice(0, MAX_RELATED);
}

/** 조건부 규칙의 태그. `when:ui`가 붙은 규칙은 UI 작업을 시작할 때 들어간다. 태그가 없으면 항상 들어간다. */
export const CONDITION_TAG = "when:";

const UI_FILE = /\.(tsx|jsx|vue|svelte|css|scss|html|xaml)\b/i;
const CODE_FILE = /\.(rs|[cm]?[jt]sx?|vue|svelte|py|java|kts?|cs|go|rb|php|swift|dart|abap|luau?|sql|c|cc|cpp|h|hpp)\b/i;

const CONDITIONS = [
  { name: "code", tool: CODE_FILE, prompt: /구현|코드|코딩|버그|리팩|고치|고쳐|개발|테스트|\b(implement|refactor|fix|bug|tdd)\b|^go$/i },
  { name: "ui", tool: UI_FILE, prompt: /화면|디자인|레이아웃|버튼|테마|(^|[^a-z])(ui|ux|css)([^a-z]|$)/i },
  { name: "commit", tool: /\bgit\b[^|;&\n]*\bcommit\b/, prompt: /커밋|\bcommit\b/i },
  { name: "sap", tool: /\.abap\b/i, prompt: /(^|[^a-z])(sap|abap|s\/4|s4hana|btp|cbo|bapi|rfc)([^a-z]|$)|클린코어/i },
  { name: "automation", tool: /\bn8n\b/i, prompt: /자동화|파이프라인|배치|수집|크롤링|\bn8n\b/i },
  { name: "plan", tool: /\bplan\.md\b/i, prompt: /^go$|\bplan\.md\b/i },
  { name: "memory", tool: /ydb_commit|ydb\.mjs remember/, prompt: /윤디비에|윤db에|기억해|메모리에/i },
];

export const CONDITION_NAMES = CONDITIONS.map((c) => c.name);

/** 훅 입력(질문 또는 도구 호출)이 어떤 작업인지 알려 준다. */
export function conditionsFor({ prompt, tool_name, tool_input }) {
  if (tool_name) {
    const { file_path = "", command = "" } = tool_input || {};
    const target = [tool_name, file_path, command].join("\n");
    return CONDITIONS.filter((c) => c.tool.test(target)).map((c) => c.name);
  }
  return CONDITIONS.filter((c) => c.prompt.test((prompt || "").trim())).map((c) => c.name);
}

/** 컴파일된 마크다운에서 조건에 맞는 항목과 그 제목만 남긴다. 불릿 뒤의 이어지는 줄은 그 항목에 속한다. */
export function pickEntries(markdown, keep) {
  const out = [];
  let heading = null;
  let keeping = false;
  for (const line of markdown.split("\n")) {
    const entry = line.match(/^- \*\*\[([^\]]+)\]/);
    if (/^#/.test(line)) {
      heading = line;
      keeping = false;
    } else if (entry) {
      keeping = keep(entry[1]);
      if (keeping && heading) {
        out.push(heading);
        heading = null;
      }
    }
    if (keeping) out.push(line);
  }
  return out.join("\n");
}

/** 항목 한 개의 줄 묶음. 제목(#) 줄은 id가 없는 묶음이 된다. */
function blocksOf(markdown) {
  const blocks = [];
  for (const line of markdown.split("\n")) {
    const entry = line.match(/^(- \*\*\[([^\]]+)\].*?\*\*)/);
    if (entry) blocks.push({ id: entry[2], title: entry[1], text: line });
    else if (/^#/.test(line) || !blocks.length) blocks.push({ text: line });
    else blocks.at(-1).text += `\n${line}`;
  }
  return blocks;
}

/** 글이 limit자를 넘으면 긴 항목부터 제목만 남긴다. isRule인 항목은 줄이지 않는다. */
export function fitEntries(markdown, limit, isRule) {
  const blocks = blocksOf(markdown);
  const longestFirst = blocks.filter((b) => b.id && !isRule(b.id)).sort((a, b) => b.text.length - a.text.length);
  let length = markdown.length;
  const shortened = [];
  for (const block of longestFirst) {
    if (length <= limit) break;
    length -= block.text.length - block.title.length;
    block.text = block.title;
    shortened.push(block.id);
  }
  return { text: blocks.map((b) => b.text).join("\n"), shortened };
}

/** git 워크트리의 `.git` 파일 내용에서 원래 프로젝트의 폴더 이름을 찾는다. 워크트리가 아니면 null. */
export function mainProjectOf(gitFile) {
  return gitFile.match(/^gitdir:.*?([^\\/]+)[\\/]\.git[\\/]worktrees[\\/]/)?.[1] ?? null;
}

/**
 * 규칙이 모두 들어가는 컴파일 한도. 서버의 기본 한도(2,000토큰)에서는 규칙 대부분이 표시 없이 빠진다.
 * 에이전트가 더 작은 값을 넘겨도 규칙이 빠지지 않도록 하한으로 쓴다.
 */
const ALL_RULES = { max_tokens: 100000, max_rules: 500, max_antipatterns: 500 };

export function withAllRules(request) {
  const raised = Object.entries(ALL_RULES).map(([name, least]) => [name, Math.max(Number(request[name]) || 0, least)]);
  return { ...request, ...Object.fromEntries(raised) };
}

/**
 * agy의 훅 입력을 Claude Code의 훅 입력으로 바꾼다. 처리할 일이 없으면 null.
 * agy의 PreInvocation은 모델을 부를 때마다 실행되므로, 차례의 첫 호출만 사용자의 질문으로 본다.
 */
export function fromAgy({ hookEventName, invocationNum = 0, conversationId, cwd, workspacePaths, lastUserInput }) {
  if (hookEventName === "PreInvocation" && invocationNum > 0) return null;
  return {
    hook_event_name: hookEventName === "PreInvocation" ? "UserPromptSubmit" : hookEventName,
    session_id: conversationId,
    cwd: cwd || workspacePaths?.[0],
    prompt: lastUserInput,
  };
}

/** agy는 모르는 필드가 있으면 출력 전체를 버린다. */
export const agyReply = (text) => (text ? { injectSteps: [{ systemMessage: { systemMessage: text } }] } : {});
