//! WDT — World Data Table. Tells us which ADT tiles exist for a map
//! (so we skip the 64×64 blind probe), and — for instance maps —
//! names the global WMO that holds the dungeon geometry.
//!
//! Layout (TBC):
//!   MVER  — version (18)
//!   MPHD  — header flags. bit 0x0001 = WMO-only map (no terrain).
//!   MAIN  — 64×64 grid of entries; each is two u32s (flags, asyncId).
//!           tile present ⇔ `flags & 1`.
//!   MWMO  — WMO-only maps only: filename of the root WMO.
//!   MODF  — WMO-only maps only: placement (position, rotation, etc).

use std::io::Cursor;
use byteorder::{LittleEndian, ReadBytesExt};
use glam::Vec3;

use crate::{chunk::ChunkIter, Error};

#[derive(Debug, Clone)]
pub struct Wdt {
    /// `tiles[y * 64 + x] = true` if an ADT exists at (x, y).
    pub tiles: Vec<bool>,
    /// True when the map has any ADT tiles (terrain).
    pub has_terrain: bool,
    /// True when MPHD flags bit 0 is set — the entire map is one WMO,
    /// no terrain. Dungeons/raids/battlegrounds are typically this.
    pub is_wmo_only: bool,
    /// Filenames listed in MWMO (instance maps reference a single WMO).
    pub global_wmos: Vec<String>,
    /// MODF placements for the global WMOs (instance maps only).
    pub global_wmo_placements: Vec<WdtWmoPlacement>,
}

#[derive(Debug, Clone)]
pub struct WdtWmoPlacement {
    pub name_id: u32,
    pub unique_id: u32,
    pub position: Vec3,
    pub rotation: Vec3,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
    pub flags: u16,
    pub doodad_set: u16,
    pub name_set: u16,
}

impl Wdt {
    pub fn mpq_path(map_internal_name: &str) -> String {
        format!("World\\Maps\\{m}\\{m}.wdt", m = map_internal_name)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut tiles = vec![false; 64 * 64];
        let mut has_terrain = false;
        let mut is_wmo_only = false;
        let mut global_wmos = Vec::new();
        let mut global_wmo_placements = Vec::new();

        for chunk in ChunkIter::new(bytes) {
            match &chunk.magic {
                b"MPHD" => {
                    if chunk.data.len() >= 4 {
                        let mut r = Cursor::new(chunk.data);
                        let flags = r.read_u32::<LittleEndian>().unwrap_or(0);
                        is_wmo_only = (flags & 0x0001) != 0;
                    }
                }
                b"MAIN" => {
                    // 64*64 entries × 8 bytes (flags, asyncId).
                    let mut r = Cursor::new(chunk.data);
                    for i in 0..(64 * 64) {
                        let flags = match r.read_u32::<LittleEndian>() { Ok(v) => v, Err(_) => break };
                        let _async_id = r.read_u32::<LittleEndian>().unwrap_or(0);
                        if (flags & 0x0001) != 0 {
                            tiles[i] = true;
                            has_terrain = true;
                        }
                    }
                }
                b"MWMO" => {
                    global_wmos = parse_stringblock(chunk.data);
                }
                b"MODF" => {
                    let mut r = Cursor::new(chunk.data);
                    while (r.position() as usize) + 64 <= chunk.data.len() {
                        let name_id   = r.read_u32::<LittleEndian>().unwrap_or(0);
                        let unique_id = r.read_u32::<LittleEndian>().unwrap_or(0);
                        let px = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let py = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let pz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let rx = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let ry = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let rz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let lx = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let ly = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let lz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let ux = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let uy = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let uz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let flags      = r.read_u16::<LittleEndian>().unwrap_or(0);
                        let doodad_set = r.read_u16::<LittleEndian>().unwrap_or(0);
                        let name_set   = r.read_u16::<LittleEndian>().unwrap_or(0);
                        let _padding   = r.read_u16::<LittleEndian>().unwrap_or(0);
                        global_wmo_placements.push(WdtWmoPlacement {
                            name_id, unique_id,
                            position: Vec3::new(px, py, pz),
                            rotation: Vec3::new(rx, ry, rz),
                            bounds_min: Vec3::new(lx, ly, lz),
                            bounds_max: Vec3::new(ux, uy, uz),
                            flags, doodad_set, name_set,
                        });
                    }
                }
                _ => {}
            }
        }

        Ok(Self { tiles, has_terrain, is_wmo_only, global_wmos, global_wmo_placements })
    }

    pub fn iter_present(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        (0..64usize).flat_map(move |y| {
            (0..64usize).filter_map(move |x| {
                if self.tiles[y * 64 + x] { Some((x as u32, y as u32)) } else { None }
            })
        })
    }
}

fn parse_stringblock(data: &[u8]) -> Vec<String> {
    data.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}
