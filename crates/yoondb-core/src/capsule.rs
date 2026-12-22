use std::fmt::Write as _;

use crate::model::{NodeStatus, Snapshot, SnapshotDiff};

/// 브랜치 최신 스냅샷을 에이전트 핸드오프용 Spartan Markdown 캡슐로 렌더링
pub fn render_snapshot_capsule(branch: &str, snap: &Snapshot) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# YoonDB Capsule (branch: `{branch}`, commit: `{}`)",
        snap.commit_id
    );
    let _ = writeln!(
        out,
        "- Nodes: {} | Edges: {}\n",
        snap.nodes.len(),
        snap.edges.len()
    );

    let active: Vec<_> = snap
        .nodes
        .values()
        .filter(|n| n.status == NodeStatus::Active)
        .collect();
    let inactive: Vec<_> = snap
        .nodes
        .values()
        .filter(|n| n.status != NodeStatus::Active && !crate::proposal::is_proposal(n))
        .collect();

    if !active.is_empty() {
        out.push_str("## Active State\n");
        for node in active {
            let tags = if node.tags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", node.tags.join(", "))
            };
            let _ = writeln!(
                out,
                "- **[{}:{}]** `{}` — {}{tags}\n  {}",
                node.project,
                format!("{:?}", node.node_type).to_lowercase(),
                node.id,
                node.title,
                node.content.replace('\n', "\n  ")
            );
        }
        out.push('\n');
    }

    if !inactive.is_empty() {
        out.push_str("## Superseded / Archived\n");
        for node in inactive {
            let _ = writeln!(
                out,
                "- `{}` ({:?}) — {}",
                node.id, node.status, node.title
            );
        }
        out.push('\n');
    }

    if !snap.edges.is_empty() {
        out.push_str("## Relations\n");
        for edge in snap.edges.values() {
            let _ = writeln!(
                out,
                "- `{}` --({:?})--> `{}`",
                edge.from_node_id, edge.edge_type, edge.to_node_id
            );
        }
    }

    out
}

/// 두 커밋 시점 간 변경점만 압축한 Delta Markdown 캡슐 생성
pub fn render_diff_capsule(diff: &SnapshotDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# YoonDB Diff Capsule (`{}` -> `{}`)\n",
        diff.from_commit, diff.to_commit
    );

    if !diff.added_nodes.is_empty() {
        out.push_str("## Added\n");
        for n in &diff.added_nodes {
            let _ = writeln!(out, "- **+ `{}`** [{}] {}: {}", n.id, n.project, n.title, n.content);
        }
        out.push('\n');
    }

    if !diff.modified_nodes.is_empty() {
        out.push_str("## Modified\n");
        for m in &diff.modified_nodes {
            let _ = writeln!(
                out,
                "- **~ `{}`** ({:?} -> {:?}) {}: {}",
                m.node_id, m.before.status, m.after.status, m.after.title, m.after.content
            );
        }
        out.push('\n');
    }

    if !diff.removed_nodes.is_empty() {
        out.push_str("## Removed\n");
        for n in &diff.removed_nodes {
            let _ = writeln!(out, "- **- `{}`** {}", n.id, n.title);
        }
        out.push('\n');
    }

    if !diff.added_edges.is_empty() || !diff.removed_edges.is_empty() {
        out.push_str("## Edge Changes\n");
        for e in &diff.added_edges {
            let _ = writeln!(out, "- **+** `{}` --({:?})--> `{}`", e.from_node_id, e.edge_type, e.to_node_id);
        }
        for e in &diff.removed_edges {
            let _ = writeln!(out, "- **-** `{}` --({:?})--> `{}`", e.from_node_id, e.edge_type, e.to_node_id);
        }
    }

    out
}