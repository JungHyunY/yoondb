pub mod audit;
pub mod capsule;
pub mod compiler;
pub mod engine;
pub mod error;
pub mod frame;
pub mod model;
pub mod proposal;
pub mod repair;
pub mod search;
pub mod store;
pub mod superblock;
pub mod vector;

pub use audit::{
    default_audit_log_path, default_lock_path, effective_node_status, format_unix_secs_rfc3339,
    is_node_archived, preserve_creation_metadata, read_audit_file, rfc3339_utc_now,
    sanitize_actor_id, stamp_archive_metadata, stamp_restore_metadata, ActorContext, ActorType,
    AuditLogger, AuditRecord, MAX_ACTOR_ID_LEN, NODE_STATUS_ACTIVE, NODE_STATUS_ARCHIVED, NODE_STATUS_PROPOSED,
};
pub use capsule::{render_diff_capsule, render_snapshot_capsule};
pub use compiler::{
    compile_context_from_state, estimate_tokens, fnv1a_64_hex, node_priority, CompileFormat, CompileProfile,
    CompileRequest, CompileStats, CompiledContext, ExplainDecision, ExplainEntry, ExplainReason,
    DEFAULT_COMPACT_FORMAT,
};
pub use engine::{format_node_for_embedding, CompactOptions, CompactReport, YoonDb};
pub use error::{Result, YoonError};
pub use frame::{FrameHeader, FrameRecord, FrameType};
pub use model::{
    CommitOp, CommitRecord, Edge, EdgeType, EmbedStatus, Node, NodeModification, NodeStatus,
    NodeType, Snapshot, SnapshotDiff, TxMutation,
};
pub use proposal::{is_proposal, proposal_id, Proposal, ProposalOp, PROPOSAL_ID_PREFIX};
pub use repair::{repair_database, RepairReport};
pub use search::{tokenize, Fusion, QueryFilter, QueryIr, SearchHit};
pub use store::{CommitReceipt, CompactFrame, YoonStore};
pub use superblock::{Superblock, DATA_START_OFFSET, SB_FLAG_RETIRED, SUPERBLOCK_SIZE};
pub use vector::{dot_f32_f16, normalize_f32, normalize_to_f16, VectorPatch};