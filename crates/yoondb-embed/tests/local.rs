//! 내장 모델. 모델 파일이 필요하므로 따로 실행한다:
//! `YOONDB_MODEL_DIR=<폴더> cargo test -p yoondb-embed --features local -- --ignored`
#![cfg(feature = "local")]

use std::path::PathBuf;

use yoondb_embed::{EmbeddingProvider, LocalEmbedder};

fn model() -> LocalEmbedder {
    let dir = std::env::var("YOONDB_MODEL_DIR").expect("set YOONDB_MODEL_DIR");
    LocalEmbedder::load(&PathBuf::from(dir)).unwrap()
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
#[ignore = "needs the model files"]
fn matches_the_reference_implementation() {
    let v = model().embed_query("맥 올라마 주소가 뭐였지").unwrap();
    assert_eq!(v.len(), 384);
    // 기준값: Python onnxruntime으로 같은 파일을 실행한 결과.
    for (got, want) in v.iter().zip([0.1174, -0.0758, -0.0539]) {
        assert!((got - want).abs() < 1e-3, "{got} != {want}");
    }
    assert!((dot(&v, &v) - 1.0).abs() < 1e-4);
}

#[test]
#[ignore = "needs the model files"]
fn finds_the_right_entry_without_any_shared_word() {
    let m = model();
    let entries = ["구매 후 7일 이내에는 환불된다".to_string(), "서버는 5300 포트에서 실행한다".to_string()];
    let stored = m.embed_batch(&entries).unwrap();
    let q = m.embed_query("돈 돌려받을 수 있어?").unwrap();
    assert!(dot(&q, &stored[0]) > dot(&q, &stored[1]) + 0.05);
}

#[test]
#[ignore = "needs the model files"]
fn accepts_empty_and_very_long_text() {
    let texts = [String::new(), "긴 문장이다. ".repeat(5000)];
    for v in model().embed_batch(&texts).unwrap() {
        assert!(v.iter().all(|x| x.is_finite()));
    }
}

#[test]
fn missing_files_are_reported_with_the_path() {
    let err = LocalEmbedder::load(&PathBuf::from("no-such-dir")).unwrap_err().to_string();
    assert!(err.contains("no-such-dir") && err.contains("install-model"), "{err}");
}
