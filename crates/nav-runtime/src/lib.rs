//! `nav-runtime` — the consumer-facing query API.
//!
//! Open a baked `world.nav`, ask for a path between two world points,
//! get back a unified polyline of legs in the correct regime. Designed
//! to be embedded by any tool that needs flight planning over TBC data:
//! bot middleware, simulators, world authoring tools, model viewers.
//!
//! ```no_run
//! use nav_runtime::Planner;
//! use glam::Vec3;
//! let planner = Planner::open("world.nav")?;
//! let path = planner.plan(
//!     1,  // map_id
//!     Vec3::new(1318.0, -4641.0, 56.0),  // Orgrimmar zep tower
//!     Vec3::new(2055.0,   286.0, 97.0),  // Undercity zep tower
//! )?;
//! for leg in &path.legs {
//!     println!("{:?}: {:?} → {:?}", leg.mode, leg.from, leg.to);
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::fs::File;
use std::path::Path;

use glam::Vec3;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use mmap_bridge::{BridgeIndex, Leg, LegMode, UnifiedPath};
pub use mmap_bridge;
pub use landmarks;
use landmarks::LandmarkIndex;
use pathing::CostWeights;
use retopology::SuperGraph;

pub mod cabi;

#[derive(Debug, Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] bincode::Error),
    #[error("compression: {0}")]
    Compression(String),
    #[error("no path between {from:?} and {to:?}")]
    NoPath { from: [f32; 3], to: [f32; 3] },
    #[error("unknown map id {0}")]
    UnknownMap(u32),
}

/// On-disk format for the baked navigation data. zstd-compressed
/// bincode of this struct.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NavData {
    pub version: u32,
    pub maps: Vec<MapData>,
}

pub const NAV_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct MapData {
    pub map_id: u32,
    pub name: String,
    pub air_graph: SuperGraph,
    /// Bridge nodes serialized as a vec; reconstituted into the rtree
    /// at load time.
    pub bridges: Vec<mmap_bridge::Bridge>,
    pub landmarks: Vec<landmarks::Landmark>,
}

/// The query API. Open once, query many times — clone-cheap; the
/// heavy state lives behind an `Arc` internally so multiple threads
/// can share a `Planner`.
pub struct Planner {
    inner: std::sync::Arc<PlannerInner>,
}

struct PlannerInner {
    maps: std::collections::HashMap<u32, MapRuntime>,
}

struct MapRuntime {
    name: String,
    air_graph: SuperGraph,
    /// Reserved for Phase 7b cross-graph queries (`UnifiedPath`
    /// composition spanning ground/air/water). Exposed via
    /// `Planner::bridges()` once ground/water solvers wire in.
    #[allow(dead_code)]
    bridge_index: BridgeIndex,
    landmark_index: LandmarkIndex,
}

impl Planner {
    /// Open a baked `world.nav` file. The file may contain any
    /// number of maps — Azeroth alone, or every TBC continent in one
    /// artifact. Use this when the dataset fits comfortably in RAM
    /// (typical: ~150 MB compressed per continent).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let file = File::open(path.as_ref())?;
        let dec = zstd::stream::read::Decoder::new(file).map_err(|e| Error::Compression(e.to_string()))?;
        let nav: NavData = bincode::deserialize_from(dec)?;
        Self::from_nav(nav)
    }

    /// Open every `world.nav` / `map-*.nav` file in a directory and
    /// union the maps into one planner. Use this when each map is
    /// baked to its own file — better for incremental rebakes and
    /// for environments where you only ship a subset.
    pub fn open_dir(dir: impl AsRef<Path>) -> Result<Self, Error> {
        let mut nav = NavData { version: NAV_FORMAT_VERSION, maps: Vec::new() };
        for entry in std::fs::read_dir(dir.as_ref())? {
            let entry = entry?;
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("nav") { continue; }
            let file = File::open(&p)?;
            let dec = zstd::stream::read::Decoder::new(file)
                .map_err(|e| Error::Compression(e.to_string()))?;
            let partial: NavData = bincode::deserialize_from(dec)?;
            nav.maps.extend(partial.maps);
        }
        Self::from_nav(nav)
    }

    /// Open from already-decoded `NavData` — useful for tests and
    /// pipelines that hold the data in memory.
    pub fn from_nav(nav: NavData) -> Result<Self, Error> {
        let mut maps = std::collections::HashMap::new();
        for m in nav.maps {
            let bridge_index = BridgeIndex::build(m.bridges);
            let landmark_index = LandmarkIndex::build(m.landmarks);
            maps.insert(m.map_id, MapRuntime {
                name: m.name,
                air_graph: m.air_graph,
                bridge_index,
                landmark_index,
            });
        }
        Ok(Self { inner: std::sync::Arc::new(PlannerInner { maps }) })
    }

    /// Plan a path on a single map. Returns a unified polyline mixing
    /// ground/air/water legs.
    pub fn plan(&self, map_id: u32, start: Vec3, goal: Vec3) -> Result<UnifiedPath, Error> {
        self.plan_weighted(map_id, start, goal, CostWeights::default())
    }

    pub fn plan_weighted(
        &self,
        map_id: u32,
        start: Vec3,
        goal: Vec3,
        weights: CostWeights,
    ) -> Result<UnifiedPath, Error> {
        let map = self.inner.maps.get(&map_id).ok_or(Error::UnknownMap(map_id))?;

        // Air-graph path. Ground / water solvers slot in here as
        // separate calls once cmangos's Detour mmaps are wired via
        // mmap-bridge's PolyRef64 handles.
        let p = pathing::a_star(&map.air_graph, start, goal, weights)
            .ok_or(Error::NoPath { from: start.to_array(), to: goal.to_array() })?;

        let mut legs = Vec::with_capacity(p.waypoints.len().saturating_sub(1));
        for pair in p.waypoints.windows(2) {
            legs.push(Leg {
                from: Vec3::from(pair[0]),
                to: Vec3::from(pair[1]),
                mode: LegMode::Air,
            });
        }
        Ok(UnifiedPath { legs })
    }

    /// Look up a landmark on a map. Convenience over `landmarks::LandmarkIndex`.
    pub fn landmarks(&self, map_id: u32) -> Option<&LandmarkIndex> {
        self.inner.maps.get(&map_id).map(|m| &m.landmark_index)
    }

    /// Map name for logging / diagnostics.
    pub fn map_name(&self, map_id: u32) -> Option<&str> {
        self.inner.maps.get(&map_id).map(|m| m.name.as_str())
    }

    /// All loaded map ids.
    pub fn map_ids(&self) -> Vec<u32> {
        self.inner.maps.keys().copied().collect()
    }
}

impl Clone for Planner {
    fn clone(&self) -> Self { Self { inner: self.inner.clone() } }
}

/// Bake a `NavData` to disk (used by `nav-cli`).
pub fn write_nav(nav: &NavData, path: impl AsRef<Path>) -> Result<(), Error> {
    let file = File::create(path.as_ref())?;
    let enc = zstd::stream::write::Encoder::new(file, 9)
        .map_err(|e| Error::Compression(e.to_string()))?
        .auto_finish();
    bincode::serialize_into(enc, nav)?;
    Ok(())
}
