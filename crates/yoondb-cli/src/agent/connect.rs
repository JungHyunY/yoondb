//! `yoondb connect` / `disconnect`: 설치된 에이전트의 설정에 윤디비를 넣고 뺀다.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::memory::{config_path, home_dir, same_path, yoondb_dir, Memory, DEFAULT_PORT};
use super::settings::{self, Json, SERVER_NAME};
use crate::maintenance::backup_sibling_path;

#[derive(Debug, Default)]
pub struct Options {
    pub root: Option<PathBuf>,
    pub db: Option<PathBuf>,
    pub port: Option<u16>,
    pub dry_run: bool,
}

/// 에이전트의 설정이 있는 곳.
struct Places {
    claude_settings: PathBuf,
    /// Claude Code가 관리하는 파일이라 읽기만 한다. 고치는 일은 `claude mcp`에 맡긴다.
    claude_state: PathBuf,
    agy_hooks: PathBuf,
    agy_servers: PathBuf,
}

impl Places {
    fn new(home: &Path) -> Self {
        let custom = env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let agy = home.join(".gemini").join("config");
        Self {
            claude_settings: custom.clone().unwrap_or_else(|| home.join(".claude")).join("settings.json"),
            claude_state: custom.unwrap_or_else(|| home.to_path_buf()).join(".claude.json"),
            agy_hooks: agy.join("hooks.json"),
            agy_servers: agy.join("mcp_config.json"),
        }
    }
}

/// 설정 파일 하나의 바뀔 내용. 모두 준비된 뒤에 쓰므로, 읽을 수 없는 파일이 있으면 아무것도 바뀌지 않는다.
struct Edit {
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
    what: &'static str,
}

fn read_text(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn parse(path: &Path, text: &str) -> Result<Json, String> {
    Json::parse(text).map_err(|e| format!("cannot edit {}: {e}. Nothing was changed.", path.display()))
}

impl Edit {
    fn prepare(path: &Path, what: &'static str, change: impl Fn(&mut Json) -> Result<(), String>) -> Result<Self, String> {
        let before = read_text(path)?;
        let text = before.as_deref().unwrap_or("");
        let old = parse(path, text)?;
        let mut new = old.clone();
        change(&mut new).map_err(|e| format!("cannot edit {}: {e}. Nothing was changed.", path.display()))?;
        let after = (new != old).then(|| in_the_style_of(text, &new));
        Ok(Self { path: path.to_path_buf(), before, after, what })
    }

    fn describe(&self) {
        let state = if self.after.is_some() { self.what } else { "no change" };
        println!("  {}  ({state})", self.path.display());
    }

    fn apply(&self) -> Result<(), String> {
        let Some(after) = &self.after else { return Ok(()) };
        let failed = |e: std::io::Error| format!("cannot write {}: {e}", self.path.display());
        if read_text(&self.path)? != self.before {
            return Err(format!("{} was changed by another program just now. Run the command again.", self.path.display()));
        }
        // 심볼릭 링크로 관리하는 설정이면 링크가 아니라 원본을 바꾼다.
        let path = self.path.canonicalize().unwrap_or_else(|_| self.path.clone());
        let mut temp = path.clone().into_os_string();
        temp.push(".yoondb-new");
        if self.before.is_some() {
            let backup = backup_sibling_path(&self.path, "before-yoondb");
            fs::copy(&path, &backup).map_err(failed)?;
            println!("  backup: {}", backup.display());
            fs::copy(&path, &temp).map_err(failed)?; // 파일 권한을 물려받는다
        } else if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(failed)?;
        }
        fs::write(&temp, after).and_then(|()| fs::rename(&temp, &path)).map_err(failed)
    }
}

/// 원래 파일의 들여쓰기, 줄바꿈, 끝의 빈 줄, BOM을 따른다.
fn in_the_style_of(original: &str, json: &Json) -> String {
    let mut text = json.to_text(settings::indent_of(original));
    if original.is_empty() || original.ends_with('\n') {
        text.push('\n');
    }
    if original.contains("\r\n") {
        text = text.replace('\n', "\r\n");
    }
    if original.starts_with('\u{feff}') {
        text.insert(0, '\u{feff}');
    }
    text
}

fn find_program(name: &str) -> Option<PathBuf> {
    let names = if cfg!(windows) { vec![format!("{name}.exe"), format!("{name}.cmd")] } else { vec![name.to_string()] };
    env::split_paths(&env::var_os("PATH")?)
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)).collect::<Vec<_>>())
        .find(|path| path.is_file())
}

fn run_claude(claude: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new(claude).args(args).output().map_err(|e| format!("cannot run {}: {e}", claude.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(format!("`claude {}` failed: {}", args.join(" "), error.trim()))
}

fn unregister(claude: &Path) -> Result<(), String> {
    run_claude(claude, &["mcp", "remove", SERVER_NAME, "--scope", "user"])
}

fn installed_program(home: &Path) -> PathBuf {
    yoondb_dir(home).join("bin").join(if cfg!(windows) { "yoondb.exe" } else { "yoondb" })
}

const REPLACED: &str = "replaced";

/// 바꾸기 전의 프로그램. 아직 실행 중이면 지워지지 않고 다음 연결 때 지운다.
fn remove_replaced(folder: &Path) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().contains(&format!(".{REPLACED}-")) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// npx 등이 받은 프로그램은 나중에 지워질 수 있으므로, 훅이 쓸 사본을 사용자 폴더에 둔다.
fn install_program(target: &Path) -> Result<(), String> {
    let current = env::current_exe().map_err(|e| e.to_string())?;
    let failed = |e: std::io::Error| format!("cannot install {}: {e}", target.display());
    if same_path(&current, target) || fs::read(&current).ok() == fs::read(target).ok() {
        return Ok(());
    }
    let folder = target.parent().ok_or("no program folder")?;
    fs::create_dir_all(folder).map_err(failed)?;
    let new = target.with_extension("new");
    fs::copy(&current, &new).map_err(failed)?;
    remove_replaced(folder);
    if target.exists() {
        // Windows는 실행 중인 파일을 덮어쓸 수 없지만 이름은 바꿀 수 있다.
        fs::rename(target, backup_sibling_path(target, REPLACED)).map_err(failed)?;
    }
    fs::rename(&new, target).map_err(failed)?;
    remove_replaced(folder);
    Ok(())
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn choose_memory(home: &Path, options: &Options) -> Result<Memory, String> {
    let current = Memory::load(home)?;
    let here = env::current_dir().map_err(|e| e.to_string())?;
    let root = match (&options.root, &current) {
        (Some(root), _) => absolute(root)?,
        (None, Some(memory)) if !same_path(&memory.root, &here) => {
            return Err(format!(
                "already connected to {}. To move the connection here, run: yoondb connect --root \"{}\"",
                memory.root.display(),
                here.display()
            ));
        }
        (None, _) => here,
    };
    if !root.is_dir() {
        return Err(format!("no such folder: {}", root.display()));
    }
    let db = match (&options.db, &current) {
        (Some(db), _) => {
            let db = absolute(db)?;
            if !db.is_file() {
                return Err(format!("no such database: {} (leave out --db to start a new memory)", db.display()));
            }
            db
        }
        (None, Some(memory)) => memory.db.clone(),
        (None, None) => default_db(home),
    };
    let port = options.port.or(current.map(|memory| memory.port)).unwrap_or(DEFAULT_PORT);
    Ok(Memory { root, db, port })
}

fn default_db(home: &Path) -> PathBuf {
    yoondb_dir(home).join("memory.ydb")
}

pub fn connect(options: &Options) -> Result<(), String> {
    let home = home_dir()?;
    let places = Places::new(&home);
    let memory = choose_memory(&home, options)?;
    let (claude, agy) = (find_program("claude"), find_program("agy"));
    if claude.is_none() && agy.is_none() {
        return Err("found neither Claude Code (claude) nor agy on this computer".into());
    }
    let target = installed_program(&home);
    let program = target.display().to_string();

    let mut edits = Vec::new();
    // Claude Code에 이름이 등록됐는가, 그 등록이 지금 프로그램을 가리키는가.
    let (mut known, mut registered) = (false, false);
    if claude.is_some() {
        let hooks = "adds hooks: SessionStart, UserPromptSubmit, PreToolUse";
        edits.push(Edit::prepare(&places.claude_settings, hooks, |json| settings::add_claude_hooks(json, &program))?);
        let state = parse(&places.claude_state, &read_text(&places.claude_state)?.unwrap_or_default())?;
        registered = settings::has_server(&state, &program);
        known = settings::knows_server(&state);
    }
    if agy.is_some() {
        edits.push(Edit::prepare(&places.agy_hooks, "adds hooks: SessionStart, PreInvocation", |json| {
            settings::set_agy_hooks(json, &program);
            Ok(())
        })?);
        edits.push(Edit::prepare(&places.agy_servers, "adds MCP server yoondb-memory", |json| settings::set_server(json, &program))?);
    }

    println!("Folder   {}", memory.root.display());
    println!("Memory   {}{}", memory.db.display(), if memory.db.is_file() { "" } else { "  (new)" });
    println!("Server   {}", memory.base());
    println!("Program  {program}");
    println!("Settings");
    edits.iter().for_each(Edit::describe);
    if claude.is_some() {
        println!("  claude mcp add --scope user {SERVER_NAME}  ({})", if registered { "no change" } else { "registers the MCP server" });
    }
    for (name, found) in [("Claude Code", &claude), ("agy", &agy)] {
        if found.is_none() {
            println!("  {name} is not installed, skipped");
        }
    }
    if options.dry_run {
        println!("\nPreview only. Nothing was changed.");
        return Ok(());
    }

    println!();
    install_program(&target)?;
    if let Some(folder) = memory.db.parent() {
        fs::create_dir_all(folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
    }
    memory.ensure_server(&target)?;
    save(&home, &memory)?;
    if let Some(claude) = claude.filter(|_| !registered) {
        if known {
            unregister(&claude)?;
        }
        run_claude(&claude, &["mcp", "add", "--transport", "stdio", "--scope", "user", SERVER_NAME, "--", &program, "bridge"])?;
    }
    for edit in &edits {
        edit.apply()?;
    }
    println!("Connected. New sessions opened under {} get your rules.", memory.root.display());
    println!("Approve what agents save in Studio: {}", memory.base());
    let running = memory.health().and_then(|health| health["version"].as_str().map(str::to_string));
    if running.as_deref().is_some_and(|version| version != env!("CARGO_PKG_VERSION")) {
        println!("The running server is still version {}. It is replaced the next time it starts.", running.unwrap_or_default());
    }
    Ok(())
}

fn save(home: &Path, memory: &Memory) -> Result<(), String> {
    let path = config_path(home);
    let text = serde_json::to_string_pretty(memory).map_err(|e| e.to_string())? + "\n";
    fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub fn disconnect(dry_run: bool) -> Result<(), String> {
    let home = home_dir()?;
    let places = Places::new(&home);
    let memory = Memory::load(&home)?;
    let remove = |path: &Path, what, change: fn(&mut Json)| {
        Edit::prepare(path, what, |json| {
            change(json);
            Ok(())
        })
    };
    let edits = [
        remove(&places.claude_settings, "removes the YoonDB hooks", settings::remove_claude_hooks)?,
        remove(&places.agy_hooks, "removes the YoonDB hooks", settings::remove_agy_hooks)?,
        remove(&places.agy_servers, "removes MCP server yoondb-memory", settings::remove_server)?,
    ];
    let state = parse(&places.claude_state, &read_text(&places.claude_state)?.unwrap_or_default())?;
    let registered = settings::knows_server(&state);

    println!("Settings");
    edits.iter().filter(|edit| edit.before.is_some()).for_each(Edit::describe);
    if registered {
        println!("  claude mcp remove --scope user {SERVER_NAME}");
    }
    if dry_run {
        println!("\nPreview only. Nothing was changed.");
        return Ok(());
    }
    println!();
    if registered {
        unregister(&find_program("claude").ok_or("claude is not on PATH, so its MCP server cannot be removed")?)?;
    }
    for edit in &edits {
        edit.apply()?;
    }
    let Some(memory) = memory else {
        println!("Disconnected.");
        return Ok(());
    };
    fs::remove_file(config_path(&home)).map_err(|e| format!("cannot remove {}: {e}", config_path(&home).display()))?;
    println!("Disconnected. Your memory stays in {}", memory.db.display());
    if !same_path(&memory.db, &default_db(&home)) {
        println!("To use it again: yoondb connect --db \"{}\"", memory.db.display());
    }
    Ok(())
}
