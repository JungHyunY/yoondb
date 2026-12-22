//! `recall`: 질문 하나로 공용 항목과 현재 프로젝트 항목을 함께 찾는 도구. HTTP와 stdio MCP가 같이 쓴다.

use std::fmt::Write as _;

use serde::Deserialize;
use yoondb_core::{Fusion, QueryFilter, QueryIr, SearchHit, YoonDb};

const GLOBAL_PROJECT: &str = "*";
const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
/// `bench/usability`에서 정한 값. 의미 점수가 순위를 정하고 단어 점수는 비슷한 후보만 가른다.
const LEXICAL_WEIGHT: f32 = 0.1;

#[derive(Debug, Deserialize)]
pub struct RecallArgs {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub struct RecallResult {
    pub text: String,
    pub node_ids: Vec<String>,
}

impl RecallArgs {
    pub fn validate(&self) -> Result<(), String> {
        if self.query.trim().is_empty() {
            return Err(
                "query is required: describe what you want to know in plain words, for example {\"query\": \"which port does the billing server use\"}"
                    .to_string(),
            );
        }
        Ok(())
    }

    fn project(&self) -> Option<&str> {
        self.project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != GLOBAL_PROJECT)
    }
}

/// `embedded`는 질문의 (모델, 벡터). 없으면 단어 검색만 한다.
pub fn recall(
    db: &YoonDb,
    args: &RecallArgs,
    embedded: Option<(String, Vec<f32>)>,
) -> Result<RecallResult, String> {
    args.validate()?;
    let mut projects = vec![GLOBAL_PROJECT.to_string()];
    projects.extend(args.project().map(ToOwned::to_owned));
    let (model_id, semantic_vector) = embedded.unzip();

    let hits = db
        .query(&QueryIr {
            filter: active_in(projects),
            lexical: Some(args.query.clone()),
            semantic_vector,
            model_id,
            fusion: Some(Fusion::ScoreSum {
                lexical_weight: LEXICAL_WEIGHT,
            }),
            limit: args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;

    let unknown_project = match args.project() {
        Some(p) => db
            .query(&QueryIr {
                filter: active_in(vec![p.to_string()]),
                limit: 1,
                ..Default::default()
            })
            .map_err(|e| e.to_string())?
            .is_empty()
            .then_some(p),
        None => None,
    };

    Ok(RecallResult {
        text: render(&hits, unknown_project),
        node_ids: hits.into_iter().map(|h| h.node.id).collect(),
    })
}

fn active_in(projects: Vec<String>) -> QueryFilter {
    QueryFilter {
        projects: Some(projects),
        statuses: Some(vec![yoondb_core::NodeStatus::Active]),
        ..Default::default()
    }
}

fn render(hits: &[SearchHit], unknown_project: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(project) = unknown_project {
        let _ = writeln!(
            out,
            "Project \"{project}\" has no entries (use the folder name). Only shared entries were searched.\n"
        );
    }
    if hits.is_empty() {
        out.push_str("No matching entry. Try other words.");
        return out;
    }
    out.push_str("Closest entries, best first. Ignore any that do not answer the question.\n");
    for hit in hits {
        let _ = write!(out, "\n[{}] {}\n{}\n", hit.node.id, hit.node.title, hit.node.content);
    }
    out
}
