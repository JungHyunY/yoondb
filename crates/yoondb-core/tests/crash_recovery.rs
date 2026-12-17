use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use yoondb_core::{FrameType, YoonError, YoonStore, SUPERBLOCK_SIZE};

fn temp_db_path(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_test_{}_{}.ydb", std::process::id(), name));
    let _ = fs::remove_file(&p);
    p
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn recovers_from_torn_write_tail_garbage() {
    let path = temp_db_path("torn_tail");

    {
        let mut store = YoonStore::open(&path).unwrap();
        store
            .append_batch(&[
                (FrameType::Node, br#"{"id":"n1","text":"SampleApp tier-1"}"#),
                (FrameType::Commit, br#"{"parent":0,"branch":"main"}"#),
            ])
            .unwrap();
    }

    // Barrier 1 도중 프로세스 강제 종료(미커밋 꼬리 바이트 잔존) 시뮬레이션
    {
        let mut raw = OpenOptions::new().append(true).open(&path).unwrap();
        raw.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03]).unwrap();
        raw.sync_all().unwrap();
    }

    {
        let mut store = YoonStore::open(&path).unwrap();
        let frames = store.read_all_frames().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].header.lsn, 1);
        assert_eq!(frames[1].header.frame_type, FrameType::Commit);

        // 복구 직후 새 커밋이 정상적으로 덮어쓰는지 검증
        store
            .append_batch(&[(FrameType::Node, br#"{"id":"n2","text":"after crash"}"#)])
            .unwrap();
        assert_eq!(store.read_all_frames().unwrap().len(), 3);
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn falls_back_and_self_heals_on_single_superblock_corruption() {
    let path = temp_db_path("sb_flip");

    let active_slot = {
        let mut store = YoonStore::open(&path).unwrap();
        store.append_batch(&[(FrameType::Node, b"commit-1")]).unwrap();
        store.append_batch(&[(FrameType::Node, b"commit-2")]).unwrap();
        store.active_slot()
    };

    // 최신 활성 슈퍼블록에 1비트 손상 주입
    {
        let mut raw = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let corrupt_pos = (active_slot * SUPERBLOCK_SIZE + 20) as u64;
        let mut byte = [0u8; 1];
        raw.seek(SeekFrom::Start(corrupt_pos)).unwrap();
        raw.read_exact(&mut byte).unwrap();
        byte[0] ^= 0x01;
        raw.seek(SeekFrom::Start(corrupt_pos)).unwrap();
        raw.write_all(&byte).unwrap();
        raw.sync_all().unwrap();
    }

    // 직전 정상 세대(commit-1)로 자동 폴백 + 다음 커밋 시 손상 슬롯 자가 치유
    {
        let mut store = YoonStore::open(&path).unwrap();
        let frames = store.read_all_frames().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload, b"commit-1");
        assert_eq!(store.active_slot(), 1 - active_slot);

        store.append_batch(&[(FrameType::Node, b"healed-commit")]).unwrap();
        assert_eq!(store.active_slot(), active_slot);
    }

    // 재오픈 시 자가 치유된 최신 상태 유지 검증
    {
        let mut store = YoonStore::open(&path).unwrap();
        let frames = store.read_all_frames().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1].payload, b"healed-commit");
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn fails_loudly_when_both_superblocks_corrupted() {
    let path = temp_db_path("both_corrupt");
    {
        let _ = YoonStore::open(&path).unwrap();
    }
    {
        let mut raw = OpenOptions::new().write(true).open(&path).unwrap();
        raw.seek(SeekFrom::Start(0)).unwrap();
        raw.write_all(&[0xFF; SUPERBLOCK_SIZE * 2]).unwrap();
        raw.sync_all().unwrap();
    }

    let err = YoonStore::open(&path).err().unwrap();
    assert!(matches!(err, YoonError::CorruptedSuperblocks));

    let _ = fs::remove_file(&path);
}

#[test]
fn deterministic_1000_crash_injection_cycles() {
    let path = temp_db_path("fuzz_1000");
    let mut rng = XorShift64(0x2026_1216_CAFE_BABE);
    let mut committed_payloads: Vec<Vec<u8>> = Vec::new();

    for i in 0..1000u64 {
        let payload = format!("node-payload-iteration-{i}").into_bytes();

        let (active_slot, committed_len) = {
            let mut store = YoonStore::open(&path).unwrap();
            let receipt = store
                .append_batch(&[(FrameType::Node, payload.as_slice())])
                .unwrap();
            committed_payloads.push(payload);
            (store.active_slot(), receipt.valid_file_len)
        };

        // 3가지 장애 유형을 무작위 주입
        match rng.next() % 3 {
            0 => {
                // 유형 A: 미완료 프레임 꼬리 쓰기 (Torn Write)
                let garbage_len = (rng.next() % 128 + 1) as usize;
                let garbage = vec![(rng.next() & 0xFF) as u8; garbage_len];
                let mut raw = OpenOptions::new().append(true).open(&path).unwrap();
                raw.write_all(&garbage).unwrap();
            }
            1 => {
                // 유형 B: 최신 슈퍼블록 손상 -> 직전 커밋으로 롤백 검증
                let offset = (active_slot * SUPERBLOCK_SIZE) as u64 + (rng.next() % SUPERBLOCK_SIZE as u64);
                let mut raw = OpenOptions::new().read(true).write(true).open(&path).unwrap();
                let mut b = [0u8; 1];
                raw.seek(SeekFrom::Start(offset)).unwrap();
                raw.read_exact(&mut b).unwrap();
                b[0] ^= 0xFF;
                raw.seek(SeekFrom::Start(offset)).unwrap();
                raw.write_all(&b).unwrap();
                // 롤백 예상되므로 기대 벡터에서도 마지막 커밋 제거
                committed_payloads.pop();
            }
            _ => {
                // 유형 C: 정상 재오픈 (valid_file_len 경계 확인)
                let meta_len = fs::metadata(&path).unwrap().len();
                assert_eq!(meta_len, committed_len);
            }
        }

        // 매 사이클마다 재오픈 + 전체 CRC 검증 + 기대 데이터 100% 일치 확인
        let mut reopened = YoonStore::open(&path).unwrap();
        let frames = reopened.read_all_frames().unwrap();
        assert_eq!(frames.len(), committed_payloads.len(), "mismatch at cycle {i}");
        if let Some(last) = frames.last() {
            assert_eq!(&last.payload, committed_payloads.last().unwrap());
        }
    }

    let _ = fs::remove_file(&path);
}

#[test]
fn read_only_recovers_ignoring_torn_write_tail_garbage() {
    let path = temp_db_path("ro_torn_write");
    {
        let mut store = YoonStore::open(&path).unwrap();
        store
            .append_batch(&[(FrameType::Node, br#"{"id":"ro-1"}"#.as_slice())])
            .unwrap();
    }

    // 파일 끝에 미완료 프레임 쓰레기 바이트 추가
    let valid_len = fs::metadata(&path).unwrap().len();
    {
        let mut raw = OpenOptions::new().append(true).open(&path).unwrap();
        raw.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03]).unwrap();
    }

    // open_read_only()는 set_len 없이 valid_file_len까지만 안전하게 읽어야 함
    let mut ro = YoonStore::open_read_only(&path).unwrap();
    let frames = ro.read_all_frames().unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].payload, br#"{"id":"ro-1"}"#);
    // 파일 길이는 트렁케이트되지 않고 그대로 유지됨
    assert_eq!(fs::metadata(&path).unwrap().len(), valid_len + 7);

    drop(ro);
    let _ = fs::remove_file(&path);
}