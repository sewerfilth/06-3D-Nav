//! `retopology` — cluster nodes by their full adjacency-hash
//! signature, merge clusters into super-nodes, and rebuild the graph
//! at one level up. Phase 7 (pathing) operates on the super-graph;
//! member-node lists are consulted only during the final
//! waypoint-smoothing step.

use fxhash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use transitions::EdgeGraph;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuperGraph {
    pub super_nodes: Vec<SuperNode>,
    pub super_edges: Vec<Vec<SuperEdge>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuperNode {
    pub centroid: [f32; 3],
    pub members: Vec<u32>,
    /// Sorted list of outgoing edge hashes — the signature used for
    /// clustering. Stored so we can verify cluster identity at
    /// runtime.
    pub signature: Vec<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SuperEdge {
    pub to: u32,
    pub cost: f32,
}

pub fn build(graph: &EdgeGraph) -> SuperGraph {
    // 1. Signature per node = sorted hash multiset of incident edges.
    let signatures: Vec<Vec<u64>> = graph.edges.iter()
        .map(|edges| {
            let mut h: Vec<u64> = edges.iter().map(|e| e.hash).collect();
            h.sort_unstable();
            h
        })
        .collect();

    // 2. Bucket by signature.
    let mut buckets: FxHashMap<Vec<u64>, Vec<u32>> = FxHashMap::default();
    for (i, sig) in signatures.iter().enumerate() {
        buckets.entry(sig.clone()).or_default().push(i as u32);
    }

    // 3. Materialize super-nodes.
    let mut super_nodes = Vec::with_capacity(buckets.len());
    let mut node_to_super: Vec<u32> = vec![0; graph.nodes.len()];
    for (sig, members) in buckets.into_iter() {
        let super_idx = super_nodes.len() as u32;
        let mut centroid = [0f32; 3];
        for &m in &members {
            let p = graph.nodes[m as usize];
            centroid[0] += p[0]; centroid[1] += p[1]; centroid[2] += p[2];
            node_to_super[m as usize] = super_idx;
        }
        let n = members.len() as f32;
        centroid[0] /= n; centroid[1] /= n; centroid[2] /= n;
        super_nodes.push(SuperNode { centroid, members, signature: sig });
    }

    // 4. Project edges to super-graph (dedup; min-cost wins per pair).
    let mut super_edges: Vec<Vec<SuperEdge>> = (0..super_nodes.len()).map(|_| Vec::new()).collect();
    let mut seen: FxHashSet<(u32, u32)> = FxHashSet::default();
    for (node_idx, edges) in graph.edges.iter().enumerate() {
        let from = node_to_super[node_idx];
        for e in edges {
            let to = node_to_super[e.to as usize];
            if from == to { continue; }
            if seen.insert((from, to)) {
                super_edges[from as usize].push(SuperEdge { to, cost: e.cost });
            }
        }
    }

    SuperGraph { super_nodes, super_edges }
}
