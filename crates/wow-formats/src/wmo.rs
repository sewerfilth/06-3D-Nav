//! WMO — World Map Object. Architectural / instance geometry: caves,
//! cities, dungeons, raids, battlegrounds.
//!
//! Structure: a root `.wmo` (MOHD declares N groups) plus N sibling
//! `_NNN.wmo` group files. We need:
//!   - root.MOHD       — group count, bounding box
//!   - root.MOGN       — group name strings (debug)
//!   - group.MOVT      — vertices (Vec3 each)
//!   - group.MOVI      — triangle indices (u16 each, packed as 3-uples)
//!
//! Everything else (materials, lighting, BSP collision, portals) we
//! ignore for now. The triangle soup is plenty for the cavity-carving
//! phase to work with.

use byteorder::{LittleEndian, ReadBytesExt};
use glam::Vec3;
use std::io::Cursor;

use crate::{chunk::ChunkIter, Aabb, Error};

#[derive(Debug, Clone)]
pub struct Wmo {
    pub groups: Vec<WmoGroup>,
    pub portals: Vec<Portal>,
    pub bounds: Aabb,
    /// Number of groups declared by MOHD. The caller should request
    /// the matching `_NNN.wmo` files and call `parse_group` on each.
    pub group_count: u32,
    pub group_names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct WmoGroup {
    pub name: String,
    pub vertices: Vec<Vec3>,
    pub indices: Vec<u32>,
    pub bounds: Aabb,
    pub flags: u32,
    pub liquid: Option<LiquidPatch>,
}

/// Liquid patch on a WMO group. MLIQ blocks declare water/lava/etc
/// inside a structure (e.g. raised reservoir, dungeon pool).
#[derive(Debug, Clone)]
pub struct LiquidPatch {
    pub heights: Vec<f32>,
    pub kind: LiquidKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiquidKind {
    Water,
    Ocean,
    Magma,
    Slime,
}

#[derive(Debug, Clone)]
pub struct Portal {
    pub from_group: u16,
    pub to_group: u16,
    pub vertices: Vec<Vec3>,
}

impl Wmo {
    /// Path of a group file alongside `root_name.wmo`.
    pub fn group_path(root_path_no_ext: &str, group_index: u32) -> String {
        format!("{}_{:03}.wmo", root_path_no_ext, group_index)
    }

    /// Parse the root `.wmo`. Only reads what we need: MOHD (group
    /// count, bounds) and MOGN (group names).
    pub fn parse_root(bytes: &[u8]) -> Result<Self, Error> {
        let mut group_count = 0u32;
        let mut bounds = Aabb::empty();
        let mut group_names_blob: Vec<u8> = Vec::new();
        let mut name_offsets: Vec<u32> = Vec::new();

        for chunk in ChunkIter::new(bytes) {
            match &chunk.magic {
                b"MOHD" => {
                    // Layout: nTextures, nGroups, nPortals, nLights,
                    //         nDoodadNames, nDoodadDefs, nDoodadSets,
                    //         ambient(BGRA), wmoId, bbox_min(3 f32),
                    //         bbox_max(3 f32), flags(u32).
                    if chunk.data.len() < 64 { continue; }
                    let mut r = Cursor::new(chunk.data);
                    let _n_textures   = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let n_groups      = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _n_portals    = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _n_lights     = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _n_dn         = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _n_dd         = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _n_ds         = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _ambient      = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _wmo_id       = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let bx_lo = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let by_lo = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let bz_lo = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let bx_hi = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let by_hi = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let bz_hi = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    bounds.expand(Vec3::new(bx_lo, by_lo, bz_lo));
                    bounds.expand(Vec3::new(bx_hi, by_hi, bz_hi));
                    group_count = n_groups;
                }
                b"MOGN" => {
                    group_names_blob = chunk.data.to_vec();
                }
                b"MOGI" => {
                    // 32 bytes per entry: flags(u32), bbox(6×f32),
                    // name_offset(u32 into MOGN).
                    let mut r = Cursor::new(chunk.data);
                    while (r.position() as usize) + 32 <= chunk.data.len() {
                        let _flags = r.read_u32::<LittleEndian>().unwrap_or(0);
                        let _lx = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let _ly = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let _lz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let _ux = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let _uy = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let _uz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                        let off = r.read_u32::<LittleEndian>().unwrap_or(0);
                        name_offsets.push(off);
                    }
                }
                _ => {}
            }
        }

        // Resolve MOGN offsets into strings.
        let group_names = name_offsets
            .into_iter()
            .map(|off| {
                let off = off as usize;
                if off >= group_names_blob.len() { return String::new(); }
                let end = group_names_blob[off..]
                    .iter()
                    .position(|b| *b == 0)
                    .map(|n| off + n)
                    .unwrap_or(group_names_blob.len());
                String::from_utf8_lossy(&group_names_blob[off..end]).into_owned()
            })
            .collect();

        Ok(Self {
            groups: Vec::new(),
            portals: Vec::new(),
            bounds,
            group_count,
            group_names,
        })
    }

    /// Parse a `_NNN.wmo` group file. We pull MOVT (vertices) and MOVI
    /// (indices). Vertices are world-relative-to-WMO-origin; the caller
    /// applies the MODF placement to put them in map coords.
    pub fn parse_group(bytes: &[u8]) -> Result<WmoGroup, Error> {
        let mut vertices = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut bounds = Aabb::empty();
        let mut flags = 0u32;

        // The group file starts with MVER + MOGP. MOGP wraps the rest
        // of the chunks as inner chunks; iterate everything to be tolerant.
        for chunk in ChunkIter::new(bytes) {
            match &chunk.magic {
                b"MOGP" => {
                    // MOGP header: 0x44 bytes of metadata then nested
                    // chunks. We pull just the flags + bounds and then
                    // re-iterate the inner data as if it were chunks.
                    if chunk.data.len() < 0x44 { continue; }
                    let mut r = Cursor::new(chunk.data);
                    let _group_name_off = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let _desc_name_off  = r.read_u32::<LittleEndian>().unwrap_or(0);
                    flags = r.read_u32::<LittleEndian>().unwrap_or(0);
                    let lx = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let ly = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let lz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let ux = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let uy = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let uz = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    bounds.expand(Vec3::new(lx, ly, lz));
                    bounds.expand(Vec3::new(ux, uy, uz));
                    let inner = &chunk.data[0x44..];
                    parse_group_inner(inner, &mut vertices, &mut indices);
                }
                _ => {}
            }
        }

        Ok(WmoGroup {
            name: String::new(),
            vertices,
            indices,
            bounds,
            flags,
            liquid: None,
        })
    }
}

fn parse_group_inner(data: &[u8], vertices: &mut Vec<Vec3>, indices: &mut Vec<u32>) {
    for chunk in ChunkIter::new(data) {
        match &chunk.magic {
            b"MOVT" => {
                let mut r = Cursor::new(chunk.data);
                while (r.position() as usize) + 12 <= chunk.data.len() {
                    let x = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let y = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    let z = r.read_f32::<LittleEndian>().unwrap_or(0.0);
                    vertices.push(Vec3::new(x, y, z));
                }
            }
            b"MOVI" => {
                let mut r = Cursor::new(chunk.data);
                while (r.position() as usize) + 2 <= chunk.data.len() {
                    let i = r.read_u16::<LittleEndian>().unwrap_or(0) as u32;
                    indices.push(i);
                }
            }
            _ => {}
        }
    }
}
