//! 제안: 승인 전의 쓰기를 활성 데이터와 분리해 보관한다.
//!
//! 제안은 별도 ID의 `Archived` 노드로 저장한다. 새 상태값이나 프레임을 만들지 않으므로
//! 이전 버전 리더도 파일을 그대로 열 수 있고, 활성 노드만 읽는 경로에는 처음부터 나타나지 않는다.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::ActorContext;
use crate::model::{EmbedStatus, Node, NodeStatus};

pub const PROPOSAL_ID_PREFIX: &str = "proposal:";
const METADATA_KEY: &str = "proposal";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOp {
    Upsert,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub op: ProposalOp,
    pub target_id: String,
    /// 제안 시점의 대상 버전. 승인할 때 대상이 그사이 바뀌었는지 확인하는 데 쓴다.
    pub base_updated_at_ms: Option<u64>,
    /// 승인하면 저장될 노드. 삭제 제안에서는 `None`.
    pub node: Option<Node>,
    #[serde(skip)]
    preview: Option<Node>,
}

/// 작성자를 ID에 넣어, 같은 대상에 대한 서로 다른 에이전트의 제안이 덮어써지지 않게 한다.
pub fn proposal_id(target_id: &str, actor_id: &str) -> String {
    format!("{PROPOSAL_ID_PREFIX}{target_id}:{actor_id}")
}

pub fn is_proposal(node: &Node) -> bool {
    node.id.starts_with(PROPOSAL_ID_PREFIX) && node.metadata.get(METADATA_KEY).is_some()
}

impl Proposal {
    pub fn upsert(node: Node, current: Option<&Node>) -> Self {
        Self {
            op: ProposalOp::Upsert,
            target_id: node.id.clone(),
            base_updated_at_ms: current.map(|n| n.updated_at_ms),
            preview: Some(node.clone()),
            node: Some(node),
        }
    }

    pub fn delete(current: &Node) -> Self {
        Self {
            op: ProposalOp::Delete,
            target_id: current.id.clone(),
            base_updated_at_ms: Some(current.updated_at_ms),
            preview: Some(current.clone()),
            node: None,
        }
    }

    pub fn from_node(node: &Node) -> Option<Self> {
        if !is_proposal(node) {
            return None;
        }
        serde_json::from_value(node.metadata.get(METADATA_KEY)?.clone()).ok()
    }

    /// 저장용 노드로 바꾼다. 제목과 본문은 검토 화면에서 그대로 읽히도록 대상의 것을 쓴다.
    pub fn into_node(self, actor: &ActorContext, ts_rfc3339: &str, updated_at_ms: u64) -> Node {
        let payload = serde_json::to_value(&self).unwrap_or(Value::Null);
        let shown = self.preview.or(self.node).expect("a proposal always has a preview");
        let mut node = Node {
            id: proposal_id(&self.target_id, &actor.actor_id),
            status: NodeStatus::Archived,
            metadata: json!({ METADATA_KEY: payload }),
            embed_status: EmbedStatus::Skipped,
            updated_at_ms,
            ..shown
        };
        actor.stamp_node_metadata(&mut node, ts_rfc3339);
        node
    }
}
