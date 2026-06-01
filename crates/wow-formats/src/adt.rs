//! ADT — Area DaTa. One tile, 533⅓ × 533⅓ yards, 16×16 = 256 chunks
//! (MCNK), each with 9×9 + 8×8 = 145 height samples.
//!
//! For navigation we extract:
//!   - Heightmap → terrain triangles (real MCNK descent)
//!   - MWMO + MMDX placement filenames (resolved by caller via MPQ)
//!   - MODF + MDDF instance transforms (TODO)
//!   - MCLQ liquid chunks (TODO)
//!
//! Textures, splat masks, holes, shadow maps are ignored.

use byteorder::{LittleEndian, ReadBytesExt};
use glam::Vec3;
use std::io::{Cursor, Read};

use crate::{Aabb, Error, chunk::ChunkIter};

pub const TILE_SIZE: f32 = 533.333_3;
pub const CHUNK_SIZE: f32 = TILE_SIZE / 16.0;
pub const UNIT_SIZE: f32 = CHUNK_SIZE / 8.0;

#[derive(Debug, Clone)]
pub struct Adt {
    pub map_id: u32,
    pub tile_x: u32,
    pub tile_y: u32,
    pub chunks: Vec<MapChunk>,
    pub wmo_filenames: Vec<String>,
    pub m2_filenames: Vec<String>,
    pub bounds: Aabb,
}

#[derive(Debug, Clone)]
pub struct MapChunk {
    pub origin: Vec3,
    /// 145 height samples (9×9 outer + 8×8 inner). Stored row-major
    /// with rows alternating: outer row 9, inner row 8, outer row 9…
    pub heights: Vec<f32>,
    pub holes: u16,
    /// Chunk coordinates inside its tile (0..16, 0..16). Used by the
    /// tile-level terrain builder to weld shared edges between
    /// adjacent chunks instead of emitting 256 disconnected islands.
    pub index_x: u32,
    pub index_y: u32,
}

impl Adt {
    /// Filename inside the MPQ archive for a given map + tile.
    pub fn mpq_path(map_internal_name: &str, tile_x: u32, tile_y: u32) -> String {
        format!(
            "World\\Maps\\{m}\\{m}_{x}_{y}.adt",
            m = map_internal_name,
            x = tile_x,
            y = tile_y,
        )
    }

    /// Parse the bytes of one ADT file.
    pub fn parse(bytes: &[u8], map_id: u32, tile_x: u32, tile_y: u32) -> Result<Self, Error> {
        let mut mwmo_names = Vec::new();
        let mut mmdx_names = Vec::new();
        let mut chunks: Vec<MapChunk> = Vec::new();
        let mut bounds = Aabb::empty();
        let mut mcnk_seq = 0u32;

        for chunk in ChunkIter::new(bytes) {
            match &chunk.magic {
                b"MVER" => {}
                b"MHDR" => {}
                b"MMDX" => mmdx_names = parse_stringblock(chunk.data),
                b"MWMO" => mwmo_names = parse_stringblock(chunk.data),
                b"MCNK" => {
                    let parsed = parse_mcnk(chunk.data)?;
                    let seq = mcnk_seq;
                    mcnk_seq += 1;
                    if let Some(mut mc) = parsed {
                        // TBC ADTs are not reliable about populating
                        // MCNK IndexX / IndexY — some repacks leave
                        // them zero or swap them, which collapses
                        // every chunk onto the same (cx, cy) and
                        // produces the classic checkerboard. The on-
                        // disk MCNK scan order IS spec-guaranteed
                        // (row-major, NW first, scanning E then S),
                        // so derive (IndexX, IndexY) from the chunk's
                        // sequence number unconditionally.
                        mc.index_x = seq % 16;        // column → world.y axis
                        mc.index_y = seq / 16;        // row    → world.x axis
                        for h in &mc.heights {
                            bounds.expand(mc.origin + Vec3::new(0.0, 0.0, *h));
                        }
                        bounds.expand(mc.origin);
                        bounds.expand(mc.origin + Vec3::new(CHUNK_SIZE, CHUNK_SIZE, 0.0));
                        chunks.push(mc);
                    }
                }
                _ => {}
            }
        }

        Ok(Self {
            map_id,
            tile_x,
            tile_y,
            chunks,
            wmo_filenames: mwmo_names,
            m2_filenames: mmdx_names,
            bounds,
        })
    }
}

#[allow(dead_code)] // Decoded inline by parse_mcnk; kept as a documentation aid.
#[derive(Debug)]
struct McnkHeader {
    _flags: u32,
    _index_x: u32,
    _index_y: u32,
    _n_layers: u32,
    _n_doodad_refs: u32,
    mcvt_offset: u32,
    _mcnr_offset: u32,
    _mcly_offset: u32,
    _mcrf_offset: u32,
    _mcal_offset: u32,
    _mcal_size: u32,
    _mcsh_offset: u32,
    _mcsh_size: u32,
    _area_id: u32,
    _n_map_obj_refs: u32,
    holes: u16,
    _padding: u16,
    position: Vec3,
    _mccv_offset: u32,
}

fn parse_mcnk(data: &[u8]) -> Result<Option<MapChunk>, Error> {
    if data.len() < 128 {
        return Ok(None);
    }
    let mut r = Cursor::new(data);
    let _flags = r.read_u32::<LittleEndian>()?;
    let index_x = r.read_u32::<LittleEndian>()?;
    let index_y = r.read_u32::<LittleEndian>()?;
    let n_layers = r.read_u32::<LittleEndian>()?;
    let n_doodad_refs = r.read_u32::<LittleEndian>()?;
    let mcvt_offset = r.read_u32::<LittleEndian>()?;
    let mcnr_offset = r.read_u32::<LittleEndian>()?;
    let mcly_offset = r.read_u32::<LittleEndian>()?;
    let mcrf_offset = r.read_u32::<LittleEndian>()?;
    let mcal_offset = r.read_u32::<LittleEndian>()?;
    let mcal_size = r.read_u32::<LittleEndian>()?;
    let mcsh_offset = r.read_u32::<LittleEndian>()?;
    let mcsh_size = r.read_u32::<LittleEndian>()?;
    let area_id = r.read_u32::<LittleEndian>()?;
    let n_map_obj_refs = r.read_u32::<LittleEndian>()?;
    let holes = r.read_u16::<LittleEndian>()?;
    let _padding = r.read_u16::<LittleEndian>()?;
    // Skip 16 bytes of low-res shadow map ground effect data
    let mut skip = [0u8; 16];
    r.read_exact(&mut skip)?;
    // Predicted texture
    let _predicted_tex = r.read_u32::<LittleEndian>()?;
    let _effect_doodad = r.read_u32::<LittleEndian>()?;
    let _mcse_offset = r.read_u32::<LittleEndian>()?;
    let _n_sound_emitters = r.read_u32::<LittleEndian>()?;
    let _mclq_offset = r.read_u32::<LittleEndian>()?;
    let _mclq_size = r.read_u32::<LittleEndian>()?;
    let pos_x = r.read_f32::<LittleEndian>()?;
    let pos_y = r.read_f32::<LittleEndian>()?;
    let pos_z = r.read_f32::<LittleEndian>()?;
    let _mccv_offset = r.read_u32::<LittleEndian>()?;

    let _ = (n_layers, n_doodad_refs, mcnr_offset, mcly_offset, mcrf_offset,
             mcal_offset, mcal_size, mcsh_offset, mcsh_size, area_id, n_map_obj_refs);

    // The MCNK position is the chunk's NW corner in WORLD space — but
    // ADT chunks store y descending from north. We capture the raw
    // values; the consumer (world-mesh) normalizes to standard XY.
    let origin = Vec3::new(pos_x, pos_y, pos_z);

    // Read MCVT (heightmap) — 145 floats relative to `origin.z`.
    // ofsMCVT is relative to the MCNK chunk's data section (i.e. our
    // `data` slice). Just bounds-check that we can read the sub-chunk
    // header + 145 floats from there. No magic guard — different MPQ
    // repacks have been observed to store sub-chunk magics either
    // reversed ("TVCM") or forward ("MCVT"), and being too strict
    // here just turns every chunk into a None and produces an empty
    // mesh (the bug we're fixing now). Garbage protection lives in the
    // height clamp below instead.
    let mcvt_start = mcvt_offset as usize;
    if mcvt_start == 0 || mcvt_start + 8 + 145 * 4 > data.len() {
        return Ok(None);
    }
    let mut mcvt = Cursor::new(&data[mcvt_start..]);
    let mut hdr = [0u8; 8];
    mcvt.read_exact(&mut hdr)?;
    let mut heights = Vec::with_capacity(145);
    for _ in 0..145 {
        let dh = mcvt.read_f32::<LittleEndian>()?;
        // Plausible WoW height range: roughly -2000..2000 in TBC.
        // Anything outside ±5000 is a corrupted delta or a sentinel
        // value (e.g. hole-marker) and would otherwise appear as a
        // 100-yard vertical spike welded to the chunk's plane.
        let h = pos_z + dh;
        if !h.is_finite() || h.abs() > 5_000.0 {
            heights.push(pos_z);
        } else {
            heights.push(h);
        }
    }
    // One-time diagnostic: dump the first MCNK's MCVT samples in both
    // layout interpretations so we can tell whether the repack uses
    // alternating-9+8 (stride 17) or sequential 81-then-64. Fires
    // once per process. Gated on env var so it doesn't spam in prod.
    // (MCVT diagnostic removed — confirmed layout is the canonical
    // alternating 9-outer + 8-inner per row, stride 17. Rake artifact
    // lives elsewhere — chasing it in extract::emit_tile_terrain_welded.)

    // (chunk-local outlier rejection removed — when the outer-corner
    // samples sit at sea level but a real peak rises inside the same
    // chunk, the clamp would flatten the peak to median and produce
    // diagonal terrace striping when paired with neighbour chunks
    // that didn't clamp. The ±5000 absolute clamp above is enough
    // garbage-defense on its own.)

    Ok(Some(MapChunk { origin, heights, holes, index_x, index_y }))
}

fn parse_stringblock(data: &[u8]) -> Vec<String> {
    data.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// World coordinate ↔ tile coordinate conversion.
pub fn world_to_tile(world: glam::Vec2) -> (u32, u32) {
    let tx = 32.0 - world.y / TILE_SIZE;
    let ty = 32.0 - world.x / TILE_SIZE;
    (tx.floor() as u32, ty.floor() as u32)
}

pub fn tile_to_world(tx: u32, ty: u32) -> glam::Vec2 {
    glam::Vec2::new(
        (32.0 - ty as f32) * TILE_SIZE,
        (32.0 - tx as f32) * TILE_SIZE,
    )
}
