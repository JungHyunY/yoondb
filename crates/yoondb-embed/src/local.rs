//! 프로세스 안에서 실행하는 임베딩 모델. 외부 서버도 설정도 필요 없고, 글이 PC 밖으로 나가지 않는다.
//!
//! KoEn-E5-Tiny(한국어·영어, int8, Apache-2.0)를 쓴다. 고른 근거는 `bench/embedding/RESULTS.md`에 있다.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use sha2::{Digest, Sha256};
use tokenizers::{Tokenizer, TruncationParams};

use crate::provider::{EmbedError, EmbedResult, EmbeddingProvider};

/// 벡터는 이 이름으로 저장된다. 모델 파일을 바꾸면 이름도 바꿔야 저장된 항목을 다시 임베딩한다.
const MODEL_ID: &str = "koen-e5-tiny-int8";
const MODEL_FILE: &str = "model.onnx";
const TOKENIZER_FILE: &str = "tokenizer.json";
const MAX_TOKENS: usize = 512;
const MAX_THREADS: usize = 4;
const SOURCE: &str = "https://huggingface.co/exp-models/dragonkue-KoEn-E5-Tiny/resolve/292c09c78c71a3f00ed56ee0d1ed9f0d39182fc9";
/// (원본 경로, 저장할 이름, SHA-256)
const FILES: [(&str, &str, &str); 2] = [
    (
        "onnx/model_qint8_arm64.onnx",
        MODEL_FILE,
        "d463c9b1c29f3202d510e2836265d60f9e6e6dd518c5930ba865700646489bd4",
    ),
    (
        "tokenizer.json",
        TOKENIZER_FILE,
        "a6dd38d692ac1caa6d5dbc195d92f1f978b5c74ec60e02ed15fdf04404742fe3",
    ),
];

fn local_err(e: impl fmt::Display) -> EmbedError {
    EmbedError::Local(e.to_string())
}

pub struct LocalEmbedder {
    tokenizer: Tokenizer,
    session: Mutex<Session>,
}

impl fmt::Debug for LocalEmbedder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(MODEL_ID)
    }
}

impl LocalEmbedder {
    /// 실행 파일 옆의 기본 모델 폴더.
    pub fn default_dir() -> Option<PathBuf> {
        Some(std::env::current_exe().ok()?.parent()?.join("models").join(MODEL_ID))
    }

    pub fn load(dir: &Path) -> EmbedResult<Self> {
        let model = dir.join(MODEL_FILE);
        if !model.is_file() {
            return Err(local_err(format!(
                "no embedding model in {} (run `yoondb install-model`)",
                dir.display()
            )));
        }
        let mut tokenizer = Tokenizer::from_file(dir.join(TOKENIZER_FILE)).map_err(local_err)?;
        tokenizer.with_padding(None);
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: MAX_TOKENS,
                ..Default::default()
            }))
            .map_err(local_err)?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(MAX_THREADS));
        let session = Session::builder()
            .and_then(|b| b.with_optimization_level(GraphOptimizationLevel::Level3))
            .and_then(|b| b.with_intra_threads(threads))
            .and_then(|b| b.commit_from_file(&model))
            .map_err(local_err)?;
        Ok(Self {
            tokenizer,
            session: Mutex::new(session),
        })
    }

    fn embed(&self, text: String) -> EmbedResult<Vec<f32>> {
        let encoding = self.tokenizer.encode(text, true).map_err(local_err)?;
        let ids: Vec<i64> = encoding.get_ids().iter().map(|&id| i64::from(id)).collect();
        let len = ids.len();
        let row = |values: Vec<i64>| Tensor::from_array(([1, len], values)).map_err(local_err);
        let inputs = ort::inputs![
            "input_ids" => row(ids)?,
            "attention_mask" => row(vec![1; len])?,
            "token_type_ids" => row(vec![0; len])?,
        ];
        // 글 하나마다 잠금을 풀어, 많은 항목을 저장하는 중에도 검색 질문이 끼어들 수 있게 한다.
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = session.run(inputs).map_err(local_err)?;
        let (shape, hidden) = outputs[0].try_extract_tensor::<f32>().map_err(local_err)?;
        let dims = shape.last().map_or(0, |&d| d as usize);
        if dims == 0 {
            return Err(local_err("the model returned no vector"));
        }
        Ok(mean_normalized(hidden, dims))
    }
}

fn mean_normalized(hidden: &[f32], dims: usize) -> Vec<f32> {
    let mut sum = vec![0f32; dims];
    for token in hidden.chunks_exact(dims) {
        sum.iter_mut().zip(token).for_each(|(s, x)| *s += x);
    }
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt().max(f32::EPSILON);
    sum.iter_mut().for_each(|x| *x /= norm);
    sum
}

/// 이 모델은 글과 질문 앞에 정해진 말을 붙여야 제 성능이 난다.
impl EmbeddingProvider for LocalEmbedder {
    fn model_id(&self) -> &str {
        MODEL_ID
    }

    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        texts.iter().map(|t| self.embed(format!("passage: {t}"))).collect()
    }

    fn embed_query(&self, text: &str) -> EmbedResult<Vec<f32>> {
        self.embed(format!("query: {text}"))
    }
}

impl EmbeddingProvider for Arc<LocalEmbedder> {
    fn model_id(&self) -> &str {
        self.as_ref().model_id()
    }

    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        self.as_ref().embed_batch(texts)
    }

    fn embed_query(&self, text: &str) -> EmbedResult<Vec<f32>> {
        self.as_ref().embed_query(text)
    }
}

/// 모델 파일을 내려받는다. 내용이 기대한 것과 다르면 저장하지 않는다.
pub fn install_model(dir: &Path) -> EmbedResult<()> {
    std::fs::create_dir_all(dir).map_err(local_err)?;
    for (remote, name, sha256) in FILES {
        let target = dir.join(name);
        if std::fs::read(&target).is_ok_and(|bytes| hex_sha256(&bytes) == sha256) {
            continue;
        }
        let url = format!("{SOURCE}/{remote}");
        let mut bytes = Vec::new();
        ureq::get(&url)
            .call()
            .map_err(|e| EmbedError::Http(e.to_string()))?
            .into_reader()
            .read_to_end(&mut bytes)
            .map_err(|e| EmbedError::Http(e.to_string()))?;
        let actual = hex_sha256(&bytes);
        if actual != sha256 {
            return Err(local_err(format!("{url} has unexpected contents (sha256 {actual})")));
        }
        let partial = dir.join(format!("{name}.part"));
        std::fs::write(&partial, bytes).map_err(local_err)?;
        std::fs::rename(&partial, &target).map_err(local_err)?;
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
