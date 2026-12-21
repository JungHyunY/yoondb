use thiserror::Error;

#[derive(Debug, Error)]
pub enum YoonError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("database file is locked by another writer")]
    LockBusy,

    #[error("invalid superblock magic")]
    InvalidMagic,

    #[error("unsupported format version: {0}")]
    UnsupportedVersion(u16),

    #[error("checksum mismatch: expected {expected:#010x}, got {actual:#010x}")]
    ChecksumMismatch { expected: u32, actual: u32 },

    #[error("both superblocks (A and B) are corrupted or unreadable")]
    CorruptedSuperblocks,

    #[error("unknown frame type: {0}")]
    UnknownFrameType(u8),

    #[error("truncated frame at offset {offset}")]
    TruncatedFrame { offset: u64 },

    #[error("payload too large: {size} bytes (max u32::MAX)")]
    PayloadTooLarge { size: usize },

    #[error("branch not found: {0}")]
    BranchNotFound(String),

    #[error("branch already exists: {0}")]
    BranchAlreadyExists(String),

    #[error("commit not found: {0}")]
    CommitNotFound(u64),

    #[error("referenced frame LSN not found: {0}")]
    MissingFrameLsn(u64),

    #[error("invalid vector patch payload: {0}")]
    InvalidVectorPatch(&'static str),

    #[error("database handle is read-only")]
    ReadOnly,

    #[error("compaction verification failed: {0}")]
    CompactionVerifyFailed(String),

    #[error("invalid query: {0}")]
    InvalidQuery(String),
}

pub type Result<T> = std::result::Result<T, YoonError>;