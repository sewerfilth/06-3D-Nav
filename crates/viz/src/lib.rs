//! `viz` — visualize the data flowing through each pipeline phase.
//!
//! Two output paths:
//!
//! - **Export** (always available): write `.obj` and `.gltf` files
//!   that any tool can open — Blender, macOS Preview, the online
//!   gltf-viewer at <https://gltf-viewer.donmccurdy.com>, Substance,
//!   Houdini. Useful for diffing renderings, sharing screenshots,
//!   inspecting one tile / one continent / one super-node cluster.
//!
//! - **Embedded viewer** (`--features viewer`): an interactive
//!   three-d / winit window with mouse-orbit camera. Walks the mesh,
//!   the cavity (semi-transparent), the sample points, the edge
//!   graph, and the super-node centroids — toggleable layers. Useful
//!   during pipeline iteration when you don't want to round-trip
//!   through Blender for each tweak.
//!
//! Both paths take the same `Scene` input so a CI step can export
//! goldens that a designer can later open interactively.

use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use cavity::OccupancyGrid;
use retopology::SuperGraph;
use transitions::EdgeGraph;
use world_mesh::TriMesh;

#[derive(Debug, Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// A render-ready scene. Each layer is independent and toggleable;
/// the exporter emits one named node per layer so consumers can show
/// or hide them downstream.
#[derive(Default)]
pub struct Scene {
    pub terrain: Option<TriMesh>,
    pub wmo_solids: Option<TriMesh>,
    pub m2_solids: Option<TriMesh>,
    pub cavity_voxels: Option<VoxelCloud>,
    pub sample_points: Vec<[f32; 3]>,
    pub edges: Option<EdgeGraph>,
    pub super_nodes: Option<SuperGraph>,
    pub path_polyline: Vec<[f32; 3]>,
}

/// Sparse point cloud of empty voxels — much cheaper than rendering
/// the full grid as cubes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoxelCloud {
    pub points: Vec<[f32; 3]>,
    pub voxel_size: f32,
}

impl VoxelCloud {
    /// Pull a sparse view of empty voxels for visualization.
    /// Downsampled — every Nth voxel keeps the cloud tractable
    /// (a 5000-yard continent at 2y is 15B voxels, too many to render).
    pub fn from_grid_sparse(grid: &OccupancyGrid, stride: u32) -> Self {
        let mut points = Vec::new();
        let s = stride.max(1);
        for z in (0..grid.dims[2]).step_by(s as usize) {
            for y in (0..grid.dims[1]).step_by(s as usize) {
                for x in (0..grid.dims[0]).step_by(s as usize) {
                    if !grid.get(x, y, z) {
                        points.push(grid.voxel_centroid(x, y, z).to_array());
                    }
                }
            }
        }
        Self { points, voxel_size: grid.voxel_size * (s as f32) }
    }
}

pub mod obj;
pub mod gltf;

#[cfg(feature = "viewer")]
pub mod viewer;

/// Convenience: write a Scene out as both `.obj` and `.gltf` at the
/// given basename. Drop-in for `nav export-mesh`.
pub fn write_scene(scene: &Scene, basename: impl AsRef<Path>) -> Result<(), Error> {
    let basename = basename.as_ref();
    obj::write(scene, basename.with_extension("obj"))?;
    gltf::write(scene, basename.with_extension("gltf"))?;
    Ok(())
}
