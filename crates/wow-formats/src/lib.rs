//! `wow-formats` — ADT / WMO / M2 / WDT chunk parsers for TBC.
//!
//! Public types follow the on-disk chunks but in idiomatic Rust shapes.
//! Each format exposes a `parse(bytes: &[u8]) -> Result<…>` entry
//! point. Consumers only need geometry — vertex positions, triangle
//! indices, and a map/zone tag — so we omit textures, splines, and
//! animations.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("unexpected chunk magic {0:?} at offset {1}")]
    BadChunk([u8; 4], usize),
    #[error("unsupported {format} version {got} (expected {expected})")]
    Version { format: &'static str, got: u32, expected: u32 },
    #[error("truncated chunk {0:?}")]
    Truncated([u8; 4]),
}

pub mod adt;
pub mod wmo;
pub mod m2;
pub mod wdt;
pub mod chunk;

pub use adt::Adt;
pub use chunk::Chunk;
pub use m2::M2;
pub use wdt::Wdt;
pub use wmo::Wmo;

/// World-coordinate AABB — used by every loader to publish their
/// extent so the world-mesh stage can skip empty regions.
#[derive(Debug, Clone, Copy)]
pub struct Aabb {
    pub min: glam::Vec3,
    pub max: glam::Vec3,
}

impl Aabb {
    pub fn empty() -> Self {
        Self {
            min: glam::Vec3::splat(f32::INFINITY),
            max: glam::Vec3::splat(f32::NEG_INFINITY),
        }
    }

    pub fn expand(&mut self, p: glam::Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    pub fn union(&self, other: &Aabb) -> Aabb {
        Aabb {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn size(&self) -> glam::Vec3 {
        self.max - self.min
    }
}
