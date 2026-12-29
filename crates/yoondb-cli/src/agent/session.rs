//! 지금 대화의 세션 ID. 훅은 매번 정확한 값을 받지만, bridge는 처음 뜰 때의 값만 안다(`/clear`나 대화 전환 뒤에는 틀린다).
//! 둘은 같은 에이전트 프로그램이 띄우므로, 훅이 그 프로세스의 이름으로 적어 두고 bridge가 읽는다.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use super::memory::yoondb_dir;

/// 에이전트는 훅을 셸을 거쳐 띄우기도 한다.
const SHELLS: [&str; 8] = ["cmd", "sh", "bash", "dash", "zsh", "fish", "powershell", "pwsh"];
const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);

/// 이 프로세스를 띄운 에이전트의 세션 ID가 적히는 파일.
pub struct SessionFile(PathBuf);

impl SessionFile {
    pub fn of_agent(home: &Path) -> Option<Self> {
        Some(Self(yoondb_dir(home).join("sessions").join(agent_process()?)))
    }

    pub fn write(&self, session_id: &str) {
        let Some(dir) = self.0.parent() else { return };
        if session_id.is_empty() || fs::create_dir_all(dir).is_err() {
            return;
        }
        remove_old(dir);
        let _ = fs::write(&self.0, session_id);
    }

    pub fn read(&self) -> Option<String> {
        fs::read_to_string(&self.0).ok().filter(|id| !id.is_empty())
    }
}

/// 프로세스 번호는 다시 쓰이므로 시작 시각을 붙인다.
fn agent_process() -> Option<String> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut process = system.process(Pid::from_u32(std::process::id()))?;
    loop {
        process = system.process(process.parent()?)?;
        let name = process.name().to_string_lossy().to_lowercase();
        if !SHELLS.contains(&name.trim_end_matches(".exe")) {
            return Some(format!("{}-{}", process.pid(), process.start_time()));
        }
    }
}

fn remove_old(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let modified = entry.metadata().and_then(|m| m.modified()).ok();
        if modified.and_then(|m| m.elapsed().ok()).is_some_and(|age| age > KEEP) {
            let _ = fs::remove_file(entry.path());
        }
    }
}
