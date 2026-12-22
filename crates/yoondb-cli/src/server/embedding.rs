//! 질문 임베딩과 저장된 항목의 자동 임베딩. 임베딩 서버가 꺼져 있어도 저장과 검색은 계속된다.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use tokio::sync::Notify;
use tokio::task::JoinHandle;
use yoondb_core::Node;
use yoondb_core::VectorPatch;
use yoondb_core::format_node_for_embedding;

use super::AppState;

/// 검색은 사용자가 기다리므로 짧게 끊고 단어 검색으로 넘어간다.
const QUERY_TIMEOUT_SECS: u64 = 3;
const QUERY_COOLDOWN: Duration = Duration::from_secs(30);
const SYNC_TIMEOUT_SECS: u64 = 60;
const SYNC_BATCH: usize = 32;
const SYNC_RETRY: Duration = Duration::from_secs(60);
/// 이만큼 연속으로 실패하면 특정 항목이 아니라 서버 문제로 본다.
const OUTAGE_AFTER_FAILURES: usize = 3;

#[derive(Default)]
pub struct EmbedState {
    wake: Notify,
    query_blocked_until: Mutex<Option<Instant>>,
}

impl EmbedState {
    /// 새로 저장된 항목이 있음을 알린다.
    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    fn query_blocked(&self) -> bool {
        let until = *self.query_blocked_until.lock().unwrap_or_else(|e| e.into_inner());
        until.is_some_and(|t| Instant::now() < t)
    }

    fn set_reachable(&self, reachable: bool) {
        *self.query_blocked_until.lock().unwrap_or_else(|e| e.into_inner()) =
            (!reachable).then(|| Instant::now() + QUERY_COOLDOWN);
    }
}

/// 질문을 (모델, 벡터)로 바꾼다. 임베딩 서버가 없거나 응답하지 않으면 `None`.
pub(super) async fn embed_query(state: &AppState, text: &str) -> Option<(String, Vec<f32>)> {
    let spec = state.embedder.clone()?;
    if text.trim().is_empty() || state.embed.query_blocked() {
        return None;
    }
    let text = text.to_string();
    let embedded = tokio::task::spawn_blocking(move || {
        let provider = spec.build_provider(QUERY_TIMEOUT_SECS);
        let vector = provider.embed_batch(&[text]).ok()?.into_iter().next()?;
        Some((provider.model_id().to_string(), vector))
    })
    .await
    .ok()
    .flatten();
    state.embed.set_reachable(embedded.is_some());
    embedded
}

/// 벡터가 없는 항목을 백그라운드에서 채운다. 임베딩 서버가 설정되지 않았으면 `None`.
pub fn spawn_auto_embed(state: AppState) -> Option<JoinHandle<()>> {
    state.embedder.as_ref()?;
    Some(tokio::spawn(async move {
        let mut failed: HashSet<u64> = HashSet::new();
        let mut batch = SYNC_BATCH;
        let mut failures = 0;
        loop {
            let pending = pending_nodes(&state, batch, &failed).await;
            if pending.is_empty() {
                let retry_later = !failed.is_empty();
                failed.clear();
                batch = SYNC_BATCH;
                tokio::select! {
                    _ = state.embed.wake.notified() => {}
                    _ = tokio::time::sleep(SYNC_RETRY), if retry_later => {}
                }
                continue;
            }
            let lsns: Vec<u64> = pending.iter().map(|(lsn, _)| *lsn).collect();
            match embed_nodes(&state, pending).await {
                Ok(()) => {
                    failures = 0;
                    state.embed.set_reachable(true);
                }
                Err(e) => {
                    failures += 1;
                    if failures == 1 {
                        eprintln!("auto-embed failed, will retry: {e}");
                    }
                    // 문제 항목 하나가 나머지를 막지 않도록 하나씩 처리하고 실패한 것은 건너뛴다.
                    if lsns.len() == 1 {
                        failed.insert(lsns[0]);
                    }
                    batch = 1;
                    if failures % OUTAGE_AFTER_FAILURES == 0 {
                        tokio::time::sleep(SYNC_RETRY).await;
                    }
                }
            }
        }
    }))
}

async fn pending_nodes(state: &AppState, limit: usize, failed: &HashSet<u64>) -> Vec<(u64, Node)> {
    let Some(model) = state.embedder.as_ref().map(|s| s.model().to_string()) else {
        return Vec::new();
    };
    let db = state.db.read().await;
    db.branches()
        .keys()
        .find_map(|branch| {
            let mut pending = db
                .pending_embeddings(branch, &model, limit + failed.len())
                .ok()?;
            pending.retain(|(lsn, _)| !failed.contains(lsn));
            pending.truncate(limit);
            (!pending.is_empty()).then_some(pending)
        })
        .unwrap_or_default()
}

/// 임베딩은 DB 락 밖에서 계산하고, 저장할 때만 쓰기 락을 잡는다.
async fn embed_nodes(state: &AppState, pending: Vec<(u64, Node)>) -> Result<(), String> {
    let spec = state.embedder.clone().ok_or("no embedder configured")?;
    let patches = tokio::task::spawn_blocking(move || {
        let provider = spec.build_provider(SYNC_TIMEOUT_SECS);
        let texts: Vec<String> = pending.iter().map(|(_, n)| format_node_for_embedding(n)).collect();
        let vectors = provider.embed_batch(&texts).map_err(|e| e.to_string())?;
        Ok::<_, String>(
            pending
                .into_iter()
                .zip(vectors)
                .map(|((lsn, node), v)| VectorPatch::from_f32(node.id, lsn, provider.model_id(), &v))
                .collect::<Vec<_>>(),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut db = state.db.write().await;
    db.apply_vector_patches(patches).map_err(|e| e.to_string())?;
    Ok(())
}
