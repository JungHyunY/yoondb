//! 손상된 `.ydb` 파일을 마지막 정상 지점까지 되살린다.
//!
//! 일반 오픈은 유효 범위 안에 손상 프레임이 하나라도 있으면 실패한다 (조용히 데이터를 버리지 않기 위해).
//! 복구는 명시적 명령으로만 수행하며, 손상 지점 이후는 잘라내고 슈퍼블록을 다시 쓴다.

use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Result, YoonError};
use crate::frame::{FrameHeader, FrameType, FRAME_HEADER_SIZE};
use crate::superblock::{Superblock, DATA_START_OFFSET, FORMAT_VERSION, SUPERBLOCK_SIZE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairReport {
    /// true면 손상이 없어 파일을 전혀 수정하지 않았다.
    pub was_clean: bool,
    pub backup_written: bool,
    pub superblocks_rebuilt: bool,
    pub frames_kept: usize,
    pub commits_kept: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub last_lsn: u64,
    pub head_commit_id: Option<u64>,
}

struct ScannedFrame {
    offset: u64,
    end: u64,
    frame_type: FrameType,
    lsn: u64,
}

/// `path`를 검사하고 손상이 있으면 정상 프레임 접두부만 남긴다.
///
/// 손상이 있을 때만 `backup_path`에 원본 전체를 먼저 복사한다. 다른 프로세스가 열고 있으면
/// `LockBusy`로 거부한다.
pub fn repair_database(path: &Path, backup_path: Option<&Path>) -> Result<RepairReport> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| YoonError::LockBusy)?;
    let outcome = repair_locked(&mut file, backup_path);
    let _ = fs2::FileExt::unlock(&file);
    outcome
}

fn repair_locked(file: &mut File, backup_path: Option<&Path>) -> Result<RepairReport> {
    let file_len = file.metadata()?.len();
    let slots = [read_slot(file, 0, file_len), read_slot(file, 1, file_len)];
    let best = slots
        .iter()
        .flatten()
        .max_by_key(|sb| sb.generation)
        .copied();

    // 슈퍼블록이 살아 있으면 확정된 범위까지만 신뢰한다. 둘 다 죽었으면 파일 전체를 훑는다.
    let scan_limit = best.map_or(file_len, |sb| sb.valid_file_len);
    let (mut frames, scan_was_complete) = scan_valid_prefix(file, scan_limit)?;

    if let (Some(sb), true) = (best, scan_was_complete) {
        return Ok(RepairReport {
            was_clean: true,
            backup_written: false,
            superblocks_rebuilt: false,
            frames_kept: frames.len(),
            commits_kept: count_commits(&frames),
            bytes_before: file_len,
            bytes_after: file_len,
            last_lsn: sb.last_lsn,
            head_commit_id: last_commit_lsn(&frames),
        });
    }

    // 커밋 프레임이 뒤따르지 않는 노드/엣지 꼬리는 어떤 커밋에도 속하지 못하므로 버린다.
    while frames
        .last()
        .is_some_and(|f| matches!(f.frame_type, FrameType::Node | FrameType::Edge))
    {
        frames.pop();
    }

    let backup_written = match backup_path {
        Some(dest) => {
            copy_whole_file(file, dest)?;
            true
        }
        None => false,
    };

    let cut = frames.last().map_or(DATA_START_OFFSET, |f| f.end);
    let last_lsn = frames.last().map_or(0, |f| f.lsn);
    let head_commit_off = frames
        .iter()
        .rev()
        .find(|f| f.frame_type == FrameType::Commit)
        .map_or(0, |f| f.offset);
    let checkpoint_off = frames
        .iter()
        .rev()
        .find(|f| f.frame_type == FrameType::Checkpoint)
        .map_or(0, |f| f.offset);
    let base_generation = slots.iter().flatten().map(|sb| sb.generation).max().unwrap_or(0);

    let active = Superblock {
        format_version: FORMAT_VERSION,
        flags: 0,
        generation: base_generation + 2,
        head_commit_off,
        checkpoint_off,
        valid_file_len: cut,
        last_lsn,
    };
    let standby = Superblock {
        generation: base_generation + 1,
        ..active
    };

    file.set_len(cut.max(DATA_START_OFFSET))?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&active.encode())?;
    file.write_all(&standby.encode())?;
    file.sync_all()?;

    Ok(RepairReport {
        was_clean: false,
        backup_written,
        superblocks_rebuilt: best.is_none(),
        frames_kept: frames.len(),
        commits_kept: count_commits(&frames),
        bytes_before: file_len,
        bytes_after: cut,
        last_lsn,
        head_commit_id: last_commit_lsn(&frames),
    })
}

fn count_commits(frames: &[ScannedFrame]) -> usize {
    frames
        .iter()
        .filter(|f| f.frame_type == FrameType::Commit)
        .count()
}

fn last_commit_lsn(frames: &[ScannedFrame]) -> Option<u64> {
    frames
        .iter()
        .rev()
        .find(|f| f.frame_type == FrameType::Commit)
        .map(|f| f.lsn)
}

fn read_slot(file: &mut File, slot: usize, file_len: u64) -> Option<Superblock> {
    let offset = (slot * SUPERBLOCK_SIZE) as u64;
    if file_len < offset + SUPERBLOCK_SIZE as u64 {
        return None;
    }
    let mut buf = [0u8; SUPERBLOCK_SIZE];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut buf).ok()?;
    let sb = Superblock::decode(&buf).ok()?;
    (sb.valid_file_len >= DATA_START_OFFSET && sb.valid_file_len <= file_len).then_some(sb)
}

/// `limit`까지 프레임을 순서대로 검증하고, 처음 손상 지점 직전까지의 프레임을 돌려준다.
/// 두 번째 값은 `limit`까지 손상 없이 정확히 도달했는지 여부다.
fn scan_valid_prefix(file: &mut File, limit: u64) -> Result<(Vec<ScannedFrame>, bool)> {
    let mut frames = Vec::new();
    if limit <= DATA_START_OFFSET {
        return Ok((frames, limit == DATA_START_OFFSET));
    }

    file.seek(SeekFrom::Start(DATA_START_OFFSET))?;
    let mut reader = BufReader::new(&mut *file);
    let mut cursor = DATA_START_OFFSET;
    let mut prev_lsn = 0u64;

    while cursor < limit {
        if cursor + FRAME_HEADER_SIZE as u64 > limit {
            return Ok((frames, false));
        }
        let mut raw_header = [0u8; FRAME_HEADER_SIZE];
        reader.read_exact(&mut raw_header)?;
        let Ok(header) = FrameHeader::decode_header(&raw_header) else {
            return Ok((frames, false));
        };

        let end = cursor + FRAME_HEADER_SIZE as u64 + header.payload_len as u64;
        if end > limit || header.lsn <= prev_lsn {
            return Ok((frames, false));
        }

        let mut payload = vec![0u8; header.payload_len as usize];
        reader.read_exact(&mut payload)?;
        if header.verify_payload(&raw_header, &payload).is_err() {
            return Ok((frames, false));
        }

        frames.push(ScannedFrame {
            offset: cursor,
            end,
            frame_type: header.frame_type,
            lsn: header.lsn,
        });
        prev_lsn = header.lsn;
        cursor = end;
    }

    Ok((frames, true))
}

/// 잠금을 쥔 핸들로 직접 복사한다. Windows에서는 잠긴 파일을 다른 핸들로 읽을 수 없다.
fn copy_whole_file(file: &mut File, dest: &Path) -> Result<()> {
    let mut out = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dest)?;
    file.seek(SeekFrom::Start(0))?;
    io::copy(file, &mut out)?;
    out.sync_all()?;
    Ok(())
}
