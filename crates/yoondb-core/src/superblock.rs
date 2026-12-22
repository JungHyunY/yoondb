use crate::error::{Result, YoonError};

pub const SUPERBLOCK_SIZE: usize = 4096;
pub const DATA_START_OFFSET: u64 = (SUPERBLOCK_SIZE * 2) as u64; // 0x2000
pub const MAGIC: [u8; 8] = *b"YDB1\0\0\0\0";
pub const FORMAT_VERSION: u16 = 1;

/// 컴팩션으로 교체되어 더 이상 경로에 연결되지 않은 파일임을 표시한다.
/// 교체 이전에 핸들을 열고 잠금을 기다리던 쓰기 프로세스가 이 플래그를 보고 경로를 다시 연다.
pub const SB_FLAG_RETIRED: u16 = 0x0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Superblock {
    pub format_version: u16,
    pub flags: u16,
    pub generation: u64,
    pub head_commit_off: u64,
    pub checkpoint_off: u64,
    pub valid_file_len: u64,
    pub last_lsn: u64,
}

impl Superblock {
    pub fn initial(generation: u64) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            flags: 0,
            generation,
            head_commit_off: 0,
            checkpoint_off: 0,
            valid_file_len: DATA_START_OFFSET,
            last_lsn: 0,
        }
    }

    pub fn encode(&self) -> [u8; SUPERBLOCK_SIZE] {
        let mut buf = [0u8; SUPERBLOCK_SIZE];
        buf[0..8].copy_from_slice(&MAGIC);
        buf[8..10].copy_from_slice(&self.format_version.to_le_bytes());
        buf[10..12].copy_from_slice(&self.flags.to_le_bytes());
        // 12..16 reserved (0)
        buf[16..24].copy_from_slice(&self.generation.to_le_bytes());
        buf[24..32].copy_from_slice(&self.head_commit_off.to_le_bytes());
        buf[32..40].copy_from_slice(&self.checkpoint_off.to_le_bytes());
        buf[40..48].copy_from_slice(&self.valid_file_len.to_le_bytes());
        buf[48..56].copy_from_slice(&self.last_lsn.to_le_bytes());

        let checksum = crc32c::crc32c(&buf[0..SUPERBLOCK_SIZE - 4]);
        buf[SUPERBLOCK_SIZE - 4..SUPERBLOCK_SIZE].copy_from_slice(&checksum.to_le_bytes());
        buf
    }

    pub fn decode(buf: &[u8; SUPERBLOCK_SIZE]) -> Result<Self> {
        if buf[0..8] != MAGIC {
            return Err(YoonError::InvalidMagic);
        }

        let expected = u32::from_le_bytes(buf[SUPERBLOCK_SIZE - 4..SUPERBLOCK_SIZE].try_into().unwrap());
        let actual = crc32c::crc32c(&buf[0..SUPERBLOCK_SIZE - 4]);
        if expected != actual {
            return Err(YoonError::ChecksumMismatch { expected, actual });
        }

        let format_version = u16::from_le_bytes(buf[8..10].try_into().unwrap());
        if format_version != FORMAT_VERSION {
            return Err(YoonError::UnsupportedVersion(format_version));
        }

        Ok(Self {
            format_version,
            flags: u16::from_le_bytes(buf[10..12].try_into().unwrap()),
            generation: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            head_commit_off: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
            checkpoint_off: u64::from_le_bytes(buf[32..40].try_into().unwrap()),
            valid_file_len: u64::from_le_bytes(buf[40..48].try_into().unwrap()),
            last_lsn: u64::from_le_bytes(buf[48..56].try_into().unwrap()),
        })
    }
}