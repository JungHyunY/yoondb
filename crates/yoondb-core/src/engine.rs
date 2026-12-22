use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use half::f16;
use serde::{Deserialize, Serialize};

use crate::error::{Result, YoonError};
use crate::frame::{FrameRecord, FrameType};
use crate::model::{
    CommitOp, CommitRecord, Edge, EmbedStatus, Node, NodeModification, Snapshot, SnapshotDiff,
    TxMutation,
};
use crate::search::{execute_query_with, LexCache, QueryIr, SearchHit};
use crate::store::{CommitReceipt, CompactFrame, YoonStore};
use crate::vector::VectorPatch;

struct LsnState {
    nodes: BTreeMap<String, u64>,
    edges: BTreeMap<String, u64>,
}

struct FrameIndex {
    nodes_by_lsn: HashMap<u64, Node>,
    edges_by_lsn: HashMap<u64, Edge>,
    vectors: HashMap<(u64, String), Vec<f16>>,
    commits: HashMap<u64, CommitRecord>,
    branches: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactOptions {
    /// true면 각 브랜치의 현재 상태만 남기고 과거 커밋 이력을 버린다 (시간여행 불가).
    #[serde(default)]
    pub drop_history: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactReport {
    pub drop_history: bool,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub frames_before: usize,
    pub frames_after: usize,
    pub commits_before: usize,
    pub commits_after: usize,
}

pub struct YoonDb {
    store: YoonStore,
    nodes_by_lsn: HashMap<u64, Node>,
    edges_by_lsn: HashMap<u64, Edge>,
    vectors: HashMap<(u64, String), Vec<f16>>, // (node_lsn, model_id) -> L2-normalized f16
    commits: HashMap<u64, CommitRecord>,
    branches: BTreeMap<String, u64>,
    lex_cache: LexCache,
}

impl YoonDb {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let store = YoonStore::open(path)?;
        Self::from_store(store)
    }

    pub fn open_read_only<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p = path.as_ref();
        if !p.exists() {
            return Self::open(p);
        }
        let store = YoonStore::open_read_only(p)?;
        Self::from_store(store)
    }

    fn from_store(mut store: YoonStore) -> Result<Self> {
        let index = Self::index_frames(store.read_all_frames()?)?;
        Ok(Self {
            store,
            nodes_by_lsn: index.nodes_by_lsn,
            edges_by_lsn: index.edges_by_lsn,
            vectors: index.vectors,
            commits: index.commits,
            branches: index.branches,
            lex_cache: LexCache::default(),
        })
    }

    fn index_frames(frames: Vec<FrameRecord>) -> Result<FrameIndex> {
        let mut nodes_by_lsn = HashMap::new();
        let mut edges_by_lsn = HashMap::new();
        let mut vectors = HashMap::new();
        let mut commits = HashMap::new();
        let mut branches = BTreeMap::new();

        for frame in frames {
            match frame.header.frame_type {
                FrameType::Node => {
                    let node: Node = serde_json::from_slice(&frame.payload)?;
                    nodes_by_lsn.insert(frame.header.lsn, node);
                }
                FrameType::Edge => {
                    let edge: Edge = serde_json::from_slice(&frame.payload)?;
                    edges_by_lsn.insert(frame.header.lsn, edge);
                }
                FrameType::VectorPatch => {
                    let patch = VectorPatch::decode(&frame.payload)?;
                    vectors.insert((patch.node_lsn, patch.model_id), patch.values);
                }
                FrameType::Commit => {
                    let commit: CommitRecord = serde_json::from_slice(&frame.payload)?;
                    branches.insert(commit.branch.clone(), commit.commit_id);
                    commits.insert(commit.commit_id, commit);
                }
                FrameType::Checkpoint => {}
            }
        }

        Ok(FrameIndex {
            nodes_by_lsn,
            edges_by_lsn,
            vectors,
            commits,
            branches,
        })
    }

    /// 현재 확정 상태를 `dest`에 그대로 복사한다 (열려 있는 핸들로 읽으므로 잠금 충돌이 없다).
    pub fn backup_to(&mut self, dest: &Path) -> Result<u64> {
        self.store.copy_to(dest)
    }

    /// 죽은 프레임을 제거한 새 파일로 원자적으로 교체한다.
    ///
    /// 기본은 모든 커밋 이력을 보존하고 중복 벡터 패치, 미참조 프레임, 체크포인트만 제거한다.
    /// `drop_history`면 브랜치별 HEAD 상태를 커밋 1개로 축약한다. HEAD 커밋 ID와 LSN은 유지된다.
    pub fn compact(&mut self, opts: &CompactOptions) -> Result<CompactReport> {
        if self.store.is_read_only() {
            return Err(YoonError::ReadOnly);
        }

        let frames = self.store.read_all_frames()?;
        let bytes_before = self.store.superblock().valid_file_len;
        let frames_before = frames.len();
        let commits_before = self.commits.len();

        let mut squashed: HashMap<u64, CommitRecord> = HashMap::new();
        let mut live_nodes: HashSet<u64> = HashSet::new();
        let mut live_edges: HashSet<u64> = HashSet::new();

        if opts.drop_history {
            for (branch, &head) in &self.branches {
                let state = self.resolve_lsn_state(head)?;
                let original = self.commit_record(head)?;
                let mut ops = Vec::with_capacity(state.nodes.len() + state.edges.len());
                for (node_id, &lsn) in &state.nodes {
                    live_nodes.insert(lsn);
                    ops.push(CommitOp::UpsertNode {
                        node_id: node_id.clone(),
                        lsn,
                    });
                }
                for (edge_id, &lsn) in &state.edges {
                    live_edges.insert(lsn);
                    ops.push(CommitOp::UpsertEdge {
                        edge_id: edge_id.clone(),
                        lsn,
                    });
                }
                squashed.insert(
                    head,
                    CommitRecord {
                        commit_id: head,
                        parent_id: None,
                        branch: branch.clone(),
                        timestamp_ms: original.timestamp_ms,
                        message: original.message.clone(),
                        ops,
                    },
                );
            }
        } else {
            for commit in self.commits.values() {
                for op in &commit.ops {
                    match op {
                        CommitOp::UpsertNode { lsn, .. } => {
                            live_nodes.insert(*lsn);
                        }
                        CommitOp::UpsertEdge { lsn, .. } => {
                            live_edges.insert(*lsn);
                        }
                        CommitOp::DeleteNode { .. } | CommitOp::DeleteEdge { .. } => {}
                    }
                }
            }
        }

        // 같은 (node_lsn, model_id)에 대한 벡터 패치는 마지막 프레임만 유효하다.
        let mut last_vector_frame: HashMap<(u64, String), u64> = HashMap::new();
        for frame in &frames {
            if frame.header.frame_type == FrameType::VectorPatch {
                let patch = VectorPatch::decode(&frame.payload)?;
                last_vector_frame.insert((patch.node_lsn, patch.model_id), frame.header.lsn);
            }
        }

        let mut kept: Vec<CompactFrame> = Vec::with_capacity(frames.len());
        for frame in frames {
            let lsn = frame.header.lsn;
            let payload = match frame.header.frame_type {
                FrameType::Node if live_nodes.contains(&lsn) => frame.payload,
                FrameType::Edge if live_edges.contains(&lsn) => frame.payload,
                FrameType::Commit if !opts.drop_history => frame.payload,
                FrameType::Commit => match squashed.get(&lsn) {
                    Some(record) => serde_json::to_vec(record)?,
                    None => continue,
                },
                FrameType::VectorPatch => {
                    let patch = VectorPatch::decode(&frame.payload)?;
                    let is_latest =
                        last_vector_frame.get(&(patch.node_lsn, patch.model_id)) == Some(&lsn);
                    if is_latest && live_nodes.contains(&patch.node_lsn) {
                        frame.payload
                    } else {
                        continue;
                    }
                }
                FrameType::Node | FrameType::Edge | FrameType::Checkpoint => continue,
            };
            kept.push(CompactFrame {
                frame_type: frame.header.frame_type,
                flags: frame.header.flags,
                lsn,
                payload,
            });
        }
        let frames_after = kept.len();

        let tmp_path = self.store.write_compacted_file(&kept)?;
        drop(kept);

        if let Err(e) = self.verify_compacted_file(&tmp_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }

        self.store.swap_in_compacted_file(&tmp_path)?;

        let index = Self::index_frames(self.store.read_all_frames()?)?;
        self.nodes_by_lsn = index.nodes_by_lsn;
        self.edges_by_lsn = index.edges_by_lsn;
        self.vectors = index.vectors;
        self.commits = index.commits;
        self.branches = index.branches;
        self.lex_cache = LexCache::default();

        Ok(CompactReport {
            drop_history: opts.drop_history,
            bytes_before,
            bytes_after: self.store.superblock().valid_file_len,
            frames_before,
            frames_after,
            commits_before,
            commits_after: self.commits.len(),
        })
    }

    /// 교체 전에 임시 파일을 독립적으로 다시 읽어, 모든 브랜치 HEAD 상태가 원본과 같은지 확인한다.
    fn verify_compacted_file(&self, tmp_path: &Path) -> Result<()> {
        let candidate = Self::open_read_only(tmp_path)?;
        if candidate.branches != self.branches {
            return Err(YoonError::CompactionVerifyFailed(
                "branch heads differ".to_string(),
            ));
        }
        for (branch, &head) in &self.branches {
            if candidate.snapshot_at(head)? != self.snapshot_at(head)? {
                return Err(YoonError::CompactionVerifyFailed(format!(
                    "snapshot of branch '{branch}' differs"
                )));
            }
        }
        Ok(())
    }

    pub fn branches(&self) -> &BTreeMap<String, u64> {
        &self.branches
    }

    pub fn branch_head(&self, branch: &str) -> Result<u64> {
        self.branches
            .get(branch)
            .copied()
            .ok_or_else(|| YoonError::BranchNotFound(branch.to_string()))
    }

    pub fn commit_record(&self, commit_id: u64) -> Result<&CommitRecord> {
        self.commits
            .get(&commit_id)
            .ok_or(YoonError::CommitNotFound(commit_id))
    }

    pub fn has_vector(&self, node_lsn: u64, model_id: &str) -> bool {
        self.vectors
            .contains_key(&(node_lsn, model_id.to_string()))
    }

    pub fn create_branch(&mut self, new_branch: &str, from_commit: u64) -> Result<u64> {
        if self.branches.contains_key(new_branch) {
            return Err(YoonError::BranchAlreadyExists(new_branch.to_string()));
        }
        if !self.commits.contains_key(&from_commit) {
            return Err(YoonError::CommitNotFound(from_commit));
        }

        let commit_lsn = self.store.superblock().last_lsn + 1;
        let commit = CommitRecord {
            commit_id: commit_lsn,
            parent_id: Some(from_commit),
            branch: new_branch.to_string(),
            timestamp_ms: now_ms(),
            message: format!("branch '{new_branch}' from commit {from_commit}"),
            ops: Vec::new(),
        };

        let encoded = serde_json::to_vec(&commit)?;
        let receipt = self
            .store
            .append_batch(&[(FrameType::Commit, encoded.as_slice())])?;
        debug_assert_eq!(receipt.last_lsn, commit_lsn);

        self.branches.insert(new_branch.to_string(), commit_lsn);
        self.commits.insert(commit_lsn, commit);
        Ok(commit_lsn)
    }

    pub fn commit(
        &mut self,
        branch: &str,
        message: impl Into<String>,
        mutations: Vec<TxMutation>,
    ) -> Result<u64> {
        let parent_id = match self.branches.get(branch).copied() {
            Some(head) => Some(head),
            None if branch == "main" && self.commits.is_empty() => None,
            None => return Err(YoonError::BranchNotFound(branch.to_string())),
        };

        let mut running_lsn = self.store.superblock().last_lsn;
        let mut encoded_frames: Vec<(FrameType, Vec<u8>)> = Vec::with_capacity(mutations.len() + 1);
        let mut ops: Vec<CommitOp> = Vec::with_capacity(mutations.len());
        let mut staged_nodes: Vec<(u64, Node)> = Vec::new();
        let mut staged_edges: Vec<(u64, Edge)> = Vec::new();

        for mutation in mutations {
            match mutation {
                TxMutation::UpsertNode(node) => {
                    running_lsn += 1;
                    let bytes = serde_json::to_vec(&node)?;
                    ops.push(CommitOp::UpsertNode {
                        node_id: node.id.clone(),
                        lsn: running_lsn,
                    });
                    encoded_frames.push((FrameType::Node, bytes));
                    staged_nodes.push((running_lsn, node));
                }
                TxMutation::DeleteNode(node_id) => {
                    ops.push(CommitOp::DeleteNode { node_id });
                }
                TxMutation::UpsertEdge(edge) => {
                    running_lsn += 1;
                    let bytes = serde_json::to_vec(&edge)?;
                    ops.push(CommitOp::UpsertEdge {
                        edge_id: edge.id.clone(),
                        lsn: running_lsn,
                    });
                    encoded_frames.push((FrameType::Edge, bytes));
                    staged_edges.push((running_lsn, edge));
                }
                TxMutation::DeleteEdge(edge_id) => {
                    ops.push(CommitOp::DeleteEdge { edge_id });
                }
            }
        }

        let commit_lsn = running_lsn + 1;
        let commit = CommitRecord {
            commit_id: commit_lsn,
            parent_id,
            branch: branch.to_string(),
            timestamp_ms: now_ms(),
            message: message.into(),
            ops,
        };

        let commit_bytes = serde_json::to_vec(&commit)?;
        encoded_frames.push((FrameType::Commit, commit_bytes));

        let refs: Vec<(FrameType, &[u8])> = encoded_frames
            .iter()
            .map(|(t, b)| (*t, b.as_slice()))
            .collect();

        let receipt = self.store.append_batch(&refs)?;
        debug_assert_eq!(receipt.last_lsn, commit_lsn);

        for (lsn, node) in staged_nodes {
            self.nodes_by_lsn.insert(lsn, node);
        }
        for (lsn, edge) in staged_edges {
            self.edges_by_lsn.insert(lsn, edge);
        }
        self.branches.insert(branch.to_string(), commit_lsn);
        self.commits.insert(commit_lsn, commit);

        Ok(commit_lsn)
    }

    /// 락 바깥에서 계산된 임베딩 벡터를 단일 2-Barrier 배치로 원자적 반영
    pub fn apply_vector_patches(&mut self, patches: Vec<VectorPatch>) -> Result<CommitReceipt> {
        let mut encoded = Vec::with_capacity(patches.len());
        for patch in &patches {
            encoded.push(patch.encode()?);
        }

        let refs: Vec<(FrameType, &[u8])> = encoded
            .iter()
            .map(|b| (FrameType::VectorPatch, b.as_slice()))
            .collect();

        let receipt = self.store.append_batch(&refs)?;

        for patch in patches {
            self.vectors
                .insert((patch.node_lsn, patch.model_id), patch.values);
        }

        Ok(receipt)
    }

    /// 지정 브랜치 HEAD 기준, 특정 model_id 벡터가 아직 없는 (node_lsn, Node) 목록 반환
    pub fn pending_embeddings(
        &self,
        branch: &str,
        model_id: &str,
        limit: usize,
    ) -> Result<Vec<(u64, Node)>> {
        if branch == "main" && self.commits.is_empty() {
            return Ok(Vec::new());
        }
        let head = self.branch_head(branch)?;
        let state = self.resolve_lsn_state(head)?;

        let mut pending = Vec::new();
        for lsn in state.nodes.values().copied() {
            if pending.len() >= limit {
                break;
            }
            if self.has_vector(lsn, model_id) {
                continue;
            }
            let node = self
                .nodes_by_lsn
                .get(&lsn)
                .ok_or(YoonError::MissingFrameLsn(lsn))?;
            if node.embed_status == EmbedStatus::Skipped {
                continue;
            }
            pending.push((lsn, node.clone()));
        }

        Ok(pending)
    }

    /// 정형 필터 + BM25 + SIMD f16 벡터 + RRF 하이브리드 검색
    pub fn query(&self, ir: &QueryIr) -> Result<Vec<SearchHit>> {
        let target_commit = match ir.as_of {
            Some(cid) => cid,
            None => {
                if ir.branch == "main" && self.commits.is_empty() {
                    return Ok(Vec::new());
                }
                self.branch_head(&ir.branch)?
            }
        };

        let state = self.resolve_lsn_state(target_commit)?;
        let mut candidates = Vec::with_capacity(state.nodes.len());
        for lsn in state.nodes.values().copied() {
            let node = self
                .nodes_by_lsn
                .get(&lsn)
                .ok_or(YoonError::MissingFrameLsn(lsn))?;
            candidates.push((lsn, node));
        }

        Ok(execute_query_with(
            candidates,
            &self.vectors,
            ir,
            Some(&self.lex_cache),
        ))
    }

    /// 결정론적 토큰 예산 기반 4-섹션 컨텍스트 컴파일러 (v0.2)
    pub fn compile_context(
        &self,
        req: &crate::compiler::CompileRequest,
    ) -> Result<crate::compiler::CompiledContext> {
        let target_commit = match req.as_of {
            Some(cid) => cid,
            None => {
                if req.branch == "main" && self.commits.is_empty() {
                    let format = req.format.unwrap_or(req.profile.spec().format);
                    let empty_md = match format {
                        crate::compiler::CompileFormat::Markdown => "## [MUST OBEY]\n(none)\n\n## [AVOID]\n(none)\n\n## [REFERENCE EXAMPLES]\n(none)\n\n## [CONTEXT]\n(none)".to_string(),
                        crate::compiler::CompileFormat::Dense => String::new(),
                        crate::compiler::CompileFormat::Xml => "<context></context>".to_string(),
                    };
                    let est = crate::compiler::estimate_tokens(&empty_md);
                    let hash = crate::compiler::fnv1a_64_hex(empty_md.as_bytes());
                    return Ok(crate::compiler::CompiledContext {
                        markdown: empty_md,
                        format,
                        estimated_tokens: est,
                        included_ids: Vec::new(),
                        pruned_superseded_count: 0,
                        graph_expanded_count: 0,
                        degraded_offline: false,
                        stats: crate::compiler::CompileStats {
                            estimated_tokens: est,
                            compact_text_hits: 0,
                            truncated_nodes_count: 0,
                            deduped_by_tag_count: 0,
                            prefix_hash: hash,
                            compile_ms: 0.0,
                        },
                        explain: Vec::new(),
                    });
                }
                self.branch_head(&req.branch)?
            }
        };

        let state = self.resolve_lsn_state(target_commit)?;
        crate::compiler::compile_context_from_state_cached(
            &self.nodes_by_lsn,
            &self.edges_by_lsn,
            &state.nodes,
            &state.edges,
            &self.vectors,
            req,
            Some(&self.lex_cache),
        )
    }

    pub fn snapshot_branch(&self, branch: &str) -> Result<Snapshot> {
        let head = self.branch_head(branch)?;
        self.snapshot_at(head)
    }

    pub fn snapshot_at(&self, commit_id: u64) -> Result<Snapshot> {
        let state = self.resolve_lsn_state(commit_id)?;
        let mut nodes = BTreeMap::new();
        for (id, lsn) in state.nodes {
            let node = self
                .nodes_by_lsn
                .get(&lsn)
                .ok_or(YoonError::MissingFrameLsn(lsn))?;
            nodes.insert(id, node.clone());
        }

        let mut edges = BTreeMap::new();
        for (id, lsn) in state.edges {
            let edge = self
                .edges_by_lsn
                .get(&lsn)
                .ok_or(YoonError::MissingFrameLsn(lsn))?;
            edges.insert(id, edge.clone());
        }

        Ok(Snapshot {
            commit_id,
            nodes,
            edges,
        })
    }

    pub fn diff(&self, from_commit: u64, to_commit: u64) -> Result<SnapshotDiff> {
        let from_state = self.resolve_lsn_state(from_commit)?;
        let to_state = self.resolve_lsn_state(to_commit)?;

        let mut added_nodes = Vec::new();
        let mut removed_nodes = Vec::new();
        let mut modified_nodes = Vec::new();

        for (id, &to_lsn) in &to_state.nodes {
            match from_state.nodes.get(id) {
                None => {
                    let node = self
                        .nodes_by_lsn
                        .get(&to_lsn)
                        .ok_or(YoonError::MissingFrameLsn(to_lsn))?;
                    added_nodes.push(node.clone());
                }
                Some(&from_lsn) if from_lsn != to_lsn => {
                    let before = self
                        .nodes_by_lsn
                        .get(&from_lsn)
                        .ok_or(YoonError::MissingFrameLsn(from_lsn))?;
                    let after = self
                        .nodes_by_lsn
                        .get(&to_lsn)
                        .ok_or(YoonError::MissingFrameLsn(to_lsn))?;
                    modified_nodes.push(NodeModification {
                        node_id: id.clone(),
                        before: before.clone(),
                        after: after.clone(),
                    });
                }
                Some(_) => {}
            }
        }

        for (id, &from_lsn) in &from_state.nodes {
            if !to_state.nodes.contains_key(id) {
                let node = self
                    .nodes_by_lsn
                    .get(&from_lsn)
                    .ok_or(YoonError::MissingFrameLsn(from_lsn))?;
                removed_nodes.push(node.clone());
            }
        }

        let mut added_edges = Vec::new();
        let mut removed_edges = Vec::new();

        for (id, &to_lsn) in &to_state.edges {
            if from_state.edges.get(id) != Some(&to_lsn) {
                let edge = self
                    .edges_by_lsn
                    .get(&to_lsn)
                    .ok_or(YoonError::MissingFrameLsn(to_lsn))?;
                added_edges.push(edge.clone());
            }
        }

        for (id, &from_lsn) in &from_state.edges {
            if to_state.edges.get(id) != Some(&from_lsn) {
                let edge = self
                    .edges_by_lsn
                    .get(&from_lsn)
                    .ok_or(YoonError::MissingFrameLsn(from_lsn))?;
                removed_edges.push(edge.clone());
            }
        }

        Ok(SnapshotDiff {
            from_commit,
            to_commit,
            added_nodes,
            removed_nodes,
            modified_nodes,
            added_edges,
            removed_edges,
        })
    }

    fn resolve_lsn_state(&self, target_commit_id: u64) -> Result<LsnState> {
        let mut chain = Vec::new();
        let mut cursor = Some(target_commit_id);

        while let Some(cid) = cursor {
            let rec = self
                .commits
                .get(&cid)
                .ok_or(YoonError::CommitNotFound(cid))?;
            chain.push(rec);
            cursor = rec.parent_id;
        }
        chain.reverse();

        let mut nodes = BTreeMap::new();
        let mut edges = BTreeMap::new();

        for rec in chain {
            for op in &rec.ops {
                match op {
                    CommitOp::UpsertNode { node_id, lsn } => {
                        nodes.insert(node_id.clone(), *lsn);
                    }
                    CommitOp::DeleteNode { node_id } => {
                        nodes.remove(node_id);
                    }
                    CommitOp::UpsertEdge { edge_id, lsn } => {
                        edges.insert(edge_id.clone(), *lsn);
                    }
                    CommitOp::DeleteEdge { edge_id } => {
                        edges.remove(edge_id);
                    }
                }
            }
        }

        Ok(LsnState { nodes, edges })
    }
}

pub fn format_node_for_embedding(node: &Node) -> String {
    if node.tags.is_empty() {
        format!("[{}] {}\n{}", node.project, node.title, node.content)
    } else {
        format!(
            "[{}] {}\nTags: {}\n{}",
            node.project,
            node.title,
            node.tags.join(", "),
            node.content
        )
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}