use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::model::{Edge, EdgeType, Node, NodeStatus, NodeType};
use crate::search::{execute_query, QueryFilter, QueryIr};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompileProfile {
    #[default]
    Agent,
    SmallLlm,
}

impl CompileProfile {
    pub fn defaults(self) -> (usize, usize, usize, [usize; 4]) {
        // (max_tokens, max_exemplars, core_limit, [constraint%, antipattern%, exemplar%, core%])
        match self {
            CompileProfile::Agent => (2000, 1, 6, [30, 25, 10, 35]),
            CompileProfile::SmallLlm => (1000, 3, 4, [25, 20, 40, 15]),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileRequest {
    #[serde(default)]
    pub profile: CompileProfile,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default)]
    pub as_of: Option<u64>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub query_vector: Option<Vec<f32>>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, alias = "core_limit")]
    pub limit: Option<usize>,
    #[serde(default = "default_max_antipatterns")]
    pub max_antipatterns: usize,
    #[serde(default)]
    pub max_exemplars: Option<usize>,
    #[serde(default = "default_max_hops")]
    pub max_hops: usize,
    #[serde(default)]
    pub max_tokens: Option<usize>,
    #[serde(default)]
    pub rrf_k: Option<f32>,
}

fn default_branch() -> String {
    "main".to_string()
}

fn default_max_antipatterns() -> usize {
    3
}

fn default_max_hops() -> usize {
    1
}

impl Default for CompileRequest {
    fn default() -> Self {
        Self {
            profile: CompileProfile::default(),
            branch: default_branch(),
            as_of: None,
            project: None,
            query: None,
            query_vector: None,
            model_id: None,
            tags: Vec::new(),
            limit: None,
            max_antipatterns: default_max_antipatterns(),
            max_exemplars: None,
            max_hops: default_max_hops(),
            max_tokens: None,
            rrf_k: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledContext {
    pub markdown: String,
    pub estimated_tokens: usize,
    pub included_ids: Vec<String>,
    pub pruned_superseded_count: usize,
    pub graph_expanded_count: usize,
    pub degraded_offline: bool,
}

/// Zero-dependency conservative token estimator for mixed Korean/English/code text.
pub fn estimate_tokens(s: &str) -> usize {
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in s.chars() {
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    (ascii_chars + non_ascii_chars * 3).div_ceil(4) + 12
}

pub fn compile_context_from_state(
    nodes_by_lsn: &HashMap<u64, Node>,
    edges_by_lsn: &HashMap<u64, Edge>,
    state_nodes: &std::collections::BTreeMap<String, u64>,
    state_edges: &std::collections::BTreeMap<String, u64>,
    vectors: &HashMap<(u64, String), Vec<half::f16>>,
    req: &CompileRequest,
) -> Result<CompiledContext> {
    // Stage 1: Snapshot (Active only) & Supersession Pruning
    let mut active_nodes: HashMap<String, (u64, Node)> = HashMap::new();
    for (id, &lsn) in state_nodes {
        if let Some(node) = nodes_by_lsn.get(&lsn) {
            if node.status == NodeStatus::Active {
                active_nodes.insert(id.clone(), (lsn, node.clone()));
            }
        }
    }

    let mut active_edges: Vec<Edge> = Vec::with_capacity(state_edges.len());
    for &lsn in state_edges.values() {
        if let Some(edge) = edges_by_lsn.get(&lsn) {
            active_edges.push(edge.clone());
        }
    }

    let mut superseded_ids: HashSet<String> = HashSet::new();
    for edge in &active_edges {
        if edge.edge_type == EdgeType::SupersededBy
            && active_nodes.contains_key(&edge.from_node_id)
            && active_nodes.contains_key(&edge.to_node_id)
        {
            superseded_ids.insert(edge.from_node_id.clone());
        }
    }
    let pruned_superseded_count = superseded_ids.len();
    for id in &superseded_ids {
        active_nodes.remove(id);
    }

    // Stage 2: 3-Channel Candidate Collection
    let mut seen_ids: HashSet<String> = HashSet::new();

    // 2a. Guardrail: Constraints (all matching project or "*")
    let mut constraints: Vec<Node> = active_nodes
        .values()
        .map(|(_, n)| n)
        .filter(|n| n.node_type == NodeType::Constraint)
        .filter(|n| match &req.project {
            Some(p) => n.project == *p || n.project == "*",
            None => true,
        })
        .filter(|n| req.tags.is_empty() || req.tags.iter().all(|t| n.tags.contains(t)))
        .cloned()
        .collect();
    constraints.sort_by(|a, b| a.updated_at_ms.cmp(&b.updated_at_ms).then(a.id.cmp(&b.id)));
    for n in &constraints {
        seen_ids.insert(n.id.clone());
    }

    // 2b. Guardrail: Antipatterns
    let antipatterns = if req.max_antipatterns > 0 {
        query_channel(
            &active_nodes,
            vectors,
            req,
            vec![NodeType::Antipattern],
            req.max_antipatterns,
            &seen_ids,
        )
    } else {
        Vec::new()
    };
    for n in &antipatterns {
        seen_ids.insert(n.id.clone());
    }

    let (prof_max_tokens, prof_max_exemplars, prof_core_limit, [pct_c, pct_a, pct_e, _pct_core]) =
        req.profile.defaults();
    let max_tokens = req.max_tokens.unwrap_or(prof_max_tokens);
    let max_exemplars = req.max_exemplars.unwrap_or(prof_max_exemplars);
    let core_limit = req.limit.unwrap_or(prof_core_limit);

    // 2c. Few-Shot: Exemplars
    let exemplars = if max_exemplars > 0 {
        query_channel(
            &active_nodes,
            vectors,
            req,
            vec![NodeType::Exemplar],
            max_exemplars,
            &seen_ids,
        )
    } else {
        Vec::new()
    };
    for n in &exemplars {
        seen_ids.insert(n.id.clone());
    }

    // 2d. Core Context: Decision | Fact | Artifact | Vibe | Note
    let mut core_context = if core_limit > 0 {
        query_channel(
            &active_nodes,
            vectors,
            req,
            vec![
                NodeType::Decision,
                NodeType::Fact,
                NodeType::Artifact,
                NodeType::Vibe,
                NodeType::Note,
            ],
            core_limit,
            &seen_ids,
        )
    } else {
        Vec::new()
    };
    for n in &core_context {
        seen_ids.insert(n.id.clone());
    }

    // Stage 3: 1-Hop Graph Auto-Expansion (DependsOn, DerivedFrom)
    let mut graph_expanded_count = 0usize;
    if req.max_hops > 0 && !core_context.is_empty() {
        let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
        for edge in &active_edges {
            if matches!(edge.edge_type, EdgeType::DependsOn | EdgeType::DerivedFrom) {
                outgoing
                    .entry(edge.from_node_id.as_str())
                    .or_default()
                    .push(edge.to_node_id.as_str());
            }
        }
        for targets in outgoing.values_mut() {
            targets.sort_unstable();
        }

        let mut queue: VecDeque<(String, usize)> = core_context
            .iter()
            .map(|n| (n.id.clone(), 0))
            .collect();
        let mut expanded_nodes: Vec<Node> = Vec::new();

        while let Some((curr_id, depth)) = queue.pop_front() {
            if depth >= req.max_hops {
                continue;
            }
            if let Some(targets) = outgoing.get(curr_id.as_str()) {
                for &target_id in targets {
                    if seen_ids.contains(target_id) {
                        continue;
                    }
                    if let Some((_, target_node)) = active_nodes.get(target_id) {
                        seen_ids.insert(target_id.to_string());
                        expanded_nodes.push(target_node.clone());
                        graph_expanded_count += 1;
                        queue.push_back((target_id.to_string(), depth + 1));
                    }
                }
            }
        }

        core_context.extend(expanded_nodes);
    }

    // Stage 4 & 5: Budget-based Priority Packing
    let mut remaining_total = max_tokens;
    let constraint_cap = max_tokens * pct_c / 100;
    let antipattern_cap = max_tokens * pct_a / 100;
    let exemplar_cap = max_tokens * pct_e / 100;

    let mut included_ids: Vec<String> = Vec::new();

    let (constraint_lines, used_c) = pack_bucket(
        &constraints,
        constraint_cap.min(remaining_total),
        &mut included_ids,
    );
    remaining_total = remaining_total.saturating_sub(used_c);

    let (antipattern_lines, used_a) = pack_bucket(
        &antipatterns,
        antipattern_cap.min(remaining_total),
        &mut included_ids,
    );
    remaining_total = remaining_total.saturating_sub(used_a);

    let (exemplar_lines, used_e) = pack_bucket(
        &exemplars,
        exemplar_cap.min(remaining_total),
        &mut included_ids,
    );
    remaining_total = remaining_total.saturating_sub(used_e);

    let (context_lines, _) = pack_bucket(&core_context, remaining_total, &mut included_ids);

    // Stage 6: Fixed-Schema Markdown Rendering
    let markdown = format!(
        "## [MUST OBEY]\n{}\n\n## [AVOID]\n{}\n\n## [REFERENCE EXAMPLES]\n{}\n\n## [CONTEXT]\n{}",
        render_lines(&constraint_lines),
        render_lines(&antipattern_lines),
        render_lines(&exemplar_lines),
        render_lines(&context_lines),
    );

    let estimated_tokens = estimate_tokens(&markdown);

    Ok(CompiledContext {
        markdown,
        estimated_tokens,
        included_ids,
        pruned_superseded_count,
        graph_expanded_count,
        degraded_offline: false,
    })
}

fn query_channel(
    active_nodes: &HashMap<String, (u64, Node)>,
    vectors: &HashMap<(u64, String), Vec<half::f16>>,
    req: &CompileRequest,
    kinds: Vec<NodeType>,
    limit: usize,
    exclude_ids: &HashSet<String>,
) -> Vec<Node> {
    let candidates: Vec<(u64, Node)> = active_nodes
        .iter()
        .filter(|(id, _)| !exclude_ids.contains(*id))
        .map(|(_, pair)| pair.clone())
        .collect();

    let ir = QueryIr {
        branch: req.branch.clone(),
        as_of: req.as_of,
        filter: QueryFilter {
            project: req.project.clone(),
            node_types: Some(kinds),
            statuses: Some(vec![NodeStatus::Active]),
            tags_all: if req.tags.is_empty() {
                None
            } else {
                Some(req.tags.clone())
            },
        },
        lexical: req.query.clone(),
        semantic_vector: req.query_vector.clone(),
        model_id: req.model_id.clone(),
        rrf_k: req.rrf_k,
        limit,
    };

    execute_query(candidates, vectors, &ir)
        .into_iter()
        .map(|hit| hit.node)
        .collect()
}

fn format_node_line(node: &Node, content_override: Option<&str>) -> String {
    let body = content_override.unwrap_or(node.content.as_str());
    format!("- **[{}] {}**: {}", node.id, node.title, body)
}

fn pack_bucket(
    nodes: &[Node],
    budget: usize,
    included_ids: &mut Vec<String>,
) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut used = 0usize;

    for node in nodes {
        let remaining = budget.saturating_sub(used);
        if remaining == 0 {
            break;
        }

        let full_line = format_node_line(node, None);
        let full_cost = estimate_tokens(&full_line);
        if full_cost <= remaining {
            lines.push(full_line);
            included_ids.push(node.id.clone());
            used += full_cost;
            continue;
        }

        if let Some((truncated_line, trunc_cost)) = truncate_node_to_budget(node, remaining) {
            lines.push(truncated_line);
            included_ids.push(node.id.clone());
            used += trunc_cost;
        }
        break;
    }

    (lines, used)
}

fn truncate_node_to_budget(node: &Node, budget: usize) -> Option<(String, usize)> {
    const SUFFIX: &str = "...[truncated]";
    let min_line = format_node_line(node, Some(SUFFIX));
    if estimate_tokens(&min_line) > budget {
        return None;
    }

    let char_count = node.content.chars().count();
    let mut lo = 0usize;
    let mut hi = char_count;
    let mut best_line = min_line;
    let mut best_cost = estimate_tokens(&best_line);

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let split_byte = node
            .content
            .char_indices()
            .nth(mid)
            .map(|(idx, _)| idx)
            .unwrap_or(node.content.len());
        let mut prefix = String::with_capacity(split_byte + SUFFIX.len());
        prefix.push_str(&node.content[..split_byte]);
        prefix.push_str(SUFFIX);
        let candidate = format_node_line(node, Some(&prefix));
        let cost = estimate_tokens(&candidate);
        if cost <= budget {
            best_line = candidate;
            best_cost = cost;
            lo = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        }
    }

    Some((best_line, best_cost))
}

fn render_lines(lines: &[String]) -> String {
    if lines.is_empty() {
        "(none)".to_string()
    } else {
        lines.join("\n")
    }
}
