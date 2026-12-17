use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::error::{Result, YoonError};
use crate::frame::{FrameHeader, FrameRecord, FrameType, FRAME_HEADER_SIZE};
use crate::superblock::{Superblock, DATA_START_OFFSET, SUPERBLOCK_SIZE};

const LOCK_RETRY_COUNT: usize = 150;
const LOCK_RETRY_SLEEP_MS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitReceipt {
    pub generation: u64,
    pub last_lsn: u64,
    pub valid_file_len: u64,
    pub head_commit_off: u64,
}

pub struct YoonStore {
    file: File,
    superblock: Superblock,
    active_slot: usize, // 0 = Slot A (0x0000), 1 = Slot B (0x1000)
}

impl Drop for YoonStore {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl YoonStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;

        Self::acquire_exclusive_lock(&file)?;

        let file_len = file.metadata()?.len();
        if file_len == 0 {
            return Self::initialize_new(file);
        }

        let slot_a = Self::read_valid_slot(&mut file, 0, file_len);
        let slot_b = Self::read_valid_slot(&mut file, 1, file_len);

        let (active_slot, superblock) = match (slot_a, slot_b) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation {
                    (1, b)
                } else {
                    (0, a)
                }
            }
            (Some(a), None) => (0, a),
            (None, Some(b)) => (1, b),
            (None, None) => return Err(YoonError::CorruptedSuperblocks),
        };

        if file_len > superblock.valid_file_len {
            file.set_len(superblock.valid_file_len)?;
            file.sync_data()?;
        }

        Ok(Self {
            file,
            superblock,
            active_slot,
        })
    }

    pub fn open_read_only<P: AsRef<Path>>(path: P) -> Result<Self> {
        let mut file = OpenOptions::new().read(true).open(path)?;
        Self::acquire_shared_lock(&file)?;

        let file_len = file.metadata()?.len();
        let slot_a = Self::read_valid_slot(&mut file, 0, file_len);
        let slot_b = Self::read_valid_slot(&mut file, 1, file_len);

        let (active_slot, superblock) = match (slot_a, slot_b) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation { (1, b) } else { (0, a) }
            }
            (Some(a), None) => (0, a),
            (None, Some(b)) => (1, b),
            (None, None) => return Err(YoonError::CorruptedSuperblocks),
        };

        Ok(Self {
            file,
            superblock,
            active_slot,
        })
    }

    fn acquire_exclusive_lock(file: &File) -> Result<()> {
        for attempt in 0..LOCK_RETRY_COUNT {
            match fs2::FileExt::try_lock_exclusive(file) {
                Ok(()) => return Ok(()),
                Err(_) if attempt + 1 < LOCK_RETRY_COUNT => {
                    thread::sleep(Duration::from_millis(LOCK_RETRY_SLEEP_MS));
                }
                Err(_) => return Err(YoonError::LockBusy),
            }
        }
        Err(YoonError::LockBusy)
    }

    fn acquire_shared_lock(file: &File) -> Result<()> {
        for attempt in 0..LOCK_RETRY_COUNT {
            match fs2::FileExt::try_lock_shared(file) {
                Ok(()) => return Ok(()),
                Err(_) if attempt + 1 < LOCK_RETRY_COUNT => {
                    thread::sleep(Duration::from_millis(LOCK_RETRY_SLEEP_MS));
                }
                Err(_) => return Err(YoonError::LockBusy),
            }
        }
        Err(YoonError::LockBusy)
    }

    fn initialize_new(mut file: File) -> Result<Self> {
        let sb_a = Superblock::initial(1);
        let sb_b = Superblock::initial(0);

        file.seek(SeekFrom::Start(0))?;
        file.write_all(&sb_a.encode())?;
        file.write_all(&sb_b.encode())?;
        file.sync_all()?;

        Ok(Self {
            file,
            superblock: sb_a,
            active_slot: 0,
        })
    }

    fn read_valid_slot(file: &mut File, slot: usize, file_len: u64) -> Option<Superblock> {
        let offset = (slot * SUPERBLOCK_SIZE) as u64;
        if file_len < offset + SUPERBLOCK_SIZE as u64 {
            return None;
        }
        let mut buf = [0u8; SUPERBLOCK_SIZE];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buf).ok()?;

        let sb = Superblock::decode(&buf).ok()?;
        if sb.valid_file_len < DATA_START_OFFSET || sb.valid_file_len > file_len {
            return None;
        }
        Some(sb)
    }

    pub fn superblock(&self) -> Superblock {
        self.superblock
    }

    pub fn active_slot(&self) -> usize {
        self.active_slot
    }

    pub fn append_batch(&mut self, frames: &[(FrameType, &[u8])]) -> Result<CommitReceipt> {
        if frames.is_empty() {
            return Ok(CommitReceipt {
                generation: self.superblock.generation,
                last_lsn: self.superblock.last_lsn,
                valid_file_len: self.superblock.valid_file_len,
                head_commit_off: self.superblock.head_commit_off,
            });
        }

        let mut cursor = self.superblock.valid_file_len;
        let mut next_lsn = self.superblock.last_lsn;
        let mut next_head_commit_off = self.superblock.head_commit_off;
        let mut next_checkpoint_off = self.superblock.checkpoint_off;

        self.file.seek(SeekFrom::Start(cursor))?;

        for &(frame_type, payload) in frames {
            next_lsn += 1;
            let frame_off = cursor;
            let header = FrameHeader::encode(frame_type, 0, next_lsn, payload)?;
            self.file.write_all(&header)?;
            self.file.write_all(payload)?;

            match frame_type {
                FrameType::Commit => next_head_commit_off = frame_off,
                FrameType::Checkpoint => next_checkpoint_off = frame_off,
                _ => {}
            }

            cursor += (FRAME_HEADER_SIZE + payload.len()) as u64;
        }

        self.file.sync_data()?;

        let next_sb = Superblock {
            format_version: self.superblock.format_version,
            flags: self.superblock.flags,
            generation: self.superblock.generation + 1,
            head_commit_off: next_head_commit_off,
            checkpoint_off: next_checkpoint_off,
            valid_file_len: cursor,
            last_lsn: next_lsn,
        };

        let next_slot = 1 - self.active_slot;
        let slot_offset = (next_slot * SUPERBLOCK_SIZE) as u64;

        self.file.seek(SeekFrom::Start(slot_offset))?;
        self.file.write_all(&next_sb.encode())?;

        self.file.sync_data()?;

        self.superblock = next_sb;
        self.active_slot = next_slot;

        Ok(CommitReceipt {
            generation: next_sb.generation,
            last_lsn: next_sb.last_lsn,
            valid_file_len: next_sb.valid_file_len,
            head_commit_off: next_sb.head_commit_off,
        })
    }

    pub fn read_all_frames(&mut self) -> Result<Vec<FrameRecord>> {
        let mut cursor = DATA_START_OFFSET;
        let limit = self.superblock.valid_file_len;
        let mut records = Vec::new();

        self.file.seek(SeekFrom::Start(cursor))?;

        while cursor < limit {
            if cursor + FRAME_HEADER_SIZE as u64 > limit {
                return Err(YoonError::TruncatedFrame { offset: cursor });
            }

            let mut raw_header = [0u8; FRAME_HEADER_SIZE];
            self.file.read_exact(&mut raw_header)?;
            let header = FrameHeader::decode_header(&raw_header)?;

            let end = cursor + FRAME_HEADER_SIZE as u64 + header.payload_len as u64;
            if end > limit {
                return Err(YoonError::TruncatedFrame { offset: cursor });
            }

            let mut payload = vec![0u8; header.payload_len as usize];
            self.file.read_exact(&mut payload)?;
            header.verify_payload(&raw_header, &payload)?;

            records.push(FrameRecord {
                offset: cursor,
                header,
                payload,
            });
            cursor = end;
        }

        Ok(records)
    }
}