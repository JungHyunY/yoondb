//! `yoondb connect`와 `disconnect`를 임시 사용자 폴더에서 실제 프로그램으로 실행한다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

const YOONDB: &str = env!("CARGO_BIN_EXE_yoondb");
const SETTINGS: &str = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"mine.sh\"\n          }\n        ]\n      }\n    ]\n  }\n}\n";
const SERVERS: &str = "{\r\n\t\"mcpServers\": {\r\n\t\t\"github\": {\r\n\t\t\t\"command\": \"x\",\r\n\t\t\t\"env\": {\r\n\t\t\t\t\"TOKEN\": \"private-token\"\r\n\t\t\t}\r\n\t\t}\r\n\t}\r\n}";

struct Computer {
    dir: PathBuf,
    port: u16,
    server: Option<Child>,
}

impl Computer {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("yoondb connect {name} {}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for folder in ["home/.claude", "home/.gemini/config", "work/app", "elsewhere", "bin"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let computer = Self { dir, port, server: None };
        fs::write(computer.settings(), SETTINGS).unwrap();
        fs::write(computer.servers(), SERVERS).unwrap();
        computer.install("claude");
        computer.install("agy");
        computer
    }

    /// 받은 인자를 기록하기만 하는 프로그램.
    fn install(&self, name: &str) {
        let log = self.dir.join(format!("{name}.log"));
        let bin = self.dir.join("bin").join(name);
        if cfg!(windows) {
            fs::write(bin.with_extension("cmd"), format!("@echo %*>>\"{}\"\r\n", log.display())).unwrap();
        } else {
            fs::write(&bin, format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display())).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join("home/.claude/settings.json")
    }

    fn servers(&self) -> PathBuf {
        self.dir.join("home/.gemini/config/mcp_config.json")
    }

    fn agy_hooks(&self) -> PathBuf {
        self.dir.join("home/.gemini/config/hooks.json")
    }

    fn db(&self) -> PathBuf {
        self.dir.join("memory.ydb")
    }

    fn command(&self, folder: &str, args: &[&str]) -> Command {
        let mut command = Command::new(YOONDB);
        let home = self.dir.join("home");
        command
            .args(args)
            .current_dir(self.dir.join(folder))
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PATH", self.dir.join("bin"))
            .env("TMP", &self.dir)
            .env("TEMP", &self.dir)
            .env("TMPDIR", &self.dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        command
    }

    fn run(&self, folder: &str, args: &[&str]) -> Output {
        self.command(folder, args).output().unwrap()
    }

    fn connect(&self, folder: &str, extra: &[&str]) -> Output {
        let (db, port) = (self.db().display().to_string(), self.port.to_string());
        let mut args = vec!["connect", "--db", &db, "--port", &port];
        args.extend(extra);
        self.run(folder, &args)
    }

    /// `connect`가 띄우면 시험이 끝낼 수 없으므로 먼저 띄워 둔다.
    fn start_server(&mut self) {
        let child = self
            .command("work", &["serve", "--db", &self.db().display().to_string(), "--port", &self.port.to_string(), "--require-approval"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.server = Some(child);
        for _ in 0..100 {
            if ureq::get(&format!("http://127.0.0.1:{}/health", self.port)).call().is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the server did not start");
    }

    fn hook(&self, agent: &str, input: Value) -> String {
        use std::io::Write;
        let mut child = self
            .command("work", &["hook", agent])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap()
    }

    /// 사용자가 항목을 바로 저장한다.
    fn commit(&self, nodes: Vec<Value>) {
        ureq::post(&format!("http://127.0.0.1:{}/v1/commit", self.port))
            .send_json(json!({ "actor_id": "tester", "actor_type": "user", "upsert_nodes": nodes }))
            .unwrap();
    }

    /// 에이전트가 새 항목 하나를 쓰고, 그 제안에 남은 세션 ID를 돌려준다.
    fn session_of_write(&self, bridge: &mut Child, id: &str, claimed: Option<&str>) -> Value {
        use std::io::{BufRead, BufReader, Write};
        let mut arguments = json!({ "actor_id": "tester", "node": { "id": id, "node_type": "fact", "project": "app", "title": "t", "content": "c" } });
        if let Some(claimed) = claimed {
            arguments["session_id"] = json!(claimed);
        }
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "ydb_commit_node", "arguments": arguments } });
        writeln!(bridge.stdin.as_mut().unwrap(), "{call}").unwrap();
        let mut answer = String::new();
        BufReader::new(bridge.stdout.as_mut().unwrap()).read_line(&mut answer).unwrap();
        let proposals: Value = ureq::get(&format!("http://127.0.0.1:{}/v1/proposals", self.port)).call().unwrap().into_json().unwrap();
        let written = proposals.as_array().unwrap().iter().find(|p| p["target_id"] == id);
        written.unwrap_or_else(|| panic!("not written: {answer}"))["metadata"]["session_id"].clone()
    }

    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                match entry.path() {
                    path if path.is_dir() => walk(&path, out),
                    path => out.push((path.clone(), fs::read(&path).unwrap())),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.dir.join("home"), &mut out);
        out.sort();
        out
    }

    fn backups(&self) -> usize {
        self.files().iter().filter(|(path, _)| path.to_string_lossy().ends_with(".bak")).count()
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        if let Some(server) = &mut self.server {
            let _ = server.kill();
            let _ = server.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn connect_and_disconnect_touch_only_our_part() {
    let mut pc = Computer::new("cycle");
    pc.start_server();

    let before = pc.files();
    let preview = pc.connect("work", &["--dry-run"]);
    assert!(preview.status.success(), "{}", text(&preview));
    assert_eq!(pc.files(), before, "a preview writes nothing");
    assert!(text(&preview).contains("settings.json"));
    assert!(!text(&preview).contains("private-token"));

    let done = pc.connect("work", &[]);
    assert!(done.status.success(), "{}", text(&done));
    let settings = read(&pc.settings());
    assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["command"], "mine.sh");
    let program = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"].as_str().unwrap().to_string();
    assert_eq!(fs::read(&program).unwrap(), fs::read(YOONDB).unwrap(), "the hook runs a copy that stays");
    assert_eq!(read(&pc.servers())["mcpServers"]["github"]["env"]["TOKEN"], "private-token");
    assert_eq!(read(&pc.servers())["mcpServers"]["yoondb-memory"]["command"], json!(program));
    assert!(read(&pc.agy_hooks())["yoondb-memory"]["PreInvocation"].is_array());
    let asked = fs::read_to_string(pc.dir.join("claude.log")).unwrap();
    assert!(asked.contains("mcp add") && asked.contains("yoondb-memory") && asked.contains("bridge"), "{asked}");
    assert_eq!(pc.backups(), 2);

    // 진짜 claude가 남겼을 기록. 다시 연결해도 바뀔 것이 없다.
    let registered = json!({ "mcpServers": { "yoondb-memory": { "type": "stdio", "command": program, "args": ["bridge"], "env": {} } } });
    fs::write(pc.dir.join("home/.claude.json"), registered.to_string()).unwrap();
    let connected = pc.files();
    let again = pc.run("work", &["connect"]);
    assert!(again.status.success(), "{}", text(&again));
    assert_eq!(pc.files(), connected);

    // 새 버전으로 다시 연결하면 훅이 쓰는 사본도 바뀐다.
    fs::write(&program, "an older version").unwrap();
    let slash = format!("{}{}", pc.dir.join("work").display(), std::path::MAIN_SEPARATOR);
    assert!(pc.run("elsewhere", &["connect", "--root", &slash]).status.success());
    assert!(pc.run("work", &["connect"]).status.success(), "the same folder, written without the slash");
    assert_eq!(fs::read(&program).unwrap(), fs::read(YOONDB).unwrap());
    assert_eq!(fs::read_dir(Path::new(&program).parent().unwrap()).unwrap().count(), 1);

    let other = pc.run("elsewhere", &["connect"]);
    assert!(!other.status.success() && text(&other).contains("--root"), "{}", text(&other));

    let rule = json!({ "actor_id": "me", "actor_type": "user", "message": "m", "upsert_nodes": [
        { "id": "rule-test", "node_type": "constraint", "project": "*", "title": "시험 규칙", "content": "테스트를 돌린다", "user_said": "", "agent_added": "x" }] });
    ureq::post(&format!("http://127.0.0.1:{}/v1/commit", pc.port)).send_json(rule).unwrap();
    let start = |folder: &str| json!({ "hook_event_name": "SessionStart", "session_id": "s", "cwd": pc.dir.join(folder) });
    assert!(pc.hook("claude", start("work/app")).contains("시험 규칙"));
    assert_eq!(pc.hook("claude", start("elsewhere")), "");
    let agy = json!({ "hookEventName": "SessionStart", "conversationId": "c", "cwd": pc.dir.join("elsewhere") });
    assert_eq!(pc.hook("agy", agy), "{}");

    let gone = pc.run("elsewhere", &["disconnect"]);
    assert!(gone.status.success(), "{}", text(&gone));
    assert_eq!(fs::read_to_string(pc.settings()).unwrap(), SETTINGS);
    assert_eq!(fs::read_to_string(pc.servers()).unwrap(), SERVERS);
    assert_eq!(read(&pc.agy_hooks()), json!({}));
    assert!(fs::read_to_string(pc.dir.join("claude.log")).unwrap().contains("mcp remove"));
    assert!(pc.db().is_file(), "the memory stays");
    assert!(text(&gone).contains("memory.ydb"));
}

#[test]
fn a_settings_file_that_cannot_be_read_stops_everything() {
    let mut pc = Computer::new("broken");
    pc.start_server();
    fs::write(pc.servers(), "{ // my notes\n}").unwrap();
    let before = pc.files();
    let refused = pc.connect("work", &[]);
    assert!(!refused.status.success());
    assert!(text(&refused).contains("mcp_config.json"), "{}", text(&refused));
    assert_eq!(pc.files(), before);
    assert!(!pc.dir.join("claude.log").exists());
}

#[test]
fn a_missing_database_or_agent_is_an_error() {
    let pc = Computer::new("missing");
    let before = pc.files();
    let no_db = pc.connect("work", &[]);
    assert!(!no_db.status.success() && text(&no_db).contains("memory.ydb"), "{}", text(&no_db));

    fs::remove_dir_all(pc.dir.join("bin")).unwrap();
    let no_agent = pc.run("work", &["connect"]);
    assert!(!no_agent.status.success() && text(&no_agent).contains("Claude Code"), "{}", text(&no_agent));
    assert_eq!(pc.files(), before);
}

#[test]
fn a_write_carries_the_session_the_agent_is_in_now() {
    let mut pc = Computer::new("session");
    pc.start_server();
    assert!(pc.connect("work", &[]).status.success());
    let mut bridge = pc
        .command("work", &["bridge"])
        .env("CLAUDE_CODE_SESSION_ID", "at-launch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(pc.session_of_write(&mut bridge, "fact-app-a", None), "at-launch");

    let event = |name: &str, session: &str| json!({ "hook_event_name": name, "session_id": session, "cwd": pc.dir.join("work/app") });
    pc.hook("claude", event("SessionStart", "after-clear"));
    assert_eq!(pc.session_of_write(&mut bridge, "fact-app-b", None), "after-clear");
    assert_eq!(pc.session_of_write(&mut bridge, "fact-app-c", Some("made-up")), "after-clear", "the agent cannot misreport it");

    pc.hook("agy", json!({ "hookEventName": "PreInvocation", "invocationNum": 0, "conversationId": "talk-2", "cwd": pc.dir.join("work/app"), "lastUserInput": "" }));
    assert_eq!(pc.session_of_write(&mut bridge, "fact-app-d", None), "talk-2");
    drop(bridge.stdin.take());
    bridge.wait().unwrap();
}

/// `link`가 `folder`를 가리키게 한다. Windows의 심볼릭 링크는 권한이 필요하므로 정션을 쓴다.
fn link_folder(folder: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(folder, link).unwrap();
    #[cfg(windows)]
    assert!(Command::new("cmd").args(["/c", "mklink", "/J"]).args([link, folder]).output().unwrap().status.success());
}

/// macOS의 `/tmp`처럼 같은 폴더를 두 이름으로 부를 수 있다. 에이전트가 어느 쪽을 말해도 같은 폴더다.
#[test]
fn a_linked_folder_is_the_folder_it_points_to() {
    let mut pc = Computer::new("linked");
    pc.start_server();
    pc.commit(vec![entry("rule-test", "*", "시험 규칙")]);
    link_folder(&pc.dir.join("work"), &pc.dir.join("link"));
    let start = |folder: &str| pc.hook("claude", json!({ "hook_event_name": "SessionStart", "session_id": "s", "cwd": pc.dir.join(folder) }));

    let link = pc.dir.join("link").display().to_string();
    assert!(pc.connect("elsewhere", &["--root", &link]).status.success());
    let again = pc.run("work", &["connect"]);
    assert!(again.status.success(), "{}", text(&again));
    for folder in ["link/app", "work/app", "work"] {
        assert!(start(folder).contains("시험 규칙"), "{folder}");
    }
    assert_eq!(start("elsewhere"), "");
}

fn entry(id: &str, project: &str, title: &str) -> Value {
    let node_type = if id.starts_with("rule") { "constraint" } else { "fact" };
    json!({ "id": id, "node_type": node_type, "project": project, "title": title, "content": "내용", "user_said": "", "agent_added": "x" })
}

#[test]
fn a_prompt_finds_the_oldest_of_many_entries() {
    let mut pc = Computer::new("many");
    pc.start_server();
    assert!(pc.connect("work", &[]).status.success());
    pc.commit(vec![entry("fact-synclink-overview", "synclink", "SyncLink: 원격 데스크톱")]);
    pc.commit((0..1200).map(|i| entry(&format!("fact-app-{i}"), "app", &format!("항목 {i}"))).collect());
    let input = json!({ "hook_event_name": "UserPromptSubmit", "session_id": "one", "cwd": pc.dir.join("work/app"), "prompt": "싱크링크 살펴봐" });
    let output = pc.hook("claude", input);
    assert!(output.contains("fact-synclink-overview"), "{output}");
}

#[test]
fn a_prompt_that_names_another_project_brings_its_entries_once() {
    let mut pc = Computer::new("named");
    pc.start_server();
    assert!(pc.connect("work", &[]).status.success());
    for (id, project, title) in [
        ("fact-app-overview", "app", "App: 메모장"),
        ("fact-synclink-overview", "synclink", "SyncLink: 원격 데스크톱"),
        ("rule-synclink-release", "synclink", "배포 전에 확인받기"),
    ] {
        pc.commit(vec![entry(id, project, title)]);
    }
    let ask = |session: &str, prompt: &str| {
        let input = json!({ "hook_event_name": "UserPromptSubmit", "session_id": session, "cwd": pc.dir.join("work/app"), "prompt": prompt });
        pc.hook("claude", input)
    };
    let first = ask("one", "싱크링크 살펴봐");
    assert!(first.contains("project synclink, which this prompt names"), "{first}");
    assert!(first.contains("fact-synclink-overview") && first.contains("rule-synclink-release"), "{first}");
    assert!(!first.contains("fact-app-overview"), "{first}");
    assert_eq!(ask("one", "싱크링크 다시 봐"), "", "one time in a session");
    assert!(ask("two", "synclink 봐줘").contains("rule-synclink-release"));
    assert_eq!(ask("three", "메모장 고쳐"), ask("four", "메모장 고쳐"));
}

#[test]
fn help_after_a_command_only_prints_the_help() {
    let pc = Computer::new("help");
    let before = pc.files();
    for args in [["serve", "--help"], ["compact", "-h"], ["connect", "--help"]] {
        let output = pc.run("work", &args);
        assert!(output.status.success() && text(&output).starts_with("Usage:"), "{args:?}: {}", text(&output));
    }
    assert_eq!(pc.files(), before);
}
