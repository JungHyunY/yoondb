//! 다른 프로그램의 설정 파일에서 윤디비 부분만 넣고 뺀다.

use serde_json::{json, Value};
use yoondb_cli::agent::settings::*;

const PROGRAM: &str = r"C:\Users\a b\.yoondb\bin\yoondb.exe";

fn doc(text: &str) -> Json {
    Json::parse(text).unwrap()
}

fn value(json: &Json) -> Value {
    serde_json::from_str(&json.to_text("  ")).unwrap()
}

#[test]
fn a_file_keeps_its_key_order_and_values() {
    let text = "{\n  \"z\": 1,\n  \"a\": {\n    \"y\": [\n      true,\n      null,\n      1.5\n    ],\n    \"b\": {}\n  },\n  \"한글\": \"값\"\n}";
    assert_eq!(doc(text).to_text("  "), text);
    let tabs = text.replace("  ", "\t");
    assert_eq!(doc(&tabs).to_text(indent_of(&tabs)), tabs);
}

#[test]
fn a_file_that_is_not_plain_json_is_refused() {
    for text in ["{ // comment\n}", "{", "[]", "3"] {
        assert!(Json::parse(text).is_err(), "{text}");
    }
    assert_eq!(value(&doc(" \n")), json!({}));
}

#[test]
fn claude_hooks_are_added_next_to_the_users_own() {
    let before = r#"{"model":"opus","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"mine.sh"}]}]}}"#;
    let mut settings = doc(before);
    add_claude_hooks(&mut settings, PROGRAM).unwrap();
    let after = value(&settings);
    assert_eq!(after["model"], "opus");
    assert_eq!(after["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "mine.sh");
    for event in ["SessionStart", "UserPromptSubmit", "PreToolUse"] {
        let ours = after["hooks"][event].as_array().unwrap().last().unwrap()["hooks"][0].clone();
        assert_eq!((&ours["command"], &ours["args"]), (&json!(PROGRAM), &json!(["hook", "claude"])), "{event}");
    }

    let once = settings.clone();
    add_claude_hooks(&mut settings, PROGRAM).unwrap();
    assert_eq!(settings, once, "connecting again changes nothing");

    remove_claude_hooks(&mut settings);
    assert_eq!(settings, doc(before), "disconnecting restores the file");
}

#[test]
fn a_moved_program_replaces_the_old_hooks() {
    let mut settings = doc("{}");
    add_claude_hooks(&mut settings, "/old/.yoondb/bin/yoondb").unwrap();
    add_claude_hooks(&mut settings, PROGRAM).unwrap();
    let text = settings.to_text("  ");
    assert!(!text.contains("/old/"));
    assert_eq!(value(&settings)["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
}

#[test]
fn removing_keeps_what_was_empty_before() {
    let before = doc(r#"{"hooks":{"Stop":[],"SessionStart":[{"hooks":[]}]}}"#);
    let mut settings = before.clone();
    remove_claude_hooks(&mut settings);
    assert_eq!(settings, before);
}

#[test]
fn another_command_that_is_not_ours_stays() {
    let before = doc(r#"{"hooks":{"Stop":[{"hooks":[{"command":"yoondb","args":["audit"]},{"command":"/x/yoondb-lint","args":["hook"]}]}]}}"#);
    let mut settings = before.clone();
    remove_claude_hooks(&mut settings);
    assert_eq!(settings, before);
}

#[test]
fn settings_of_an_unexpected_shape_are_refused() {
    for text in [r#"{"hooks":[]}"#, r#"{"hooks":{"SessionStart":{}}}"#] {
        assert!(add_claude_hooks(&mut doc(text), PROGRAM).is_err(), "{text}");
    }
    assert!(set_server(&mut doc(r#"{"mcpServers":[]}"#), PROGRAM).is_err());
}

#[test]
fn agy_hooks_are_one_named_group_with_a_quoted_program() {
    let before = doc(r#"{"lint":{"PostToolUse":[]}}"#);
    let mut hooks = before.clone();
    set_agy_hooks(&mut hooks, PROGRAM);
    let ours = &value(&hooks)["yoondb-memory"];
    for event in ["SessionStart", "PreInvocation"] {
        assert_eq!(ours[event][0]["command"], format!("\"{PROGRAM}\" hook agy"));
    }
    set_agy_hooks(&mut hooks, "/usr/local/bin/yoondb");
    assert_eq!(value(&hooks)["yoondb-memory"]["SessionStart"][0]["command"], "/usr/local/bin/yoondb hook agy");
    remove_agy_hooks(&mut hooks);
    assert_eq!(hooks, before);
}

#[test]
fn the_server_entry_leaves_other_servers_alone() {
    let before = doc(r#"{"mcpServers":{"github":{"command":"x","env":{"TOKEN":"t"}}}}"#);
    let mut config = before.clone();
    set_server(&mut config, PROGRAM).unwrap();
    assert_eq!(value(&config)["mcpServers"]["yoondb-memory"], json!({ "type": "stdio", "command": PROGRAM, "args": ["bridge"] }));
    assert!(has_server(&config, PROGRAM));
    assert!(!has_server(&config, "/other/yoondb"));
    remove_server(&mut config);
    assert_eq!(config, before);

    let mut empty = doc("{}");
    set_server(&mut empty, PROGRAM).unwrap();
    remove_server(&mut empty);
    assert_eq!(empty, doc("{}"));
}
