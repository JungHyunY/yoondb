use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::model::{Edge, EdgeType, Node, NodeStatus, NodeType};
use crate::search::{execute_query_with, LexCache, QueryFilter, QueryIr};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompileFormat {
    #[default]
    Markdown,
    Dense,
    Xml,
}

pub const DEFAULT_COMPACT_FORMAT: CompileFormat = CompileFormat::Dense;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompileProfile {
    #[default]
    Agent,
    SmallLlm,
    Compact,
}

#[derive(Debug, Clone, Copy)]
pub struct ProfileDefaults {
    pub max_tokens: usize,
    pub format: CompileFormat,
    pub include_1hop: bool,
    pub stable_prefix_sort: bool,
    pub max_per_tag: Option<usize>,
    pub max_node_tokens: Option<usize>,
    pub prefer_compact_text: bool,
    pub ratios: [usize; 4], // [constraint%, antipattern%, exemplar%, core%]
    pub max_rules: usize,
    pub max_antipatterns: usize,
    pub max_exemplars: usize,
    pub max_context: usize,
}

impl CompileProfile {
    pub fn spec(self) -> ProfileDefaults {
        match self {
            CompileProfile::Agent => ProfileDefaults {
                max_tokens: 2000,
                format: CompileFormat::Markdown,
                include_1hop: true,
                stable_prefix_sort: false,
                max_per_tag: None,
                max_node_tokens: None,
                prefer_compact_text: false,
                ratios: [30, 25, 10, 35],
                max_rules: usize::MAX,
                max_antipatterns: 3,
                max_exemplars: 1,
                max_context: 6,
            },
            CompileProfile::SmallLlm => ProfileDefaults {
                max_tokens: 1000,
                format: CompileFormat::Markdown,
                include_1hop: true,
                stable_prefix_sort: false,
                max_per_tag: None,
                max_node_tokens: None,
                prefer_compact_text: false,
                ratios: [25, 20, 40, 15],
                max_rules: usize::MAX,
                max_antipatterns: 3,
                max_exemplars: 3,
                max_context: 4,
            },
            CompileProfile::Compact => ProfileDefaults {
                max_tokens: 300,
                format: DEFAULT_COMPACT_FORMAT,
                include_1hop: false,
                stable_prefix_sort: true,
                max_per_tag: Some(1),
                max_node_tokens: Some(40),
                prefer_compact_text: true,
                ratios: [40, 20, 30, 10],
                max_rules: 4,
                max_antipatterns: 2,
                max_exemplars: 2,
                max_context: 1,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileRequest {
    #[serde(default)]
    pub profile: CompileProfile,
    #[serde(default)]
    pub format: Option<CompileFormat>,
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
    #[serde(default)]
    pub max_rules: Option<usize>,
    #[serde(default, alias = "core_limit")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub max_context: Option<usize>,
    #[serde(default)]
    pub max_antipatterns: Option<usize>,
    #[serde(default)]
    pub max_exemplars: Option<usize>,
    #[serde(default)]
    pub max_per_tag: Option<usize>,
    #[serde(default)]
    pub include_1hop: Option<bool>,
    #[serde(default = "default_max_hops")]
    pub max_hops: usize,
    #[serde(default)]
    pub max_tokens: Option<usize>,
    #[serde(default)]
    pub stable_prefix_sort: Option<bool>,
    #[serde(default)]
    pub max_node_tokens: Option<usize>,
    #[serde(default)]
    pub prefer_compact_text: Option<bool>,
    #[serde(default)]
    pub rrf_k: Option<f32>,
    #[serde(default)]
    pub include_explain: bool,
}

fn default_branch() -> String {
    "main".to_string()
}

fn default_max_hops() -> usize {
    1
}

impl Default for CompileRequest {
    fn default() -> Self {
        Self {
            profile: CompileProfile::default(),
            format: None,
            branch: default_branch(),
            as_of: None,
            project: None,
            query: None,
            query_vector: None,
            model_id: None,
            tags: Vec::new(),
            max_rules: None,
            limit: None,
            max_context: None,
            max_antipatterns: None,
            max_exemplars: None,
            max_per_tag: None,
            include_1hop: None,
            max_hops: default_max_hops(),
            max_tokens: None,
            stable_prefix_sort: None,
            max_node_tokens: None,
            prefer_compact_text: None,
            rrf_k: None,
            include_explain: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompileStats {
    pub estimated_tokens: usize,
    pub compact_text_hits: usize,
    pub truncated_nodes_count: usize,
    pub deduped_by_tag_count: usize,
    pub prefix_hash: String,
    pub compile_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplainDecision {
    Included,
    Excluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExplainReason {
    Selected,
    Archived,
    Superseded,
    ProjectOrTagFiltered,
    TagCapExceeded,
    ChannelLimitExceeded,
    TokenBudgetExceeded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainEntry {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub decision: ExplainDecision,
    pub reason: ExplainReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub priority: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    pub estimated_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledContext {
    pub markdown: String,
    pub format: CompileFormat,
    pub estimated_tokens: usize,
    pub included_ids: Vec<String>,
    pub pruned_superseded_count: usize,
    pub graph_expanded_count: usize,
    pub degraded_offline: bool,
    pub stats: CompileStats,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explain: Vec<ExplainEntry>,
}

/// Zero-dependency conservative token estimator for mixed Korean/English/code text.
pub fn estimate_tokens(s: &str) -> usize {
    estimate_raw_tokens(s) + 12
}

fn estimate_raw_tokens(s: &str) -> usize {
    let mut ascii_chars = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in s.chars() {
        if ch.is_ascii() {
            ascii_chars += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    (ascii_chars + non_ascii_chars * 3).div_ceil(4)
}

pub fn fnv1a_64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone)]
struct RenderedItem {
    id: String,
    priority: i64,
    text: String,
    ex_input: Option<String>,
    ex_output: Option<String>,
}

pub fn compile_context_from_state(
    nodes_by_lsn: &HashMap<u64, Node>,
    edges_by_lsn: &HashMap<u64, Edge>,
    state_nodes: &std::collections::BTreeMap<String, u64>,
    state_edges: &std::collections::BTreeMap<String, u64>,
    vectors: &HashMap<(u64, String), Vec<half::f16>>,
    req: &CompileRequest,
) -> Result<CompiledContext> {
    compile_context_from_state_cached(
        nodes_by_lsn,
        edges_by_lsn,
        state_nodes,
        state_edges,
        vectors,
        req,
        None,
    )
}

/// `compile_context_from_state`와 동일하되 LSN별 토큰 통계 캐시를 재사용한다.
pub fn compile_context_from_state_cached(
    nodes_by_lsn: &HashMap<u64, Node>,
    edges_by_lsn: &HashMap<u64, Edge>,
    state_nodes: &std::collections::BTreeMap<String, u64>,
    state_edges: &std::collections::BTreeMap<String, u64>,
    vectors: &HashMap<(u64, String), Vec<half::f16>>,
    req: &CompileRequest,
    lex_cache: Option<&LexCache>,
) -> Result<CompiledContext> {
    let t0 = std::time::Instant::now();
    let prof = req.profile.spec();
    let format = req.format.unwrap_or(prof.format);
    let max_tokens = req.max_tokens.unwrap_or(prof.max_tokens);
    let max_rules = req.max_rules.unwrap_or(prof.max_rules);
    let max_antipatterns = req.max_antipatterns.unwrap_or(prof.max_antipatterns);
    let max_exemplars = req.max_exemplars.unwrap_or(prof.max_exemplars);
    let core_limit = req.max_context.or(req.limit).unwrap_or(prof.max_context);
    let max_per_tag = req.max_per_tag.or(prof.max_per_tag);
    let include_1hop = req.include_1hop.unwrap_or(prof.include_1hop);
    let stable_prefix_sort = req.stable_prefix_sort.unwrap_or(prof.stable_prefix_sort);
    let max_node_tokens = req.max_node_tokens.or(prof.max_node_tokens);
    let prefer_compact_text = req.prefer_compact_text.unwrap_or(prof.prefer_compact_text);

    // Stage 1: Snapshot (Active only) & Supersession Pruning
    let mut active_nodes: HashMap<String, (u64, Node)> = HashMap::new();
    let mut archived_nodes: Vec<Node> = Vec::new();
    for (id, &lsn) in state_nodes {
        if let Some(node) = nodes_by_lsn.get(&lsn) {
            if node.status == NodeStatus::Active && !crate::audit::is_node_archived(&node.metadata) {
                active_nodes.insert(id.clone(), (lsn, node.clone()));
            } else if req.include_explain {
                archived_nodes.push(node.clone());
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
    let mut superseded_nodes: Vec<Node> = Vec::new();
    for id in &superseded_ids {
        if let Some((_, removed)) = active_nodes.remove(id) {
            if req.include_explain {
                superseded_nodes.push(removed);
            }
        }
    }

    // Stage 2: 3-Channel Candidate Collection
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut stats = CompileStats::default();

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
    constraints.sort_by(|a, b| {
        node_priority(b)
            .cmp(&node_priority(a))
            .then(a.updated_at_ms.cmp(&b.updated_at_ms))
            .then(a.id.cmp(&b.id))
    });
    constraints.truncate(max_rules);
    for n in &constraints {
        seen_ids.insert(n.id.clone());
    }

    // 2b. Guardrail: Antipatterns + Anti-Oversteering max_per_tag
    let raw_antipatterns = if max_antipatterns > 0 {
        let fetch_limit = if max_per_tag.is_some() {
            max_antipatterns.saturating_mul(4).max(12)
        } else {
            max_antipatterns
        };
        let antipatterns_for = |req: &CompileRequest, limit: usize, exclude_ids: &HashSet<String>| {
            query_channel(
                &active_nodes,
                vectors,
                req,
                req.project.as_deref().map(with_shared),
                vec![NodeType::Antipattern],
                limit,
                exclude_ids,
                lex_cache,
            )
        };
        let mut found = antipatterns_for(req, fetch_limit, &seen_ids);
        // The query decides the order. A prohibition it does not mention still applies while there is room.
        // The compact profile keeps only what matches: small models follow every prohibition they see.
        let has_query = req.query.is_some() || req.query_vector.is_some();
        if has_query && req.profile != CompileProfile::Compact {
            let unranked = CompileRequest { query: None, query_vector: None, ..req.clone() };
            let found_ids: HashSet<String> = found.iter().map(|n| n.id.clone()).collect();
            let mut rest = antipatterns_for(&unranked, fetch_limit - found.len(), &found_ids);
            rest.sort_by(|a, b| a.id.cmp(&b.id));
            found.extend(rest);
        }
        found
    } else {
        Vec::new()
    };

    let mut antipatterns = Vec::new();
    let mut tag_capped_reasons: HashMap<String, String> = HashMap::new();
    if let Some(tag_cap) = max_per_tag {
        let mut tag_counts: HashMap<String, usize> = HashMap::new();
        for node in raw_antipatterns {
            let primary_tag = node
                .tags
                .first()
                .map(|s| s.as_str())
                .unwrap_or("__untagged__");
            let count = tag_counts.entry(primary_tag.to_string()).or_insert(0);
            if *count >= tag_cap {
                stats.deduped_by_tag_count += 1;
                if req.include_explain {
                    tag_capped_reasons.insert(
                        node.id.clone(),
                        format!("tag '{primary_tag}' reached cap {tag_cap}/{tag_cap}"),
                    );
                }
                continue;
            }
            *count += 1;
            antipatterns.push(node);
            if antipatterns.len() >= max_antipatterns {
                break;
            }
        }
    } else {
        antipatterns = raw_antipatterns;
        antipatterns.truncate(max_antipatterns);
    }
    for n in &antipatterns {
        seen_ids.insert(n.id.clone());
    }

    let own_project = req.project.clone().map(|p| vec![p]);

    // 2c. Few-Shot: Exemplars
    let exemplars = if max_exemplars > 0 {
        query_channel(
            &active_nodes,
            vectors,
            req,
            own_project.clone(),
            vec![NodeType::Exemplar],
            max_exemplars,
            &seen_ids,
            lex_cache,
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
            own_project,
            vec![
                NodeType::Decision,
                NodeType::Fact,
                NodeType::Artifact,
                NodeType::Vibe,
                NodeType::Note,
            ],
            core_limit,
            &seen_ids,
            lex_cache,
        )
    } else {
        Vec::new()
    };
    for n in &core_context {
        seen_ids.insert(n.id.clone());
    }

    // Stage 3: 1-Hop Graph Auto-Expansion (DependsOn, DerivedFrom)
    let mut graph_expanded_count = 0usize;
    if include_1hop && req.max_hops > 0 && !core_context.is_empty() {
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

    // Stage 4 & 5: Text Extraction + Budget Packing with Spillover (C:/X: unused -> R: -> E:)
    let [pct_r, pct_x, pct_e, pct_c] = prof.ratios;
    let cap_r = max_tokens * pct_r / 100;
    let cap_x = max_tokens * pct_x / 100;
    let cap_e = max_tokens * pct_e / 100;
    let cap_c = max_tokens * pct_c / 100;

    let mut included_ids: Vec<String> = Vec::new();
    let mut item_costs: HashMap<String, usize> = HashMap::new();
    let mut budget_dropped_details: HashMap<String, (usize, String)> = HashMap::new();

    let (mut r_items, mut x_items, mut e_items, mut c_items) = if req.profile == CompileProfile::Compact {
        // Pack X: and C: first up to their soft caps; unused spills over into R: -> E:
        let (x_items, used_x) = pack_bucket_with_explain(
            &antipatterns,
            cap_x,
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        let (c_items, used_c) = pack_bucket_with_explain(
            &core_context,
            cap_c,
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        let spillover = cap_x.saturating_sub(used_x) + cap_c.saturating_sub(used_c);
        let budget_r = (cap_r + spillover).min(max_tokens.saturating_sub(used_x + used_c));
        let (r_items, used_r) = pack_bucket_with_explain(
            &constraints,
            budget_r,
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        let remaining_for_e = max_tokens.saturating_sub(used_x + used_c + used_r);
        let budget_e = (cap_e + cap_r.saturating_sub(used_r) + spillover).min(remaining_for_e);
        let (e_items, _) = pack_bucket_with_explain(
            &exemplars,
            budget_e,
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        (r_items, x_items, e_items, c_items)
    } else {
        // Agent / SmallLlm: R -> X -> E pack up to soft caps, and remaining budget rolls into Core Context
        let mut remaining_total = max_tokens;
        let (r_items, used_r) = pack_bucket_with_explain(
            &constraints,
            cap_r.min(remaining_total),
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        remaining_total = remaining_total.saturating_sub(used_r);
        let (x_items, used_x) = pack_bucket_with_explain(
            &antipatterns,
            cap_x.min(remaining_total),
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        remaining_total = remaining_total.saturating_sub(used_x);
        let (e_items, used_e) = pack_bucket_with_explain(
            &exemplars,
            cap_e.min(remaining_total),
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        remaining_total = remaining_total.saturating_sub(used_e);
        let (c_items, _) = pack_bucket_with_explain(
            &core_context,
            remaining_total,
            format,
            prefer_compact_text,
            max_node_tokens,
            &mut stats,
            req.include_explain,
            &mut item_costs,
            &mut budget_dropped_details,
        );
        (r_items, x_items, e_items, c_items)
    };

    // Deterministic prefix sort when enabled
    if stable_prefix_sort {
        let sort_bucket = |items: &mut Vec<RenderedItem>| {
            items.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
        };
        sort_bucket(&mut r_items);
        sort_bucket(&mut x_items);
        sort_bucket(&mut e_items);
        sort_bucket(&mut c_items);
    }

    for item in r_items
        .iter()
        .chain(x_items.iter())
        .chain(e_items.iter())
        .chain(c_items.iter())
    {
        included_ids.push(item.id.clone());
    }

    // Stage 6: Render according to CompileFormat
    let rendered = render_output(format, &r_items, &x_items, &e_items, &c_items);
    let estimated_tokens = estimate_tokens(&rendered);
    stats.estimated_tokens = estimated_tokens;
    stats.prefix_hash = fnv1a_64_hex(rendered.as_bytes());
    stats.compile_ms = (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;

    let explain = if req.include_explain {
        let mut entries: Vec<ExplainEntry> = Vec::new();
        let rank_map: HashMap<&str, usize> = included_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i + 1))
            .collect();

        let make_entry = |node: &Node,
                          decision: ExplainDecision,
                          reason: ExplainReason,
                          detail: Option<String>,
                          est_tok: usize,
                          rank: Option<usize>|
         -> ExplainEntry {
            let kind_str = serde_json::to_value(node.node_type)
                .ok()
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| "note".to_string());
            let actor_id = node
                .metadata
                .get("actor_id")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned);
            ExplainEntry {
                id: node.id.clone(),
                kind: kind_str,
                title: node.title.clone(),
                decision,
                reason,
                detail,
                priority: node_priority(node),
                tags: node.tags.clone(),
                estimated_tokens: est_tok,
                rank,
                actor_id,
            }
        };

        for (_, node) in active_nodes.values() {
            if let Some(&rank) = rank_map.get(node.id.as_str()) {
                let cost = item_costs
                    .get(&node.id)
                    .copied()
                    .unwrap_or_else(|| estimate_raw_tokens(&node.content) + 2);
                entries.push(make_entry(
                    node,
                    ExplainDecision::Included,
                    ExplainReason::Selected,
                    None,
                    cost,
                    Some(rank),
                ));
            } else if let Some((cost, detail)) = budget_dropped_details.get(&node.id) {
                entries.push(make_entry(
                    node,
                    ExplainDecision::Excluded,
                    ExplainReason::TokenBudgetExceeded,
                    Some(detail.clone()),
                    *cost,
                    None,
                ));
            } else if let Some(detail) = tag_capped_reasons.get(&node.id) {
                entries.push(make_entry(
                    node,
                    ExplainDecision::Excluded,
                    ExplainReason::TagCapExceeded,
                    Some(detail.clone()),
                    estimate_raw_tokens(&node.content) + 2,
                    None,
                ));
            } else {
                let project_ok = match &req.project {
                    Some(p) => node.project == *p || node.project == "*",
                    None => true,
                };
                let tags_ok = req.tags.is_empty() || req.tags.iter().all(|t| node.tags.contains(t));
                if !project_ok || !tags_ok {
                    entries.push(make_entry(
                        node,
                        ExplainDecision::Excluded,
                        ExplainReason::ProjectOrTagFiltered,
                        Some(format!("project='{}'", node.project)),
                        estimate_raw_tokens(&node.content) + 2,
                        None,
                    ));
                } else {
                    entries.push(make_entry(
                        node,
                        ExplainDecision::Excluded,
                        ExplainReason::ChannelLimitExceeded,
                        Some("exceeded bucket candidate limit".to_string()),
                        estimate_raw_tokens(&node.content) + 2,
                        None,
                    ));
                }
            }
        }

        for node in &superseded_nodes {
            entries.push(make_entry(
                node,
                ExplainDecision::Excluded,
                ExplainReason::Superseded,
                Some("superseded_by active node".to_string()),
                estimate_raw_tokens(&node.content) + 2,
                None,
            ));
        }

        for node in &archived_nodes {
            entries.push(make_entry(
                node,
                ExplainDecision::Excluded,
                ExplainReason::Archived,
                Some("status=archived".to_string()),
                estimate_raw_tokens(&node.content) + 2,
                None,
            ));
        }

        entries.sort_by(|a, b| match (a.decision, b.decision) {
            (ExplainDecision::Included, ExplainDecision::Excluded) => std::cmp::Ordering::Less,
            (ExplainDecision::Excluded, ExplainDecision::Included) => std::cmp::Ordering::Greater,
            (ExplainDecision::Included, ExplainDecision::Included) => a.rank.cmp(&b.rank),
            (ExplainDecision::Excluded, ExplainDecision::Excluded) => {
                b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id))
            }
        });
        entries
    } else {
        Vec::new()
    };

    Ok(CompiledContext {
        markdown: rendered,
        format,
        estimated_tokens,
        included_ids,
        pruned_superseded_count,
        graph_expanded_count,
        degraded_offline: false,
        stats,
        explain,
    })
}

/// Higher values sort first. Missing priority counts as 0. Agents sometimes send the number as text.
pub fn node_priority(node: &Node) -> i64 {
    node.metadata
        .get("priority")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
        .unwrap_or(0)
}

/// The projects whose entries apply when compiling for `project`: its own and the shared ones.
fn with_shared(project: &str) -> Vec<String> {
    vec![project.to_string(), "*".to_string()]
}

fn query_channel(
    active_nodes: &HashMap<String, (u64, Node)>,
    vectors: &HashMap<(u64, String), Vec<half::f16>>,
    req: &CompileRequest,
    projects: Option<Vec<String>>,
    kinds: Vec<NodeType>,
    limit: usize,
    exclude_ids: &HashSet<String>,
    lex_cache: Option<&LexCache>,
) -> Vec<Node> {
    let candidates = active_nodes
        .iter()
        .filter(|(id, _)| !exclude_ids.contains(*id))
        .map(|(_, (lsn, node))| (*lsn, node));

    let ir = QueryIr {
        branch: req.branch.clone(),
        as_of: req.as_of,
        filter: QueryFilter {
            project: None,
            projects,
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
        fusion: None,
        limit,
    };

    execute_query_with(candidates, vectors, &ir, lex_cache)
        .into_iter()
        .map(|hit| hit.node)
        .collect()
}

fn extract_exemplar_pair(node: &Node) -> Option<(String, String)> {
    if let (Some(inp), Some(out)) = (
        node.metadata.get("input").and_then(|v| v.as_str()),
        node.metadata.get("output").and_then(|v| v.as_str()),
    ) {
        return Some((inp.trim().to_string(), out.trim().to_string()));
    }

    for sep in [" => ", " -> "] {
        if let Some((left, right)) = node.content.split_once(sep) {
            let clean_in = left
                .trim()
                .trim_start_matches("Input:")
                .trim_start_matches("IN:")
                .trim()
                .to_string();
            let clean_out = right
                .trim()
                .trim_start_matches("Output:")
                .trim_start_matches("OUT:")
                .trim()
                .to_string();
            if !clean_in.is_empty() && !clean_out.is_empty() {
                return Some((clean_in, clean_out));
            }
        }
    }
    None
}

fn first_sentence(text: &str) -> String {
    let trimmed = text.trim();
    let newline_idx = trimmed.find('\n');
    let sentence_idx = trimmed
        .match_indices(". ")
        .map(|(idx, _)| idx)
        .find(|&idx| {
            let prev_is_dot = idx > 0 && trimmed.as_bytes().get(idx - 1) == Some(&b'.');
            !prev_is_dot
        });

    match (newline_idx, sentence_idx) {
        (Some(nl), Some(dot)) if dot < nl => trimmed[..=dot].trim().to_string(),
        (Some(nl), _) => trimmed[..nl].trim().to_string(),
        (None, Some(dot)) => trimmed[..=dot].trim().to_string(),
        (None, None) => trimmed.to_string(),
    }
}

fn truncate_to_raw_tokens(text: &str, max_tok: usize, suffix: &str) -> (String, bool) {
    if estimate_raw_tokens(text) <= max_tok {
        return (text.to_string(), false);
    }
    let char_count = text.chars().count();
    let mut lo = 0usize;
    let mut hi = char_count;
    let mut best = suffix.to_string();

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let split_byte = text
            .char_indices()
            .nth(mid)
            .map(|(idx, _)| idx)
            .unwrap_or(text.len());
        let candidate = format!("{}{}", &text[..split_byte], suffix);
        if estimate_raw_tokens(&candidate) <= max_tok {
            best = candidate;
            lo = mid + 1;
        } else {
            if mid == 0 {
                break;
            }
            hi = mid - 1;
        }
    }
    (best, true)
}

fn extract_node_item(
    node: &Node,
    format: CompileFormat,
    prefer_compact_text: bool,
    max_node_tokens: Option<usize>,
    stats: &mut CompileStats,
) -> RenderedItem {
    let priority = node_priority(node);

    if node.node_type == NodeType::Exemplar && prefer_compact_text {
        if let Some((inp, out)) = extract_exemplar_pair(node) {
            let text = match format {
                CompileFormat::Dense => format!("`{inp}` => {out}"),
                CompileFormat::Xml => out.clone(),
                CompileFormat::Markdown => format!("- **[{}] {}**: `{inp}` => {out}", node.id, node.title),
            };
            return RenderedItem {
                id: node.id.clone(),
                priority,
                text,
                ex_input: Some(inp),
                ex_output: Some(out),
            };
        }
    }

    let raw_body = if prefer_compact_text {
        if let Some(ct) = node
            .metadata
            .get("compact_text")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            stats.compact_text_hits += 1;
            ct.trim().to_string()
        } else if let Some(tldr) = node
            .metadata
            .get("tldr")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            stats.compact_text_hits += 1;
            tldr.trim().to_string()
        } else {
            first_sentence(&node.content)
        }
    } else {
        node.content.clone()
    };

    let final_body = if let Some(cap) = max_node_tokens {
        let (cut, was_cut) = truncate_to_raw_tokens(&raw_body, cap, "...");
        if was_cut {
            stats.truncated_nodes_count += 1;
        }
        cut
    } else {
        raw_body
    };

    let text = match format {
        CompileFormat::Dense | CompileFormat::Xml => final_body,
        CompileFormat::Markdown => format!("- **[{}] {}**: {}", node.id, node.title, final_body),
    };

    RenderedItem {
        id: node.id.clone(),
        priority,
        text,
        ex_input: None,
        ex_output: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn pack_bucket_with_explain(
    nodes: &[Node],
    budget: usize,
    format: CompileFormat,
    prefer_compact_text: bool,
    max_node_tokens: Option<usize>,
    stats: &mut CompileStats,
    collect_explain: bool,
    item_costs: &mut HashMap<String, usize>,
    budget_dropped_details: &mut HashMap<String, (usize, String)>,
) -> (Vec<RenderedItem>, usize) {
    let mut items = Vec::new();
    let mut used = 0usize;
    let mut stopped = false;

    for node in nodes {
        let remaining = budget.saturating_sub(used);
        if stopped || remaining == 0 {
            if collect_explain {
                let est = estimate_raw_tokens(&node.content) + 2;
                budget_dropped_details.insert(
                    node.id.clone(),
                    (est, format!("needs {est} tok, remaining {remaining}/{budget}")),
                );
            } else {
                break;
            }
            continue;
        }

        let item = extract_node_item(node, format, prefer_compact_text, max_node_tokens, stats);
        let cost = estimate_raw_tokens(&item.text) + 2;
        if cost <= remaining {
            if collect_explain {
                item_costs.insert(node.id.clone(), cost);
            }
            items.push(item);
            used += cost;
            continue;
        }

        if format == CompileFormat::Markdown {
            if let Some((trunc_line, trunc_cost)) = truncate_markdown_node(node, remaining) {
                stats.truncated_nodes_count += 1;
                if collect_explain {
                    item_costs.insert(node.id.clone(), trunc_cost);
                }
                items.push(RenderedItem {
                    id: node.id.clone(),
                    priority: node_priority(node),
                    text: trunc_line,
                    ex_input: None,
                    ex_output: None,
                });
                used += trunc_cost;
                stopped = true;
                continue;
            }
        }

        if collect_explain {
            budget_dropped_details.insert(
                node.id.clone(),
                (cost, format!("needs {cost} tok, remaining {remaining}/{budget}")),
            );
            stopped = true;
        } else {
            break;
        }
    }

    (items, used)
}

fn truncate_markdown_node(node: &Node, budget: usize) -> Option<(String, usize)> {
    const SUFFIX: &str = "...[truncated]";
    let min_line = format!("- **[{}] {}**: {}", node.id, node.title, SUFFIX);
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
        let candidate = format!(
            "- **[{}] {}**: {}{}",
            node.id,
            node.title,
            &node.content[..split_byte],
            SUFFIX
        );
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

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_output(
    format: CompileFormat,
    r_items: &[RenderedItem],
    x_items: &[RenderedItem],
    e_items: &[RenderedItem],
    c_items: &[RenderedItem],
) -> String {
    match format {
        CompileFormat::Markdown => {
            let fmt_lines = |items: &[RenderedItem]| -> String {
                if items.is_empty() {
                    "(none)".to_string()
                } else {
                    items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join("\n")
                }
            };
            format!(
                "## [MUST OBEY]\n{}\n\n## [AVOID]\n{}\n\n## [REFERENCE EXAMPLES]\n{}\n\n## [CONTEXT]\n{}",
                fmt_lines(r_items),
                fmt_lines(x_items),
                fmt_lines(e_items),
                fmt_lines(c_items),
            )
        }
        CompileFormat::Dense => {
            let mut blocks = Vec::new();
            let push_block = |blocks: &mut Vec<String>, label: &str, items: &[RenderedItem]| {
                if !items.is_empty() {
                    let lines: Vec<String> = items.iter().map(|i| format!("- {}", i.text)).collect();
                    blocks.push(format!("{label}:\n{}", lines.join("\n")));
                }
            };
            push_block(&mut blocks, "R", r_items);
            push_block(&mut blocks, "X", x_items);
            push_block(&mut blocks, "E", e_items);
            push_block(&mut blocks, "C", c_items);
            blocks.join("\n")
        }
        CompileFormat::Xml => {
            let mut out = String::from("<context>");
            if !r_items.is_empty() {
                out.push_str("<rules>");
                for i in r_items {
                    out.push_str("<r>");
                    out.push_str(&i.text);
                    out.push_str("</r>");
                }
                out.push_str("</rules>");
            }
            if !x_items.is_empty() {
                out.push_str("<avoid>");
                for i in x_items {
                    out.push_str("<x>");
                    out.push_str(&i.text);
                    out.push_str("</x>");
                }
                out.push_str("</avoid>");
            }
            if !e_items.is_empty() {
                out.push_str("<examples>");
                for i in e_items {
                    if let (Some(inp), Some(body)) = (&i.ex_input, &i.ex_output) {
                        out.push_str("<e in=\"");
                        out.push_str(&escape_xml_attr(inp));
                        out.push_str("\">");
                        out.push_str(body);
                        out.push_str("</e>");
                    } else {
                        out.push_str("<e>");
                        out.push_str(&i.text);
                        out.push_str("</e>");
                    }
                }
                out.push_str("</examples>");
            }
            if !c_items.is_empty() {
                out.push_str("<facts>");
                for i in c_items {
                    out.push_str("<c>");
                    out.push_str(&i.text);
                    out.push_str("</c>");
                }
                out.push_str("</facts>");
            }
            out.push_str("</context>");
            out
        }
    }
}
