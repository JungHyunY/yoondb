//! 질문이 어느 프로젝트를 부르는지 알아내는 규칙. 입출력이 없다.

use yoondb_cli::agent::injection::Node;
use yoondb_cli::agent::names::*;

fn node(id: &str, project: &str, title: &str) -> Node {
    Node { id: id.into(), node_type: "fact".into(), project: project.into(), title: title.into(), ..Node::default() }
}

fn memory() -> Vec<Node> {
    vec![
        node("fact-synclink-overview", "synclink", "SyncLink: 다른 PC의 화면을 제어"),
        node("fact-bluebird-overview", "BlueBird", "BlueBird: 화면을 웹으로 만드는 도구"),
        node("fact-yoondb-overview", "yoondb", "YoonDB: 에이전트가 함께 쓰는 기억"),
        node("fact-roblox-tower-overview", "roblox-tower", "Tower Rush: 로블록스 게임"),
        node("fact-shop-ledger-app-overview", "shop-ledger-app", "Shop Ledger: 영수증 회계장부 앱"),
        node("fact-home-ledger-app-overview", "home-ledger-app", "Home Ledger: 가정용 가계부"),
        node("decision-home-ledger-app-screen", "home-ledger-app", "화면을 새 디자인으로 바꾼다"),
        node("rule-screen", "*", "화면을 고칠 때의 규칙"),
    ]
}

fn named(prompt: &str, current: &str) -> Vec<String> {
    let found = named_projects(prompt, &memory(), current);
    assert!(found.by_topic.is_empty(), "{:?}", found.by_topic);
    found.by_name
}

fn topics(prompt: &str, current: &str) -> Vec<String> {
    let found = named_projects(prompt, &memory(), current);
    assert!(found.by_name.is_empty(), "{:?}", found.by_name);
    found.by_topic
}

#[test]
fn a_folder_name_in_the_prompt_names_the_project() {
    assert_eq!(named("yoondb라는 게 있다 뭔지 파악해", "*"), ["yoondb"]);
    assert_eq!(named("SyncLink 업데이트 확인", "yoondb"), ["synclink"]);
    assert_eq!(named("shop-ledger-app 배포해", "*"), ["shop-ledger-app"]);
}

#[test]
fn a_latin_name_is_recognized_when_it_is_written_as_it_sounds_in_korean() {
    assert_eq!(named("싱크링크한번 열어 줘", "*"), ["synclink"]);
    assert_eq!(named("블루버드는 어디까지 했지", "*"), ["BlueBird"]);
    assert_eq!(named("윤디비에 저장해", "synclink"), ["yoondb"]);
    assert_eq!(named("윤db에 저장해", "*"), ["yoondb"]);
    assert_eq!(named("로블록스 게임 고쳐줘", "*"), ["roblox-tower"]);
}

#[test]
fn a_korean_word_of_the_overview_title_is_a_topic() {
    assert_eq!(topics("회계장부 웹에서 pdf도 받아줘", "BlueBird"), ["shop-ledger-app"]);
    assert_eq!(topics("회계장부랑 가계부 봐줘", "yoondb"), ["home-ledger-app", "shop-ledger-app"]);
}

#[test]
fn the_current_project_and_ordinary_words_name_nothing() {
    assert!(named("영수증을 넣으면 회계장부가 느려", "shop-ledger-app").is_empty());
    assert!(named("화면을 고쳐줘 데이터가 안 보여", "*").is_empty());
    assert!(named("ok", "*").is_empty());
}

#[test]
fn a_part_of_a_folder_name_needs_a_longer_match() {
    let nodes = [node("decision-plan", "roblox-hidden-dungeon", "던전 계획")];
    assert_eq!(named_projects("단기간에 끝내자", &nodes, "*"), Named::default());
    assert_eq!(named_projects("로블록스 던전 고쳐줘", &nodes, "*").by_name, ["roblox-hidden-dungeon"]);
}

#[test]
fn words_that_share_only_their_consonants_with_a_name_are_other_words() {
    let nodes = [node("a", "Moodagrok", "a"), node("b", "agent-harness", "b"), node("c", "yonikon-one", "c")];
    for prompt in ["일을 맡기려고 해", "공통사항으로 적용해", "유니콘얼굴이 좋아"] {
        assert_eq!(named_projects(prompt, &nodes, "*"), Named::default(), "{prompt}");
    }
    assert_eq!(named_projects("무다그록 고쳐줘", &nodes, "*").by_name, ["Moodagrok"]);
}

#[test]
fn a_word_that_entries_of_many_projects_use_is_not_a_topic() {
    let mut nodes = memory();
    for project in ["a", "b", "c"] {
        nodes.push(Node { content: "회계장부 예시".into(), ..node("fact-x", project, "x") });
    }
    assert_eq!(named_projects("회계장부 봐줘", &nodes, "*"), Named::default());
}

#[test]
fn an_alias_tag_names_the_project() {
    let mut nodes = memory();
    nodes[1].tags = vec!["alias:파란 새".into()];
    assert_eq!(named_projects("파란 새 고쳐줘", &nodes, "*").by_name, ["BlueBird"]);
}

#[test]
fn a_word_that_fits_many_projects_names_none() {
    let nodes: Vec<Node> = ["hub", "one", "orbit", "rag"]
        .map(|name| node(&format!("fact-yonikon-{name}-overview"), &format!("yonikon-{name}"), &format!("Yonikon {name}")))
        .into();
    assert_eq!(named_projects("요니콘 제품 소개해줘", &nodes, "*"), Named::default());
}
