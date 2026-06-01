//! `cavity` — voxel-based air-cavity extraction.
//!
//! Instead of mesh CSG (fragile + slow on continent-sized soups), we
//! rasterize the union of terrain + WMO + M2 into a 3D occupancy
//! grid. The air cavity is `!occupied`. This naturally feeds Phase 4
//! (sampling) and sidesteps the watertightness problem.

use glam::{IVec3, Vec3};
use serde::{Deserialize, Serialize};

use world_mesh::TriMesh;

/// Grid quantization in yards. 2.0 = ~2-yard voxels; tweak per memory
/// budget. A 5000×5000-yard continent at 2y resolution = 2500³ voxels
/// = ~15 GB raw — chunked + sparse in production.
pub const DEFAULT_VOXEL_SIZE: f32 = 2.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OccupancyGrid {
    pub origin: [f32; 3],
    pub voxel_size: f32,
    pub dims: [u32; 3],
    /// Packed bitset; bit `(z * dims[1] + y) * dims[0] + x`.
    pub bits: Vec<u64>,
}

impl OccupancyGrid {
    pub fn new(origin: Vec3, dims: IVec3, voxel_size: f32) -> Self {
        let total = dims.x.max(0) as u64 * dims.y.max(0) as u64 * dims.z.max(0) as u64;
        let words = ((total + 63) / 64) as usize;
        Self {
            origin: origin.to_array(),
            voxel_size,
            dims: [dims.x as u32, dims.y as u32, dims.z as u32],
            bits: vec![0u64; words],
        }
    }

    fn idx(&self, x: u32, y: u32, z: u32) -> usize {
        ((z * self.dims[1] + y) * self.dims[0] + x) as usize
    }

    pub fn set(&mut self, x: u32, y: u32, z: u32, occupied: bool) {
        let i = self.idx(x, y, z);
        let word = i / 64;
        let bit = i % 64;
        if word >= self.bits.len() { return; }
        if occupied { self.bits[word] |= 1u64 << bit; }
        else        { self.bits[word] &= !(1u64 << bit); }
    }

    pub fn get(&self, x: u32, y: u32, z: u32) -> bool {
        let i = self.idx(x, y, z);
        let word = i / 64;
        let bit = i % 64;
        if word >= self.bits.len() { return false; }
        (self.bits[word] >> bit) & 1 == 1
    }

    /// World position → voxel coordinate.
    pub fn world_to_voxel(&self, p: Vec3) -> Option<(u32, u32, u32)> {
        let local = (p - Vec3::from(self.origin)) / self.voxel_size;
        let (x, y, z) = (local.x.floor(), local.y.floor(), local.z.floor());
        if x < 0.0 || y < 0.0 || z < 0.0 { return None; }
        let (x, y, z) = (x as u32, y as u32, z as u32);
        if x >= self.dims[0] || y >= self.dims[1] || z >= self.dims[2] { return None; }
        Some((x, y, z))
    }

    /// Voxel centroid in world space.
    pub fn voxel_centroid(&self, x: u32, y: u32, z: u32) -> Vec3 {
        let o = Vec3::from(self.origin);
        let s = self.voxel_size;
        o + Vec3::new((x as f32 + 0.5) * s, (y as f32 + 0.5) * s, (z as f32 + 0.5) * s)
    }
}

/// Rasterize a triangle mesh into the occupancy grid (per-triangle
/// AABB voxel-traversal). Stub: caller passes the empty mesh and we
/// no-op. The real impl uses parry3d's `parry3d::shape::Triangle` and
/// AABB overlap tests.
pub fn rasterize(_mesh: &TriMesh, _grid: &mut OccupancyGrid) {
    // TODO: triangle-AABB voxel rasterization
}
