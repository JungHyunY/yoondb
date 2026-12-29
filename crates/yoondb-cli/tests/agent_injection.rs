//! 에이전트에게 무엇을 넣을지 정하는 규칙. 입출력이 없다.

use serde_json::{json, Value};
use yoondb_cli::agent::injection::*;

fn node(id: &str, project: &str, title: &str) -> Node {
    Node { id: id.into(), node_type: "fact".into(), project: project.into(), title: title.into(), ..Node::default() }
}

fn hit(id: &str, project: &str, title: &str, lexical: f64) -> Hit {
    Hit { node: node(id, project, title), lexical_score: Some(lexical), semantic_score: None }
}

fn ids(prompt: &str, hits: &[Hit]) -> Vec<String> {
    ids_with(prompt, hits, |_| false)
}

fn ids_with(prompt: &str, hits: &[Hit], is_common: impl Fn(&str) -> bool) -> Vec<String> {
    related_entries(prompt, hits, is_common).iter().map(|h| h.node.id.clone()).collect()
}

fn claude(value: Value) -> HookInput {
    serde_json::from_value(value).unwrap()
}

#[test]
fn messages_that_no_person_typed_are_automated() {
    for text in [
        "<task-notification>\n<task-id>b1</task-id>",
        "<system-reminder>\n[SYSTEM NOTIFICATION - NOT USER INPUT]",
        "  <local-command-stdout>Set model</local-command-stdout>",
        "This session is being continued from a previous conversation that ran",
    ] {
        assert!(is_automated(text), "{text}");
    }
    assert!(!is_automated("<div>가 왜 안 보여?"));
    assert!(!is_automated("빌드 실패"));
}

#[test]
fn a_shared_entry_needs_a_prompt_word_in_its_title_id_or_tags() {
    let hits = [
        hit("fact-blue-bird-alias", "*", "용어: '블루 앱'는 BlueBird", 16.7),
        hit("decision-gch-merged", "*", "GCH 모드를 없애고 공통 규칙으로 통합", 6.2),
    ];
    assert_eq!(ids("gch가 뭐였지?", &hits), ["decision-gch-merged"]);
    assert!(ids("아니지 대상이 전국인데 내 llm을 붙이면 안되지", &hits).is_empty());
}

#[test]
fn korean_words_match_without_their_particles_and_latin_words_only_whole() {
    let mut sap = hit("fact-map-sap", "*", "회사 업무 시스템", 7.0);
    sap.node.tags = vec!["company".into()];
    let hits = [hit("fact-blue-bird-alias", "*", "용어: '블루 앱'는 BlueBird", 12.0), sap];
    assert_eq!(ids("블루버드은 어떻게 돼?", &hits), ["fact-blue-bird-alias"]);
    assert_eq!(ids("agent blue 고도화하자", &hits), ["fact-blue-bird-alias"]);
}

#[test]
fn a_shared_entry_also_matches_on_two_english_words_of_its_content() {
    let mut gch = hit("decision-gch-merged", "*", "GCH 모드를 없애고 통합", 8.0);
    gch.node.content = "'GCH'(GEMINI CODING HELPER) 모드는 폐지".into();
    let hits = [gch];
    assert_eq!(ids("is the Gemini coding helper mode still a thing", &hits), ["decision-gch-merged"]);
    assert!(ids("what is Gemini", &hits).is_empty());
}

#[test]
fn an_entry_of_a_project_needs_a_prompt_word_in_its_name_or_a_high_score() {
    let hits = [
        hit("decision-app-camera", "app", "카메라 장면", 13.5),
        hit("decision-app-score", "app", "순위표", 12.5),
        hit("decision-app-replay", "app", "리플레이 저장", 6.5),
        hit("decision-app-replay-sound", "app", "리플레이 효과음", 5.9),
    ];
    assert_eq!(ids("리플레이 재생은?", &hits), ["decision-app-camera", "decision-app-replay"]);
}

#[test]
fn a_latin_word_of_the_name_matches_its_korean_spelling() {
    let hits = [hit("decision-app-publish", "app", "Tistory skin and posts", 8.0)];
    assert_eq!(ids("티스토리는 어떻게 올려?", &hits), ["decision-app-publish"]);
    assert!(ids("스킨 말고 다른 것", &hits).is_empty());
}

#[test]
fn the_name_of_the_project_does_not_name_one_of_its_entries() {
    let hits = [hit("decision-blue-bird-login", "BlueBird", "BlueBird 로그인 방식", 8.0)];
    for prompt in ["블루버드가 해결할 수 있어?", "BlueBird가 해결할 수 있어?", "blue bird 고쳐"] {
        assert!(ids(prompt, &hits).is_empty(), "{prompt}");
    }
    assert_eq!(ids("블루버드 로그인 고쳐", &hits), ["decision-blue-bird-login"]);
}

#[test]
fn a_word_that_many_entries_use_does_not_name_an_entry() {
    let nodes: Vec<Node> = ["에이전트 메모리", "에이전트가 쓰는 규칙", "맥북 모델", "포트"]
        .iter()
        .enumerate()
        .map(|(i, title)| node(&format!("fact-{i}"), "*", title))
        .collect();
    let common = |word: &str| is_common_word(word, &nodes, 0.3);
    let hits = [hit("fact-memory", "*", "공용 에이전트 메모리", 14.0), hit("fact-mac", "*", "맥북 에이전트", 14.0)];
    assert!(ids_with("에이전트가 왜 그래?", &hits, common).is_empty());
    assert_eq!(ids_with("맥북에 에이전트 깔아줘", &hits, common), ["fact-mac"]);

    let own = [hit("decision-app-agent", "app", "에이전트 역할", 9.0)];
    assert!(ids_with("에이전트가 왜 그래?", &own, common).is_empty());
}

#[test]
fn a_meaning_score_decides_alone() {
    let mut near = hit("fact-a", "*", "무관한 제목", 0.0);
    near.semantic_score = Some(0.6);
    let mut far = hit("fact-b", "*", "질문 단어", 9.0);
    far.semantic_score = Some(0.4);
    assert_eq!(ids("질문 단어", &[near, far]), ["fact-a"]);
}

#[test]
fn tool_calls_name_the_kind_of_work() {
    let read = |path: &str| conditions_for(&claude(json!({ "tool_name": "Read", "tool_input": { "file_path": path } })));
    assert_eq!(read("D:/projects/x/src/main.rs"), ["code"]);
    assert_eq!(read("D:\\projects\\x\\App.tsx"), ["code", "ui"]);
    assert!(read("D:/projects/x/README.md").is_empty());
    let bash = |c: &str| conditions_for(&claude(json!({ "tool_name": "Bash", "tool_input": { "command": c } })));
    assert_eq!(bash("sed -n 1,20p src/a.py"), ["code"]);
    assert_eq!(bash("git add -A && git commit -m x"), ["commit"]);
    assert!(bash("git log --oneline").is_empty());
    let write = claude(json!({ "tool_name": "mcp__yoondb-memory__ydb_commit_node", "tool_input": { "node": {} } }));
    assert_eq!(conditions_for(&write), ["memory"]);
}

#[test]
fn prompts_name_the_kind_of_work() {
    for (prompt, expected) in [
        ("UI개선좀", vec!["ui"]),
        ("CBO 프로그램 ABAP으로 짜줘", vec!["sap"]),
        ("매일 데이터 수집해서 배치로 돌려줘", vec!["automation"]),
        ("이 버그 고치고 커밋해", vec!["code", "commit"]),
        ("commit해줘", vec!["commit"]),
        (" go\n", vec!["code", "plan"]),
        ("gch가 뭐였지?", vec![]),
        ("build guide 어디 있어?", vec![]),
    ] {
        assert_eq!(conditions_for(&claude(json!({ "prompt": prompt }))), expected, "{prompt}");
    }
}

#[test]
fn entries_can_be_picked_out_of_compiled_markdown() {
    let markdown = "## [MUST OBEY]\n- **[rule-a] A**: one\n  more\n- **[rule-b] B**: two\n\n## [AVOID]\n(none)";
    assert_eq!(pick_entries(markdown, |id| id != "rule-a"), "## [MUST OBEY]\n- **[rule-b] B**: two\n");
    assert_eq!(pick_entries(markdown, |id| id == "rule-a"), "## [MUST OBEY]\n- **[rule-a] A**: one\n  more");
}

fn standing() -> String {
    [
        "## [MUST OBEY]".to_string(),
        format!("- **[rule-a] A**: {}", "규".repeat(50)),
        "## [CONTEXT]".to_string(),
        format!("- **[decision-long] Long**: {}\n  second line", "x".repeat(200)),
        format!("- **[decision-short] Short**: {}", "y".repeat(20)),
    ]
    .join("\n")
}

#[test]
fn entries_that_fit_are_left_as_they_are() {
    let fitted = fit_entries(&standing(), 1000, is_rule);
    assert_eq!((fitted.text, fitted.shortened), (standing(), vec![]));
}

#[test]
fn the_longest_entry_is_cut_to_its_title_first() {
    let fitted = fit_entries(&standing(), 250, is_rule);
    assert_eq!(fitted.shortened, ["decision-long"]);
    assert!(fitted.text.lines().any(|l| l == "- **[decision-long] Long**"));
    assert!(!fitted.text.contains("second line"));
    assert!(fitted.text.contains(&"y".repeat(20)));
}

#[test]
fn rules_are_never_shortened() {
    let fitted = fit_entries(&standing(), 10, is_rule);
    assert_eq!(fitted.shortened, ["decision-long", "decision-short"]);
    assert!(fitted.text.contains(&"규".repeat(50)));
}

#[test]
fn a_git_worktree_belongs_to_the_project_it_was_made_from() {
    let of = |text| main_project_of(text);
    assert_eq!(of("gitdir: D:/projects/yoondb/.git/worktrees/yoondb-feat\n").as_deref(), Some("yoondb"));
    assert_eq!(of("gitdir: D:\\projects\\BlueBird\\.git\\worktrees\\audit").as_deref(), Some("BlueBird"));
    assert_eq!(of("gitdir: ../.git/modules/lib"), None);
}

#[test]
fn a_request_for_less_than_all_the_rules_is_raised() {
    let request = with_all_rules(json!({ "project": "app", "max_tokens": 1500, "max_rules": 900 }));
    assert_eq!(request["project"], "app");
    assert_eq!(request["max_tokens"], 100000);
    assert_eq!(request["max_rules"], 900);
    assert_eq!(request["max_antipatterns"], 500);
}

#[test]
fn agy_events_are_read_as_the_same_events_as_claude_code() {
    let agy = |extra: Value| {
        let mut input = json!({ "conversationId": "c-1", "cwd": "D:/projects/app", "lastUserInput": "버그 고쳐줘" });
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        from_agy(&input)
    };
    let start = agy(json!({ "hookEventName": "SessionStart" })).unwrap();
    assert_eq!((start.hook_event_name.as_str(), start.session_id.as_str()), ("SessionStart", "c-1"));
    assert_eq!((start.cwd.as_deref(), start.prompt.as_str()), (Some("D:/projects/app"), "버그 고쳐줘"));
    for first in [json!({ "hookEventName": "PreInvocation", "invocationNum": 0 }), json!({ "hookEventName": "PreInvocation" })] {
        assert_eq!(agy(first).unwrap().hook_event_name, "UserPromptSubmit");
    }
    assert!(agy(json!({ "hookEventName": "PreInvocation", "invocationNum": 1 })).is_none());
    let no_cwd = from_agy(&json!({ "hookEventName": "SessionStart", "workspacePaths": ["D:/projects/app"] })).unwrap();
    assert_eq!(no_cwd.cwd.as_deref(), Some("D:/projects/app"));
}

#[test]
fn agy_gets_one_system_message_or_an_empty_object() {
    assert_eq!(agy_reply("규칙"), json!({ "injectSteps": [{ "systemMessage": { "systemMessage": "규칙" } }] }));
    assert_eq!(agy_reply(""), json!({}));
}

#[test]
fn the_project_is_the_first_folder_below_the_connected_one() {
    let root = std::env::temp_dir().join(format!("yoondb_project_{}", std::process::id()));
    let worktree = root.join("app-fix");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::create_dir_all(root.join("app/.git")).unwrap();
    let of = |path: std::path::PathBuf| project_of(&root, &path);
    assert_eq!(of(root.clone()).as_deref(), Some("*"));
    assert_eq!(of(root.join("app/src/deep")).as_deref(), Some("app"));
    assert_eq!(of(worktree.join("src")).as_deref(), Some("app-fix"));
    std::fs::write(worktree.join(".git"), format!("gitdir: {}/app/.git/worktrees/app-fix\n", root.display())).unwrap();
    assert_eq!(of(worktree.join("src")).as_deref(), Some("app"));
    assert_eq!(of(root.parent().unwrap().to_path_buf()), None);
    assert_eq!(of(std::path::PathBuf::from(format!("{}-other/app", root.display()))), None);
    if cfg!(windows) {
        let other_spelling = root.display().to_string().to_uppercase().replace('\\', "/") + "/app";
        assert_eq!(of(other_spelling.into()).as_deref(), Some("app"));
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_common_word_is_counted_by_whole_words() {
    let nodes = [node("fact-a", "app", "모델 정하기"), node("fact-b", "app", "새모델"), node("fact-c", "app", "remodel MODEL")];
    let share = |word: &str, share: f64| is_common_word(word, &nodes, share);
    assert!(share("모델", 0.3) && !share("모델", 0.34), "in one of the three");
    assert!(share("model", 0.3) && !share("model", 0.34), "whole Latin words, in any case");
    assert!(share("fact", 0.99));
}
