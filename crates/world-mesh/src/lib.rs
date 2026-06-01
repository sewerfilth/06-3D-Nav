//! `world-mesh` — merge per-tile / per-WMO / per-M2 chunks into a
//! unified triangle soup suitable for voxelization.
//!
//! Streaming-friendly: one tile at a time, accumulating into a
//! per-region builder so we never hold the entire continent at once.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use wow_formats::{Aabb, Adt};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TriMesh {
    pub vertices: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub bounds: AabbSerde,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct AabbSerde {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl From<Aabb> for AabbSerde {
    fn from(a: Aabb) -> Self {
        Self { min: a.min.to_array(), max: a.max.to_array() }
    }
}

impl TriMesh {
    pub fn push_triangle(&mut self, a: Vec3, b: Vec3, c: Vec3) {
        let base = self.vertices.len() as u32;
        self.vertices.push(a.to_array());
        self.vertices.push(b.to_array());
        self.vertices.push(c.to_array());
        self.indices.extend_from_slice(&[base, base + 1, base + 2]);
        let mut bb: Aabb = Aabb { min: self.bounds.min.into(), max: self.bounds.max.into() };
        bb.expand(a); bb.expand(b); bb.expand(c);
        self.bounds = bb.into();
    }

    pub fn append(&mut self, other: &TriMesh) {
        let off = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices.extend(other.indices.iter().map(|i| i + off));
        // bounds union
        let mine = Aabb { min: self.bounds.min.into(), max: self.bounds.max.into() };
        let theirs = Aabb { min: other.bounds.min.into(), max: other.bounds.max.into() };
        self.bounds = mine.union(&theirs).into();
    }

    pub fn tri_count(&self) -> usize { self.indices.len() / 3 }
}

/// Convert a parsed ADT into mesh form. Stub.
pub fn adt_to_mesh(_adt: &Adt) -> TriMesh {
    TriMesh::default()
}
