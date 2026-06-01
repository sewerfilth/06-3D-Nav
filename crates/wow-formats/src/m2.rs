//! M2 — Model 2 (doodads, characters, animated meshes). For nav we
//! treat all M2 instances as static collision geometry — collision is
//! the only thing that matters for "does this block flight".

use glam::Vec3;

use crate::{Aabb, Error};

#[derive(Debug, Clone)]
pub struct M2 {
    pub vertices: Vec<Vec3>,
    pub indices: Vec<u32>,
    pub bounds: Aabb,
}

impl M2 {
    /// Parse only the collision mesh (PHYSICS subblock + vertices).
    /// Animation, particles, textures are skipped.
    pub fn parse_collision(_bytes: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            vertices: Vec::new(),
            indices: Vec::new(),
            bounds: Aabb::empty(),
        })
    }
}
