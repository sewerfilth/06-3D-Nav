//! `sampling` — pick navigation nodes inside the cavity. Two
//! strategies:
//!
//!   - `voxel_centroid` — every empty voxel becomes a node. Dense,
//!     deterministic; suits real-time replanning.
//!   - `poisson_disk` — blue-noise 3D sampling with a minimum-distance
//!     constraint. Sparser, better motion quality; default for
//!     pre-baked graphs.
//!
//! Both return a vector of world points with no graph structure yet —
//! Phase 5 builds the edges.

use cavity::OccupancyGrid;
use glam::Vec3;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamplePoints {
    pub points: Vec<[f32; 3]>,
    pub voxel_size: f32,
}

pub fn voxel_centroid(grid: &OccupancyGrid) -> SamplePoints {
    let mut points = Vec::new();
    for z in 0..grid.dims[2] {
        for y in 0..grid.dims[1] {
            for x in 0..grid.dims[0] {
                if !grid.get(x, y, z) {
                    points.push(grid.voxel_centroid(x, y, z).to_array());
                }
            }
        }
    }
    SamplePoints { points, voxel_size: grid.voxel_size }
}

/// Poisson-disk via Bridson's algorithm. Stub returns the voxel
/// centroid output for now — same shape, easier to swap later.
pub fn poisson_disk(grid: &OccupancyGrid, _min_dist: f32) -> SamplePoints {
    voxel_centroid(grid)
}

/// Enforce a minimum clearance from geometry — drop samples whose
/// nearest occupied voxel is within `clearance` voxels.
pub fn enforce_clearance(samples: &mut SamplePoints, grid: &OccupancyGrid, clearance: f32) {
    let r = (clearance / grid.voxel_size).ceil() as i32;
    samples.points.retain(|p| {
        let Some((cx, cy, cz)) = grid.world_to_voxel(Vec3::from(*p)) else { return false };
        for dz in -r..=r {
            for dy in -r..=r {
                for dx in -r..=r {
                    let (x, y, z) = (cx as i32 + dx, cy as i32 + dy, cz as i32 + dz);
                    if x < 0 || y < 0 || z < 0 { continue; }
                    if (x as u32) >= grid.dims[0] || (y as u32) >= grid.dims[1] || (z as u32) >= grid.dims[2] { continue; }
                    if grid.get(x as u32, y as u32, z as u32) { return false; }
                }
            }
        }
        true
    });
}
