//! 대용량 스케일 측정 하네스. 기본 테스트 실행에서는 제외된다.
//!
//! ```bash
//! YOONDB_BENCH_NODES=100000 cargo test --release -p yoondb-core --test scale_bench -- --ignored --nocapture
//! ```

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use yoondb_core::{
    CompactOptions, CompileProfile, CompileRequest, EmbedStatus, Node, NodeStatus, NodeType, QueryIr, TxMutation,
    YoonDb,
};

const BATCH: usize = 1000;

fn bench_path() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("yoondb_scale_bench_{}.ydb", std::process::id()));
    let _ = fs::remove_file(&p);
    p
}

fn rule_node(i: usize, revision: usize) -> Node {
    Node {
        id: format!("rule-{i}"),
        node_type: [NodeType::Constraint, NodeType::Fact, NodeType::Fact][i % 3],
        status: NodeStatus::Active,
        project: format!("proj-{}", i % 10),
        title: format!("cacheReadTier rule {i} 결제 승인 정책"),
        content: format!(
            "Revision {revision}. Store timestamps as UTC ISO-8601 only. \
             SELECT id FROM cache_tbl_{i} must be classified read_only. \
             캐시 조회는 쓰기 작업으로 표시하지 않는다. 승인 금액 한도는 {} 원이다.",
            i * 7
        ),
        tags: vec![format!("tag-{}", i % 50), "cache".to_string()],
        metadata: serde_json::json!({}),
        embed_status: EmbedStatus::Skipped,
        updated_at_ms: (i + revision) as u64,
    }
}

fn time_ms<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let started = Instant::now();
    let out = f();
    (out, started.elapsed().as_secs_f64() * 1000.0)
}

#[test]
#[ignore = "scale measurement, run explicitly with --ignored"]
fn measure_open_query_compile_at_scale() {
    let live: usize = std::env::var("YOONDB_BENCH_NODES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20_000);
    let revisions: usize = std::env::var("YOONDB_BENCH_REVISIONS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);

    let path = bench_path();
    {
        let mut db = YoonDb::open(&path).unwrap();
        for revision in 0..revisions {
            for start in (0..live).step_by(BATCH) {
                let batch: Vec<TxMutation> = (start..(start + BATCH).min(live))
                    .map(|i| TxMutation::UpsertNode(rule_node(i, revision)))
                    .collect();
                db.commit("main", "bench", batch).unwrap();
            }
        }
    }

    let file_mb = fs::metadata(&path).unwrap().len() as f64 / (1024.0 * 1024.0);
    let (db, open_ms) = time_ms(|| YoonDb::open(&path).unwrap());

    let ir = QueryIr {
        lexical: Some("cacheReadTier 결제 승인".to_string()),
        ..QueryIr::default()
    };
    let (_, query_cold_ms) = time_ms(|| db.query(&ir).unwrap());
    let (hits, query_warm_ms) = time_ms(|| db.query(&ir).unwrap());

    let req = CompileRequest {
        profile: CompileProfile::Compact,
        project: Some("proj-3".to_string()),
        query: Some("cache rule".to_string()),
        ..CompileRequest::default()
    };
    let (_, compile_cold_ms) = time_ms(|| db.compile_context(&req).unwrap());
    let (_, compile_warm_ms) = time_ms(|| db.compile_context(&req).unwrap());

    println!(
        "live_nodes={live} revisions={revisions} file_mb={file_mb:.1} open_ms={open_ms:.1} \
         query_cold_ms={query_cold_ms:.1} query_warm_ms={query_warm_ms:.1} \
         compile_cold_ms={compile_cold_ms:.1} compile_warm_ms={compile_warm_ms:.1} hits={}",
        hits.len()
    );

    drop(db);

    // 이력 축약 컴팩션 전후의 파일 크기와 기동 시간 비교
    let mut db = YoonDb::open(&path).unwrap();
    let (report, compact_ms) =
        time_ms(|| db.compact(&CompactOptions { drop_history: true }).unwrap());
    drop(db);
    let (db, reopen_ms) = time_ms(|| YoonDb::open(&path).unwrap());
    println!(
        "compact_drop_history: compact_ms={compact_ms:.1} file_mb={:.1}->{:.1} open_ms={open_ms:.1}->{reopen_ms:.1}",
        report.bytes_before as f64 / (1024.0 * 1024.0),
        report.bytes_after as f64 / (1024.0 * 1024.0),
    );

    drop(db);
    let _ = fs::remove_file(&path);
}
