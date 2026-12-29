//! 에이전트 연결: 설정에 넣고(`connect`), 훅으로 규칙을 넣고(`hook`), MCP 도구를 서버로 잇는다(`bridge`).

pub mod bridge;
pub mod connect;
pub mod hook;
pub mod injection;
pub mod memory;
pub mod names;
mod session;
pub mod settings;
