//! Semantic landmarks and regime-aware queries.
//!
//! The path planner picks a *regime* based on where the agent is and
//! where the goal is. Each regime has its own solver:
//!
//!   Ground — cmangos Detour mmaps (2.5D); walking + swimming-shore
//!   Air    — 3D cavity graph (this project's Phase 1–7); flying
//!   Water  — buoyant graph + surface-level fast path; swimming
//!   Open   — no graph, parametric line + bound checks; open-ocean
//!            travel, open-air glides between known anchors
//!
//! **Landmarks** are the semantic anchors that let high-level intents
//! ("let's hit the nearest beach", "head for shore", "fly to the
//! nearest mountain peak") resolve to a world point without the LLM
//! knowing coordinates. Each landmark is tagged with the regimes that
//! *reach* it cheaply, so the planner picks the right solver
//! automatically.
//!
//! Coastal is the first concrete landmark — the boundary between land
//! and water. Useful from any regime:
//!   - Water → coastal point = swim to shore
//!   - Ground → coastal point = walk to the beach
//!   - Air → coastal point = land at the waterline
//!   - Open → coastal point = aim for the nearest landmass
//!
//! Pattern is identical for the next ones (peaks, road junctions,
//! flight masters, cave mouths, settlement gates).

use glam::Vec3;
use rstar::{PointDistance, RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Regime {
    Ground,
    Air,
    Water,
    Open,
}

bitflags::bitflags! {
    /// Which regimes can reach a landmark cheaply. A coastal point is
    /// reachable from all four; a mountain peak primarily from Air and
    /// (with effort) Ground; a flight master only from Ground (you
    /// can't land your mount on the FM itself in TBC mechanics).
    #[derive(Default, Clone, Copy, Debug, Serialize, Deserialize)]
    pub struct RegimeMask: u8 {
        const GROUND = 0b0001;
        const AIR    = 0b0010;
        const WATER  = 0b0100;
        const OPEN   = 0b1000;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LandmarkKind {
    /// Land ↔ water boundary point.
    Coastal,
    /// Local elevation maximum on land.
    Peak,
    /// Road / path intersection.
    RoadJunction,
    /// Flight master NPC location (cross-references DBC taxi nodes).
    FlightMaster,
    /// Cave / dungeon / building entrance.
    Portal,
    /// Town / settlement gate.
    Gate,
    /// Deep-water marker — useful from Water/Open when fishing or
    /// swimming-to-depth makes sense.
    DeepWater,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Landmark {
    pub kind: LandmarkKind,
    /// Map ID (0=EK, 1=Kalimdor, 530=Outland, …)
    pub map: u32,
    pub pos: Vec3,
    /// Optional human label ("Northshore", "Booty Bay docks").
    pub name: Option<String>,
    /// Which regimes can reach this landmark cheaply.
    pub regimes: RegimeMask,
    /// Optional metadata: faction filter, level requirement,
    /// associated zone id, etc.
    pub tags: Vec<String>,
}

impl RTreeObject for Landmark {
    type Envelope = AABB<[f32; 3]>;
    fn envelope(&self) -> Self::Envelope {
        AABB::from_point([self.pos.x, self.pos.y, self.pos.z])
    }
}

impl PointDistance for Landmark {
    fn distance_2(&self, p: &[f32; 3]) -> f32 {
        let dx = self.pos.x - p[0];
        let dy = self.pos.y - p[1];
        let dz = self.pos.z - p[2];
        dx * dx + dy * dy + dz * dz
    }
}

/// Per-map landmark index. Each map gets its own R-tree per kind so
/// queries don't filter across categories at lookup time.
pub struct LandmarkIndex {
    /// Outer key = (map_id, kind). Inner = R-tree of that kind on
    /// that map.
    by_map_kind: fxhash::FxHashMap<(u32, LandmarkKind), RTree<Landmark>>,
}

impl LandmarkIndex {
    pub fn build(landmarks: Vec<Landmark>) -> Self {
        let mut grouped: fxhash::FxHashMap<(u32, LandmarkKind), Vec<Landmark>> = Default::default();
        for l in landmarks {
            grouped.entry((l.map, l.kind)).or_default().push(l);
        }
        let mut by_map_kind = fxhash::FxHashMap::default();
        for (k, v) in grouped {
            by_map_kind.insert(k, RTree::bulk_load(v));
        }
        Self { by_map_kind }
    }

    /// Closest landmark of `kind` on `map` to `p`, optionally
    /// restricted to landmarks reachable in `from_regime`.
    pub fn closest(
        &self,
        map: u32,
        kind: LandmarkKind,
        p: Vec3,
        from_regime: Option<Regime>,
    ) -> Option<&Landmark> {
        let tree = self.by_map_kind.get(&(map, kind))?;
        match from_regime {
            None => tree.nearest_neighbor(&[p.x, p.y, p.z]),
            Some(r) => {
                let want = regime_flag(r);
                tree.nearest_neighbor_iter(&[p.x, p.y, p.z])
                    .find(|l| l.regimes.contains(want))
            }
        }
    }

    /// k closest landmarks. Use for "give me three options, pick the
    /// one whose downstream travel is cheapest."
    pub fn k_closest(
        &self,
        map: u32,
        kind: LandmarkKind,
        p: Vec3,
        k: usize,
        from_regime: Option<Regime>,
    ) -> Vec<&Landmark> {
        let Some(tree) = self.by_map_kind.get(&(map, kind)) else {
            return Vec::new();
        };
        let it = tree.nearest_neighbor_iter(&[p.x, p.y, p.z]);
        match from_regime {
            None => it.take(k).collect(),
            Some(r) => {
                let want = regime_flag(r);
                it.filter(|l| l.regimes.contains(want)).take(k).collect()
            }
        }
    }

    /// All landmarks of a kind within a radius. Use for area queries
    /// ("show me every flight master within 500y").
    pub fn within_radius(
        &self,
        map: u32,
        kind: LandmarkKind,
        p: Vec3,
        radius: f32,
        from_regime: Option<Regime>,
    ) -> Vec<&Landmark> {
        let Some(tree) = self.by_map_kind.get(&(map, kind)) else {
            return Vec::new();
        };
        let r2 = radius * radius;
        let envelope = AABB::from_corners(
            [p.x - radius, p.y - radius, p.z - radius],
            [p.x + radius, p.y + radius, p.z + radius],
        );
        let want = from_regime.map(regime_flag);
        tree.locate_in_envelope(&envelope)
            .filter(|l| {
                let dx = l.pos.x - p.x;
                let dy = l.pos.y - p.y;
                let dz = l.pos.z - p.z;
                dx * dx + dy * dy + dz * dz <= r2
            })
            .filter(|l| want.map_or(true, |w| l.regimes.contains(w)))
            .collect()
    }
}

fn regime_flag(r: Regime) -> RegimeMask {
    match r {
        Regime::Ground => RegimeMask::GROUND,
        Regime::Air => RegimeMask::AIR,
        Regime::Water => RegimeMask::WATER,
        Regime::Open => RegimeMask::OPEN,
    }
}

// ---------------------------------------------------------------------------
// Coastal extraction — first concrete landmark generator.
// ---------------------------------------------------------------------------

pub mod coastal;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<Landmark> {
        vec![
            Landmark {
                kind: LandmarkKind::Coastal,
                map: 1,
                pos: Vec3::new(100.0, 0.0, 0.0),
                name: Some("Durotar shore".into()),
                regimes: RegimeMask::GROUND | RegimeMask::WATER | RegimeMask::AIR,
                tags: vec![],
            },
            Landmark {
                kind: LandmarkKind::Coastal,
                map: 1,
                pos: Vec3::new(500.0, 0.0, 0.0),
                name: Some("Echo Isles tip".into()),
                regimes: RegimeMask::WATER | RegimeMask::OPEN,
                tags: vec![],
            },
            Landmark {
                kind: LandmarkKind::Peak,
                map: 1,
                pos: Vec3::new(0.0, 200.0, 50.0),
                name: Some("Razor Hill summit".into()),
                regimes: RegimeMask::AIR | RegimeMask::GROUND,
                tags: vec![],
            },
        ]
    }

    #[test]
    fn closest_coastal_filters_by_regime() {
        let idx = LandmarkIndex::build(fixture());
        // From open-water, Echo Isles is reachable. Durotar shore is
        // closer in absolute distance but not tagged for OPEN regime,
        // so the filter picks Echo Isles.
        let near = idx
            .closest(1, LandmarkKind::Coastal, Vec3::new(120.0, 0.0, 0.0), Some(Regime::Open))
            .expect("should find one");
        assert_eq!(near.name.as_deref(), Some("Echo Isles tip"));
    }

    #[test]
    fn unrestricted_closest_picks_absolute_nearest() {
        let idx = LandmarkIndex::build(fixture());
        let near = idx
            .closest(1, LandmarkKind::Coastal, Vec3::new(120.0, 0.0, 0.0), None)
            .expect("should find one");
        assert_eq!(near.name.as_deref(), Some("Durotar shore"));
    }
}
