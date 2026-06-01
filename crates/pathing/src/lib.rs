//! `pathing` — A* over the super-graph with cost shaping for
//! altitude change, turn penalty, and clearance from geometry.

use glam::Vec3;
use retopology::SuperGraph;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CostWeights {
    /// Distance multiplier (baseline).
    pub distance: f32,
    /// Penalty per yard of altitude gain. Zero = pure distance.
    pub altitude_gain: f32,
    /// Penalty per radian of heading change.
    pub turn: f32,
    /// Penalty for nodes near geometry (read at sample-tag time).
    pub clearance: f32,
}

impl Default for CostWeights {
    fn default() -> Self {
        Self { distance: 1.0, altitude_gain: 0.5, turn: 0.2, clearance: 0.3 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathResult {
    pub waypoints: Vec<[f32; 3]>,
    pub total_cost: f32,
}

/// A* over `SuperGraph` from the super-node containing `start` to the
/// super-node containing `goal`. Smoothing is delegated to the
/// runtime layer.
pub fn a_star(graph: &SuperGraph, start: Vec3, goal: Vec3, w: CostWeights) -> Option<PathResult> {
    let start_idx = nearest_super(graph, start)?;
    let goal_idx = nearest_super(graph, goal)?;

    let result = pathfinding::prelude::astar(
        &start_idx,
        |&node| {
            graph.super_edges[node as usize].iter().map(move |e| {
                let from = Vec3::from(graph.super_nodes[node as usize].centroid);
                let to = Vec3::from(graph.super_nodes[e.to as usize].centroid);
                let cost = shape_cost(from, to, e.cost, w);
                (e.to, (cost * 1000.0) as u64)
            })
        },
        |&node| {
            let p = Vec3::from(graph.super_nodes[node as usize].centroid);
            ((p - goal).length() * 1000.0) as u64
        },
        |&node| node == goal_idx,
    )?;

    let waypoints = result.0.iter()
        .map(|&i| graph.super_nodes[i as usize].centroid)
        .collect();
    Some(PathResult {
        waypoints,
        total_cost: (result.1 as f32) / 1000.0,
    })
}

fn nearest_super(graph: &SuperGraph, p: Vec3) -> Option<u32> {
    graph.super_nodes.iter().enumerate()
        .map(|(i, n)| (i as u32, (Vec3::from(n.centroid) - p).length_squared()))
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
        .map(|(i, _)| i)
}

fn shape_cost(from: Vec3, to: Vec3, base: f32, w: CostWeights) -> f32 {
    let delta = to - from;
    let alt_gain = delta.z.max(0.0);
    base * w.distance + alt_gain * w.altitude_gain
    // Turn / clearance penalties wire in once we thread heading +
    // per-node clearance through the search frontier.
}
