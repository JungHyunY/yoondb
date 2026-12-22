use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::error::{Result, YoonError};
use crate::frame::{FrameHeader, FrameRecord, FrameType, FRAME_HEADER_SIZE};
use crate::superblock::{Superblock, DATA_START_OFFSET, SB_FLAG_RETIRED, SUPERBLOCK_SIZE};

const LOCK_RETRY_COUNT: usize = 150;
const LOCK_RETRY_SLEEP_MS: u64 = 10;
const RETIRED_REOPEN_LIMIT: usize = 8;
const COMPACT_TMP_SUFFIX: &str = ".compact-tmp";

/// 컴팩션 결과 파일에 기록할 프레임. LSN은 원본 값을 그대로 유지한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactFrame {
    pub frame_type: FrameType,
    pub flags: u8,
    pub lsn: u64,
    pub payload: Vec<u8>,
}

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
    path: PathBuf,
    read_only: bool,
}

impl Drop for YoonStore {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

impl YoonStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        for _ in 0..RETIRED_REOPEN_LIMIT {
            let store = Self::open_once(path)?;
            if !store.is_retired() {
                return Ok(store);
            }
        }
        Err(YoonError::LockBusy)
    }

    pub fn open_read_only<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        for _ in 0..RETIRED_REOPEN_LIMIT {
            let store = Self::open_read_only_once(path)?;
            if !store.is_retired() {
                return Ok(store);
            }
        }
        Err(YoonError::LockBusy)
    }

    fn is_retired(&self) -> bool {
        self.superblock.flags & SB_FLAG_RETIRED != 0
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn open_once(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;

        Self::acquire_exclusive_lock(&file)?;

        let file_len = file.metadata()?.len();
        if file_len == 0 {
            return Self::initialize_new(file, path);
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
            path: path.to_path_buf(),
            read_only: false,
        })
    }

    fn open_read_only_once(path: &Path) -> Result<Self> {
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
            path: path.to_path_buf(),
            read_only: true,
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

    fn initialize_new(mut file: File, path: &Path) -> Result<Self> {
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
            path: path.to_path_buf(),
            read_only: false,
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

    /// 확정된 범위(`valid_file_len`)까지를 `dest`로 복사한다.
    /// 잠금을 쥔 자기 핸들로 읽는다. Windows에서는 잠긴 파일을 다른 핸들로 읽을 수 없다.
    pub fn copy_to(&mut self, dest: &Path) -> Result<u64> {
        let mut out = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dest)?;
        self.file.seek(SeekFrom::Start(0))?;
        let copied = std::io::copy(
            &mut (&mut self.file).take(self.superblock.valid_file_len),
            &mut out,
        )?;
        out.sync_all()?;
        Ok(copied)
    }

    pub fn compact_tmp_path(&self) -> PathBuf {
        let mut os: OsString = self.path.clone().into_os_string();
        os.push(COMPACT_TMP_SUFFIX);
        PathBuf::from(os)
    }

    /// 선별된 프레임만 담은 새 파일을 임시 경로에 완전하게 기록하고 fsync한다.
    /// 원본 파일은 건드리지 않으므로 이 단계에서 중단되어도 원본은 그대로다.
    pub fn write_compacted_file(&self, frames: &[CompactFrame]) -> Result<PathBuf> {
        if self.read_only {
            return Err(YoonError::ReadOnly);
        }
        let tmp_path = self.compact_tmp_path();
        let mut tmp = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;

        tmp.seek(SeekFrom::Start(DATA_START_OFFSET))?;
        let mut cursor = DATA_START_OFFSET;
        let mut head_commit_off = 0u64;
        {
            let mut out = std::io::BufWriter::new(&mut tmp);
            for frame in frames {
                let header =
                    FrameHeader::encode(frame.frame_type, frame.flags, frame.lsn, &frame.payload)?;
                out.write_all(&header)?;
                out.write_all(&frame.payload)?;
                if frame.frame_type == FrameType::Commit {
                    head_commit_off = cursor;
                }
                cursor += (FRAME_HEADER_SIZE + frame.payload.len()) as u64;
            }
            out.flush()?;
        }

        // 두 슬롯 모두 같은 데이터를 가리키며, 세대는 원본보다 커서 항상 단조 증가한다.
        let active = Superblock {
            format_version: self.superblock.format_version,
            flags: 0,
            generation: self.superblock.generation + 2,
            head_commit_off,
            checkpoint_off: 0,
            valid_file_len: cursor,
            last_lsn: self.superblock.last_lsn,
        };
        let standby = Superblock {
            generation: self.superblock.generation + 1,
            ..active
        };
        tmp.seek(SeekFrom::Start(0))?;
        tmp.write_all(&active.encode())?;
        tmp.write_all(&standby.encode())?;
        tmp.sync_all()?;
        Ok(tmp_path)
    }

    /// 검증이 끝난 임시 파일을 원본 경로로 원자적으로 교체하고 이 핸들을 새 파일로 전환한다.
    /// 교체 전 과정에서 원본 배타 잠금을 유지하고, 교체된 옛 파일에는 은퇴 플래그를 남긴다.
    pub fn swap_in_compacted_file(&mut self, tmp_path: &Path) -> Result<()> {
        if self.read_only {
            return Err(YoonError::ReadOnly);
        }
        let mut fresh = OpenOptions::new().read(true).write(true).open(tmp_path)?;
        Self::acquire_exclusive_lock(&fresh)?;

        std::fs::rename(tmp_path, &self.path)?;
        sync_parent_dir(&self.path);

        let retired = Superblock {
            flags: self.superblock.flags | SB_FLAG_RETIRED,
            generation: self.superblock.generation + 1,
            ..self.superblock
        };
        let retired_slot = 1 - self.active_slot;
        // 은퇴 표시는 최선 노력이다. 실패해도 새 파일은 이미 완전하고 내구적이다.
        let _ = self
            .file
            .seek(SeekFrom::Start((retired_slot * SUPERBLOCK_SIZE) as u64))
            .and_then(|_| self.file.write_all(&retired.encode()))
            .and_then(|_| self.file.sync_data());

        let file_len = fresh.metadata()?.len();
        let superblock =
            Self::read_valid_slot(&mut fresh, 0, file_len).ok_or(YoonError::CorruptedSuperblocks)?;

        let old = std::mem::replace(&mut self.file, fresh);
        let _ = fs2::FileExt::unlock(&old);
        drop(old);

        self.superblock = superblock;
        self.active_slot = 0;
        Ok(())
    }

    pub fn append_batch(&mut self, frames: &[(FrameType, &[u8])]) -> Result<CommitReceipt> {
        if self.read_only {
            return Err(YoonError::ReadOnly);
        }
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

/// 이름 변경의 내구성을 위해 상위 디렉터리를 fsync한다 (유닉스 전용, Windows는 해당 없음).
fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}
