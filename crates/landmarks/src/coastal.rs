//! Coastal landmark generation — extract land/water boundary points
//! from ADT MCLQ patches (or the cavity grid's water voxels) and
//! emit them as `LandmarkKind::Coastal` with regime mask
//! `GROUND | WATER | AIR`.
//!
//! This is a stub; the real impl walks ADT tiles, builds a 2D mask
//! of "water vs land", finds boundary cells, and clusters them into
//! representative shoreline points.

use glam::Vec3;

use crate::{Landmark, LandmarkKind, RegimeMask};

pub fn from_water_mask_iter<I>(map: u32, iter: I) -> Vec<Landmark>
where I: IntoIterator<Item = Vec3>
{
    iter.into_iter()
        .map(|p| Landmark {
            kind: LandmarkKind::Coastal,
            map,
            pos: p,
            name: None,
            regimes: RegimeMask::GROUND | RegimeMask::WATER | RegimeMask::AIR,
            tags: vec![],
        })
        .collect()
}
