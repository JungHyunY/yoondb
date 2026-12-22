use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum EmbedError {
    #[error("DB error: {0}")]
    Db(#[from] yoondb_core::YoonError),

    #[error("HTTP embedding request failed: {0}")]
    Http(String),

    #[error("response parse error: {0}")]
    Parse(String),

    #[error("built-in embedding failed: {0}")]
    Local(String),

    #[error("embedding count mismatch: expected {expected}, got {actual}")]
    CountMismatch { expected: usize, actual: usize },
}

pub type EmbedResult<T> = std::result::Result<T, EmbedError>;

pub trait EmbeddingProvider {
    fn model_id(&self) -> &str;
    /// 저장할 글을 임베딩한다.
    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>>;

    /// 검색 질문을 임베딩한다. 질문과 글을 다르게 다루는 모델만 재정의한다.
    fn embed_query(&self, text: &str) -> EmbedResult<Vec<f32>> {
        self.embed_batch(&[text.to_string()])?
            .pop()
            .ok_or(EmbedError::CountMismatch { expected: 1, actual: 0 })
    }
}

/// Ollama /api/embed (로컬 또는 Tailscale 원격 노드 지원)
pub struct OllamaEmbedder {
    base_url: String,
    model: String,
    agent: ureq::Agent,
}

impl OllamaEmbedder {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>, timeout_secs: u64) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(timeout_secs))
            .timeout_connect(Duration::from_secs(timeout_secs))
            .build();
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            agent,
        }
    }
}

#[derive(Serialize)]
struct OllamaEmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct OllamaEmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

impl EmbeddingProvider for OllamaEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }

    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/api/embed", self.base_url);
        let resp = self
            .agent
            .post(&url)
            .send_json(OllamaEmbedRequest {
                model: &self.model,
                input: texts,
            })
            .map_err(|e| EmbedError::Http(e.to_string()))?;

        let parsed: OllamaEmbedResponse = resp
            .into_json()
            .map_err(|e| EmbedError::Parse(e.to_string()))?;

        if parsed.embeddings.len() != texts.len() {
            return Err(EmbedError::CountMismatch {
                expected: texts.len(),
                actual: parsed.embeddings.len(),
            });
        }
        Ok(parsed.embeddings)
    }
}

/// OpenAI 호환 /v1/embeddings (OpenAI, LiteLLM, vLLM 등)
pub struct OpenAiCompatEmbedder {
    base_url: String,
    model: String,
    api_key: Option<String>,
    agent: ureq::Agent,
}

impl OpenAiCompatEmbedder {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(timeout_secs))
            .timeout_connect(Duration::from_secs(timeout_secs))
            .build();
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            api_key,
            agent,
        }
    }
}

#[derive(Serialize)]
struct OpenAiEmbedRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct OpenAiEmbedResponse {
    data: Vec<OpenAiEmbedItem>,
}

#[derive(Deserialize)]
struct OpenAiEmbedItem {
    index: usize,
    embedding: Vec<f32>,
}

impl EmbeddingProvider for OpenAiCompatEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }

    fn embed_batch(&self, texts: &[String]) -> EmbedResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = format!("{}/v1/embeddings", self.base_url);
        let mut req = self.agent.post(&url);
        if let Some(ref key) = self.api_key {
            req = req.set("Authorization", &format!("Bearer {key}"));
        }

        let resp = req
            .send_json(OpenAiEmbedRequest {
                model: &self.model,
                input: texts,
            })
            .map_err(|e| EmbedError::Http(e.to_string()))?;

        let mut parsed: OpenAiEmbedResponse = resp
            .into_json()
            .map_err(|e| EmbedError::Parse(e.to_string()))?;

        parsed.data.sort_by_key(|item| item.index);
        if parsed.data.len() != texts.len() {
            return Err(EmbedError::CountMismatch {
                expected: texts.len(),
                actual: parsed.data.len(),
            });
        }
        Ok(parsed.data.into_iter().map(|i| i.embedding).collect())
    }
}