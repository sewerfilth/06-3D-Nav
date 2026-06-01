//! 2.5D ↔ 3D bridge.
//!
//! cmangos's existing Detour mmaps cover everything pal can walk; this
//! crate's air graph covers what she can fly. They're not separate
//! worlds — they're two views of the same world that share a boundary
//! where the air meets the ground.
//!
//! A **bridge node** is an air-graph node within `H_ground` of the
//! ground surface, paired with the nearest mmap polygon. Crossing a
//! bridge is a takeoff (ground → air) or a landing (air → ground).
//! Bidirectional by construction: each bridge holds back-references
//! both ways.
//!
//! Path planning becomes mode-agnostic:
//!   - same mode at both ends → single-graph A*
//!   - mode change → A* on ground to the cheapest takeoff bridge,
//!     A* in air to the cheapest landing bridge, A* on ground to goal
//!   - leg cost shaping makes bridge-crossings expensive enough that
//!     short trips stay grounded
//!
//! This crate doesn't *own* either graph — it owns the cross-references.

use glam::Vec3;
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};

/// A bridge node — one air-graph node tied to one mmap poly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bridge {
    /// Air-graph node ID (assigned by the 3D pipeline).
    pub air_node: u32,
    /// Detour poly reference, as cmangos exposes it via PolyRef64.
    /// Stored as opaque u64 — the runtime side resolves it.
    pub mmap_poly_ref: u64,
    /// World coordinates of the touchdown / liftoff point.
    pub touchdown: Vec3,
    /// Cost penalty for crossing this bridge. Higher = stronger
    /// preference for the other mode.
    pub crossing_cost: f32,
}

impl RTreeObject for Bridge {
    type Envelope = AABB<[f32; 3]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point([self.touchdown.x, self.touchdown.y, self.touchdown.z])
    }
}

impl PointDistance for Bridge {
    fn distance_2(&self, p: &[f32; 3]) -> f32 {
        let dx = self.touchdown.x - p[0];
        let dy = self.touchdown.y - p[1];
        let dz = self.touchdown.z - p[2];
        dx * dx + dy * dy + dz * dz
    }
}

/// A region-scoped collection of bridges, queryable by world position.
/// Each map / continent has its own bridge index, loaded with the
/// streaming region in nav-runtime.
#[derive(Default)]
pub struct BridgeIndex {
    tree: RTree<Bridge>,
}

impl BridgeIndex {
    pub fn build(bridges: Vec<Bridge>) -> Self {
        Self { tree: RTree::bulk_load(bridges) }
    }

    /// Nearest bridge to a world point — used at takeoff resolve
    /// ("from this ground spot, where's the closest place to lift off")
    /// and at landing resolve ("for this air node, where do I touch
    /// down").
    pub fn nearest(&self, p: Vec3) -> Option<&Bridge> {
        self.tree.nearest_neighbor(&[p.x, p.y, p.z])
    }

    /// K nearest, for tie-breaking on cost (we may prefer a more
    /// expensive bridge that lands closer to the actual goal).
    pub fn k_nearest(&self, p: Vec3, k: usize) -> Vec<&Bridge> {
        self.tree.nearest_neighbor_iter(&[p.x, p.y, p.z]).take(k).collect()
    }
}

/// A single leg of a unified path. The runtime turns a sequence of
/// these into a polyline pal walks or flies based on the mode flag.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LegMode {
    Ground,
    Air,
    /// Pal transitions modes here. The `entering` flag tells the
    /// movement controller to play a takeoff vs landing animation.
    Bridge { entering: BridgeDirection },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum BridgeDirection {
    /// Ground → air. Takeoff.
    Liftoff,
    /// Air → ground. Land.
    Touchdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Leg {
    pub from: Vec3,
    pub to: Vec3,
    pub mode: LegMode,
}

/// A fully-planned path across the bridge: zero or more ground legs,
/// the lift-off, the air-graph legs, the landing, and the trailing
/// ground legs. The runtime emits these as a single polyline to pal's
/// movement controller.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnifiedPath {
    pub legs: Vec<Leg>,
}

impl UnifiedPath {
    pub fn is_empty(&self) -> bool {
        self.legs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn k_nearest_returns_requested_count() {
        let bridges = (0..5)
            .map(|i| Bridge {
                air_node: i,
                mmap_poly_ref: i as u64,
                touchdown: Vec3::new(i as f32, 0.0, 0.0),
                crossing_cost: 1.0,
            })
            .collect();
        let idx = BridgeIndex::build(bridges);
        let near = idx.k_nearest(Vec3::ZERO, 3);
        assert_eq!(near.len(), 3);
        // sorted by distance: 0, 1, 2
        assert_eq!(near[0].air_node, 0);
        assert_eq!(near[1].air_node, 1);
        assert_eq!(near[2].air_node, 2);
    }
}
