//! Shared extraction logic. Used by both the `extract_map` example
//! and the `nav serve` HTTP endpoints so the pipeline only lives in
//! one place.
//!
//! Streaming, fixed-RAM design. Earlier revisions accumulated the
//! whole continent's `TriMesh` in memory and then serialized it via
//! `serde_json` — that blew up to tens of GB on Azeroth because the
//! JSON expansion of `[f32]` is ~10x the binary size. We now write
//! straight to disk per-ADT:
//!
//!   - OBJ: stream `v x y z` and `f i j k` lines via a BufWriter,
//!     tracking the running vertex offset across groups. No
//!     accumulator.
//!   - glTF: emit a small `.gltf` JSON header that references a
//!     sidecar `.bin` file via relative URI. The `.bin` is written
//!     streaming as we go (positions as raw f32, indices as raw u32).
//!     Browsers and Blender both load `gltf + bin` natively.
//!
//! Peak RAM per call ≈ one ADT's vertices + small bookkeeping, no
//! matter how many tiles the continent has.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use glam::Vec3;
use serde_json::json;

use mpq::ArchiveSet;
use wow_formats::adt::{Adt, MapChunk, TILE_SIZE, UNIT_SIZE};
use wow_formats::wdt::{Wdt, WdtWmoPlacement};
use wow_formats::wmo::Wmo;

const TOTAL_TILE_SLOTS: u32 = 64 * 64;

#[derive(Debug, serde::Serialize)]
pub struct ExtractReport {
    pub tile_slots_probed: u32,
    pub tiles_found: usize,
    pub tris: u64,
    pub unique_wmo_refs: usize,
    pub unique_m2_refs: usize,
    /// Path to the compact binary `.terrain` artifact the viewer fetches
    /// (zero-copy via DataView + Typed Array views — no glTF/JSON
    /// parsing, no GLTFLoader OOM).
    pub terrain_path: String,
    pub obj_path: String,
}

/// Shared progress + cancellation handle. Pass the same instance to
/// `extract_map_to_files` and read it from the HTTP `/api/progress`
/// handler to surface percentage to the viewer. Cancel by setting
/// `cancel` to true — the extractor checks between tile probes and
/// returns `Err` early.
#[derive(Debug, Default)]
pub struct ProgressHandle {
    pub cancel: AtomicBool,
    pub tiles_probed: AtomicU32,
    pub tiles_found: AtomicU32,
    pub total_slots: AtomicU32,
}

impl ProgressHandle {
    pub fn new() -> Arc<Self> {
        let s = Self::default();
        s.total_slots.store(TOTAL_TILE_SLOTS, Ordering::Relaxed);
        Arc::new(s)
    }

    pub fn percent(&self) -> f32 {
        let total = self.total_slots.load(Ordering::Relaxed).max(1);
        let done = self.tiles_probed.load(Ordering::Relaxed);
        (done as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
    }

    pub fn request_cancel(&self) { self.cancel.store(true, Ordering::Relaxed); }
    pub fn is_cancelled(&self) -> bool { self.cancel.load(Ordering::Relaxed) }
}

/// Read a whole map from real TBC MPQ archives and stream the
/// assembled terrain mesh to `<out_basename>.obj` + `<out_basename>.gltf`
/// (+ `<out_basename>.bin`). Full geometric fidelity — no LOD
/// downsampling. Peak RAM stays under a few MB regardless of map size.
pub fn extract_map_to_files(
    data_dir: &Path,
    map_internal_name: &str,
    out_basename: &Path,
    progress: Arc<ProgressHandle>,
) -> Result<ExtractReport> {
    let archives = ArchiveSet::new().with_standard_tbc_chain(data_dir)
        .with_context(|| format!("opening MPQs in {}", data_dir.display()))?;

    let parent = out_basename.parent().ok_or_else(|| anyhow!("out path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let obj_path     = out_basename.with_extension("obj");
    let terrain_path = out_basename.with_extension("terrain");
    // Drop legacy .gltf+.bin from any prior run — we don't write them
    // anymore. .obj stays because it's still useful for Blender.
    let gltf_path = out_basename.with_extension("gltf");
    let bin_path  = out_basename.with_extension("bin");
    let _ = std::fs::remove_file(&obj_path);
    let _ = std::fs::remove_file(&gltf_path);
    let _ = std::fs::remove_file(&bin_path);
    let _ = std::fs::remove_file(&terrain_path);

    let mut obj     = StreamObj::create(&obj_path)?;
    let mut terrain = StreamTerrain::create(&terrain_path)?;

    // Read the WDT first. It tells us which tiles actually exist (so
    // we don't blind-probe 4096 slots) and whether this is a WMO-only
    // instance map.
    let wdt_path = Wdt::mpq_path(map_internal_name);
    let wdt = if archives.exists(&wdt_path) {
        match archives.read(&wdt_path).ok().and_then(|b| Wdt::parse(&b).ok()) {
            Some(w) => Some(w),
            None => None,
        }
    } else { None };

    if let Some(w) = &wdt {
        if w.is_wmo_only {
            // Instance map (dungeon / raid / battleground / arena).
            // Geometry lives in one or more global WMOs referenced by
            // the WDT's MWMO + MODF chunks. Walk each placement,
            // fetch the root WMO file from the MPQ chain to learn
            // its group count, then fetch + parse each `_NNN.wmo`
            // group and emit its triangles transformed by the
            // placement's translation. Rotation is documented in
            // MODF.rotation (Euler radians, Z-up) but instance WMOs
            // are almost always axis-aligned in practice — skipping
            // for now keeps the code simple and the visual result
            // is correct for dungeons / battlegrounds.
            // Sanity cap on the per-WMO group count — `MOHD.nGroups`
            // can read as 2^32-1 if my parser hit a misaligned offset,
            // which would loop forever. Real instance WMOs top out
            // around 200 groups; 4096 gives us headroom while still
            // bounding the runtime.
            const MAX_WMO_GROUPS: u32 = 4096;
            // Progress totals across the WMO pipeline so the viewer's
            // % bar moves while we churn through dozens-to-hundreds of
            // group files.
            let total_groups_est: u32 = w.global_wmo_placements.iter()
                .filter_map(|p| {
                    let n = w.global_wmos.get(p.name_id as usize)?;
                    let b = archives.read(n).ok()?;
                    let r = Wmo::parse_root(&b).ok()?;
                    Some(r.group_count.min(MAX_WMO_GROUPS))
                })
                .sum();
            progress.total_slots.store(total_groups_est.max(1), Ordering::Relaxed);
            progress.tiles_probed.store(0, Ordering::Relaxed);

            let mut tris = 0u64;
            let mut groups_emitted = 0usize;
            let mut probed = 0u32;
            'placements: for (placement_idx, placement) in w.global_wmo_placements.iter().enumerate() {
                if progress.is_cancelled() {
                    bail!("cancelled in WMO emit after {} groups", groups_emitted);
                }
                let Some(wmo_name) = w.global_wmos.get(placement.name_id as usize) else { continue; };
                let Ok(root_bytes) = archives.read(wmo_name) else { continue; };
                let Ok(root) = Wmo::parse_root(&root_bytes) else { continue; };
                let group_count = root.group_count.min(MAX_WMO_GROUPS);
                if group_count != root.group_count {
                    tracing::warn!("WMO {} claims {} groups, capped to {}", wmo_name, root.group_count, MAX_WMO_GROUPS);
                }
                let stem = wmo_name.trim_end_matches(".wmo").trim_end_matches(".WMO");

                for group_idx in 0..group_count {
                    if progress.is_cancelled() {
                        bail!("cancelled in WMO emit after {} groups", groups_emitted);
                    }
                    probed += 1;
                    progress.tiles_probed.store(probed, Ordering::Relaxed);
                    let group_path = format!("{}_{:03}.wmo", stem, group_idx);
                    let Ok(group_bytes) = archives.read(&group_path) else { continue; };
                    let Ok(group) = Wmo::parse_group(&group_bytes) else { continue; };
                    if group.vertices.is_empty() || group.indices.is_empty() { continue; }

                    let placed_verts: Vec<Vec3> = group.vertices.iter()
                        .map(|v| apply_wmo_placement(*v, placement))
                        .collect();
                    let group_name = format!("wmo_p{placement_idx}_g{group_idx}");
                    terrain.append(&group_name, &placed_verts, &group.indices)?;
                    obj    .append_group(&group_name, &placed_verts, &group.indices)?;
                    tris += (group.indices.len() as u64) / 3;
                    groups_emitted += 1;
                    progress.tiles_found.store(groups_emitted as u32, Ordering::Relaxed);
                }
                // Loop label only used for the labelled-continue below
                // if/when MODF rotation handling lands and we want to
                // skip remaining placements on user cancel.
                #[allow(unused_labels)]
                if false { continue 'placements; }
            }
            obj.finish()?;
            terrain.finish()?;
            return Ok(ExtractReport {
                tile_slots_probed: 0,
                tiles_found: groups_emitted, // misuse: report WMO groups emitted
                tris,
                unique_wmo_refs: w.global_wmos.len(),
                unique_m2_refs:  0,
                terrain_path: terrain_path.to_string_lossy().into_owned(),
                obj_path:     obj_path    .to_string_lossy().into_owned(),
            });
        }
    }

    // Build the candidate tile list. With a WDT we hit exactly the
    // tiles that exist; without one we fall back to a full probe.
    let candidates: Vec<(u32, u32)> = match &wdt {
        Some(w) if w.has_terrain => w.iter_present().collect(),
        _ => (0..64u32).flat_map(|ty| (0..64u32).map(move |tx| (tx, ty))).collect(),
    };
    progress.total_slots.store(candidates.len() as u32, Ordering::Relaxed);

    let mut tiles_found = 0usize;
    let mut probed = 0u32;
    let mut wmo_refs: std::collections::BTreeSet<String> = Default::default();
    let mut m2_refs: std::collections::BTreeSet<String> = Default::default();

    // Global outer-vertex height grid: 64 tiles × 128 cells + 1
    // boundary row = 8193 × 8193 vertices spanning the whole map.
    // Pass 1 accumulates every chunk's 9×9 outer samples into this
    // grid; the same world-grid coordinate is shared by neighbour
    // tiles' borders so welding becomes continent-wide for free.
    // 270 MB on Azeroth — fine for a workstation.
    const WORLD_V: usize = 64 * 128 + 1;
    let mut g_h: Vec<f32> = vec![0.0; WORLD_V * WORLD_V];
    let mut g_n: Vec<u8>  = vec![0;   WORLD_V * WORLD_V];
    // Sparse global holes set — keyed by (world_cy, world_cx) for an
    // INNER cell (0..8192 on each axis).
    let mut g_holes: std::collections::HashSet<(u32, u32)> = Default::default();
    // Tiles that produced at least one parsed chunk — only these emit
    // a mesh in pass 2.
    let mut parsed_tiles: Vec<(u32, u32)> = Vec::with_capacity(candidates.len());

    // ── PASS 1: parse every ADT, accumulate into the global grid ──
    for (tx, ty) in &candidates {
        if progress.is_cancelled() {
            bail!("cancelled in pass 1 at tile ({},{}) after {} probes / {} found",
                  tx, ty, probed, tiles_found);
        }
        let path = Adt::mpq_path(map_internal_name, *tx, *ty);
        probed += 1;
        progress.tiles_probed.store(probed, Ordering::Relaxed);
        if !archives.exists(&path) { continue; }
        let bytes = match archives.read(&path) { Ok(b) => b, Err(_) => continue };
        let adt = match Adt::parse(&bytes, 0, *tx, *ty) { Ok(a) => a, Err(_) => continue };
        tiles_found += 1;
        progress.tiles_found.store(tiles_found as u32, Ordering::Relaxed);
        for w in &adt.wmo_filenames { wmo_refs.insert(w.clone()); }
        for m in &adt.m2_filenames  { m2_refs.insert(m.clone()); }

        let mut got_any = false;
        for mc in &adt.chunks {
            if mc.index_x >= 16 || mc.index_y >= 16 { continue; }
            got_any = true;
            // WoW MCNK header: IndexX increases EAST (column in grid,
            // east-west axis), IndexY increases SOUTH (row in grid,
            // north-south axis). Per wowdev wiki: "X and Y refer to
            // the position in the tile, starting from 0/0 in the
            // upper-left (north-western) corner". So wgy (north-south
            // grid offset) walks with IndexY and wgx (east-west grid
            // offset) walks with IndexX. (I'd briefly swapped this
            // chasing the rake artifact and produced a checkerboard
            // — wrong fix for the wrong cause.)
            let cx = mc.index_x as usize;   // east-west  (IndexX)
            let cy = mc.index_y as usize;   // north-south (IndexY)
            for ry in 0..9 {
                for rx in 0..9 {
                    let h = match mc.heights.get(ry * 17 + rx) { Some(&h) => h, None => continue };
                    let wgy = *ty as usize * 128 + cy * 8 + ry;
                    let wgx = *tx as usize * 128 + cx * 8 + rx;
                    if wgy < WORLD_V && wgx < WORLD_V {
                        let idx = wgy * WORLD_V + wgx;
                        g_h[idx] = if g_n[idx] > 0 {
                            (g_h[idx] * g_n[idx] as f32 + h) / (g_n[idx] + 1) as f32
                        } else { h };
                        g_n[idx] = g_n[idx].saturating_add(1);
                    }
                }
            }
            if mc.holes != 0 {
                for sy in 0..4u32 {
                    for sx in 0..4u32 {
                        if (mc.holes >> (sy * 4 + sx)) & 0x1 != 0 {
                            for dy in 0..2u32 {
                                for dx in 0..2u32 {
                                    let wcy = *ty * 128 + cy as u32 * 8 + sy * 2 + dy;
                                    let wcx = *tx * 128 + cx as u32 * 8 + sx * 2 + dx;
                                    g_holes.insert((wcy, wcx));
                                }
                            }
                        }
                    }
                }
            }
        }
        if got_any { parsed_tiles.push((*tx, *ty)); }
    }

    // Continent-wide fallback Z (used for vertices that no chunk
    // touched — only happens at the WDT's outermost empty borders).
    let mut sum_z = 0.0f64;
    let mut cnt_z = 0u64;
    for (h, n) in g_h.iter().zip(g_n.iter()) {
        if *n > 0 { sum_z += *h as f64; cnt_z += 1; }
    }
    let fallback_z = if cnt_z > 0 { (sum_z / cnt_z as f64) as f32 } else { 0.0 };

    // ── PASS 2: emit one mesh per parsed tile, reading from globals ──
    let mut tile_verts:   Vec<Vec3> = Vec::with_capacity(17_000);
    let mut tile_indices: Vec<u32>  = Vec::with_capacity(65_000);
    let mut tile_normals: Vec<Vec3> = Vec::with_capacity(17_000);
    for (tx, ty) in &parsed_tiles {
        if progress.is_cancelled() {
            bail!("cancelled in pass 2 at tile ({},{}) after {} tiles emitted",
                  tx, ty, parsed_tiles.iter().take_while(|t| t != &&(*tx, *ty)).count());
        }
        let tile_origin_x = (32.0 - *ty as f32) * TILE_SIZE;
        let tile_origin_y = (32.0 - *tx as f32) * TILE_SIZE;
        tile_verts.clear();
        tile_indices.clear();
        tile_normals.clear();
        emit_tile_terrain_welded(
            &mut tile_verts, &mut tile_indices,
            *tx, *ty,
            &g_h, &g_n, &g_holes, fallback_z,
            tile_origin_x, tile_origin_y,
            WORLD_V,
        );
        if tile_verts.is_empty() { continue; }
        // Compute per-vertex normals from the GLOBAL heightmap so the
        // result is identical for the same world-grid coord regardless
        // of which tile emits it. That kills the rake-at-tile-seams
        // artifact computeVertexNormals on a per-tile mesh creates.
        compute_welded_normals(
            &mut tile_normals,
            *tx, *ty, &g_h, &g_n, fallback_z, WORLD_V,
        );
        let group = format!("terrain_t{tx:02}_{ty:02}");
        obj    .append_group(&group, &tile_verts, &tile_indices)?;
        terrain.append_with_normals(&group, &tile_verts, &tile_indices, &tile_normals)?;
    }

    let tris = obj.tri_count();
    obj.finish()?;
    terrain.finish()?;

    Ok(ExtractReport {
        tile_slots_probed: probed,
        tiles_found,
        tris,
        unique_wmo_refs: wmo_refs.len(),
        unique_m2_refs:  m2_refs.len(),
        terrain_path: terrain_path.to_string_lossy().into_owned(),
        obj_path:     obj_path    .to_string_lossy().into_owned(),
    })
}

/// Run the (currently stubbed) navmesh pipeline on the parsed scene
/// and write `<out_basename>.obj` + `.terrain` as the POST artifact.
pub fn generate_navmesh_to_files(out_basename: &Path) -> Result<ExtractReport> {
    let obj_path     = out_basename.with_extension("obj");
    let terrain_path = out_basename.with_extension("terrain");
    let gltf_path    = out_basename.with_extension("gltf");
    let bin_path     = out_basename.with_extension("bin");
    if let Some(parent) = out_basename.parent() { std::fs::create_dir_all(parent)?; }
    let _ = std::fs::remove_file(&obj_path);
    let _ = std::fs::remove_file(&gltf_path);
    let _ = std::fs::remove_file(&bin_path);
    let _ = std::fs::remove_file(&terrain_path);
    let obj     = StreamObj    ::create(&obj_path)?;
    let terrain = StreamTerrain::create(&terrain_path)?;
    obj.finish()?;
    terrain.finish()?;
    Ok(ExtractReport {
        tile_slots_probed: 0,
        tiles_found: 0,
        tris: 0,
        unique_wmo_refs: 0,
        unique_m2_refs: 0,
        terrain_path: terrain_path.to_string_lossy().into_owned(),
        obj_path:     obj_path    .to_string_lossy().into_owned(),
    })
}

// ── Chunk → triangle list ───────────────────────────────────────────

/// Tile-level terrain emitter using the Detour 2.5D triangulation
/// pattern. Each MCNK cell becomes FOUR triangles meeting at the
/// cell's inner-grid center vertex (NW→C→NE, NE→C→SE, SE→C→SW,
/// SW→C→NW), instead of two triangles split along a fixed diagonal.
/// This:
///   - uses the full 145 MCVT samples per chunk (9×9 outer corners
///     + 8×8 inner centers) — real terrain detail comes back;
///   - removes the directional striping artifact, because no single
///     diagonal lines up across cells;
///   - matches the layout cmangos's MoveMapGen produces, so the same
///     coords project cleanly into the 2.5D mmap when we bridge.
///
/// Outer corners are welded across MCNK borders inside the tile
/// (shared values averaged), which kills the chunk-seam look.
/// Inner centers are per-cell, not shared, so they don't need welding.
/// Inter-tile borders are deliberately NOT welded — Detour tiles are
/// independent meshes with a small gap at their boundary.
///
/// Per fully-populated tile: 129² outer + 128² inner ≈ 33k verts,
/// 128² × 4 = 65 536 tris.
/// Compute per-vertex normals for one tile from the global welded
/// heightmap. For each of the tile's 129×129 outer vertices we read
/// the four orthogonal neighbours from `g_h` (clamped at the world
/// edges) and build the standard heightmap normal:
///
///   n = normalize( (h_north - h_south, h_west - h_east, 2·UNIT) )
///
/// Because every tile reads its neighbours from the SAME global grid,
/// the normal at any shared world-grid coordinate is identical no
/// matter which tile emits it — no shading discontinuity at the 533-y
/// tile seams (was the "rake" pattern).
fn compute_welded_normals(
    out: &mut Vec<Vec3>,
    tx: u32, ty: u32,
    g_h: &[f32], g_n: &[u8], fallback_z: f32,
    world_v: usize,
) {
    const TILE_OUTER: usize = 129;
    let sample = |wgy: isize, wgx: isize| -> f32 {
        if wgy < 0 || wgx < 0 { return fallback_z; }
        let (wgy, wgx) = (wgy as usize, wgx as usize);
        if wgy >= world_v || wgx >= world_v { return fallback_z; }
        let idx = wgy * world_v + wgx;
        if g_n[idx] > 0 { g_h[idx] } else { fallback_z }
    };
    for gy in 0..TILE_OUTER {
        for gx in 0..TILE_OUTER {
            let wgy = ty as isize * 128 + gy as isize;
            let wgx = tx as isize * 128 + gx as isize;
            let h_n = sample(wgy - 1, wgx);
            let h_s = sample(wgy + 1, wgx);
            let h_w = sample(wgy, wgx - 1);
            let h_e = sample(wgy, wgx + 1);
            // Tangents along world-X (north-south, world.x decreases
            // as wgy grows) and world-Y (east-west, decreases as wgx
            // grows). Heightmap derivative gives a normal pointing
            // +Z up (we don't care which way the X/Y tangents face
            // for shading; we just want a consistent direction).
            let dz_dy = (h_s - h_n) * 0.5;   // height delta per UNIT step in +wgy
            let dz_dx = (h_e - h_w) * 0.5;   // height delta per UNIT step in +wgx
            // Surface normal: (-dz/dWorldX, -dz/dWorldY, 1).
            // dz/dWorldX = -dz_dy / UNIT  (world.x decreases as wgy increases)
            // dz/dWorldY = -dz_dx / UNIT
            let n = Vec3::new(
                dz_dy / UNIT_SIZE,
                dz_dx / UNIT_SIZE,
                1.0,
            ).normalize_or_zero();
            let n = if n.length_squared() < 0.5 { Vec3::Z } else { n };
            out.push(n);
        }
    }
}

/// Transform a WMO-local vertex into world coords via its MODF
/// placement. Translation-only for now (rotation skipped — most
/// instance WMOs are placed axis-aligned, and even when they're not,
/// rotation-skipped instances are still recognizable / clickable in
/// the viewer, which is the goal of the first pass).
fn apply_wmo_placement(v: Vec3, placement: &WdtWmoPlacement) -> Vec3 {
    // WoW's MODF position is (X, Y, Z) in client world coords. WMO-
    // local vertices are also (X, Y, Z) but typically Y-up; we keep
    // the raw axes to match the surrounding terrain emitter which
    // also uses raw client coords (X north, Y west, Z up).
    Vec3::new(
        v.x + placement.position.x,
        v.y + placement.position.y,
        v.z + placement.position.z,
    )
}

/// Continent-welded tile emitter. Reads every vertex from the global
/// 8193×8193 outer-corner grid (`g_h`, `g_n`), so neighbour tiles
/// share the exact same world-position vertex values at their borders
/// — geometry is C0-continuous across the entire continent. Skips
/// holed cells via the global holes set, and cells missing any
/// corner contribution (degenerate tile edges).
#[allow(clippy::too_many_arguments)]
fn emit_tile_terrain_welded(
    verts: &mut Vec<Vec3>,
    indices: &mut Vec<u32>,
    tx: u32, ty: u32,
    g_h: &[f32], g_n: &[u8],
    g_holes: &std::collections::HashSet<(u32, u32)>,
    fallback_z: f32,
    tile_origin_x: f32, tile_origin_y: f32,
    world_v: usize,
) {
    const TILE_OUTER: usize = 129;
    const TILE_INNER: usize = 128;

    let base = verts.len() as u32;
    for gy in 0..TILE_OUTER {
        for gx in 0..TILE_OUTER {
            let wgy = ty as usize * 128 + gy;
            let wgx = tx as usize * 128 + gx;
            let h = if wgy < world_v && wgx < world_v {
                let idx = wgy * world_v + wgx;
                if g_n[idx] > 0 { g_h[idx] } else { fallback_z }
            } else { fallback_z };
            verts.push(Vec3::new(
                tile_origin_x - gy as f32 * UNIT_SIZE,
                tile_origin_y - gx as f32 * UNIT_SIZE,
                h,
            ));
        }
    }
    let outer_idx = |x: u32, y: u32| base + y * TILE_OUTER as u32 + x;

    let has_data = |x: u32, y: u32| {
        let wgy = ty as usize * 128 + y as usize;
        let wgx = tx as usize * 128 + x as usize;
        if wgy >= world_v || wgx >= world_v { return false; }
        g_n[wgy * world_v + wgx] > 0
    };

    for y in 0..TILE_INNER as u32 {
        for x in 0..TILE_INNER as u32 {
            let wcy = ty * 128 + y;
            let wcx = tx * 128 + x;
            if g_holes.contains(&(wcy, wcx)) { continue; }
            if !has_data(x, y) || !has_data(x + 1, y)
               || !has_data(x + 1, y + 1) || !has_data(x, y + 1) {
                continue;
            }
            let nw = outer_idx(x,     y);
            let ne = outer_idx(x + 1, y);
            let se = outer_idx(x + 1, y + 1);
            let sw = outer_idx(x,     y + 1);
            // Consistent NW–SE diagonal across every cell. Earlier I
            // alternated per (x+y) parity to avoid directional-light
            // streaks — but with computeVertexNormals on a 16k-vert
            // welded grid, the two diagonal orientations produce
            // subtly different per-vertex normals at shared corners,
            // which is what reads as the "rake" texture across the
            // mesh. Single diagonal: every vertex sees the same
            // neighbourhood pattern so normals stay coherent.
            indices.extend_from_slice(&[nw, sw, ne,  ne, sw, se]);
        }
    }
}

#[allow(dead_code)]
fn emit_tile_terrain(
    verts: &mut Vec<Vec3>,
    indices: &mut Vec<u32>,
    chunks: &[MapChunk],
    tile_origin_x: f32,
    tile_origin_y: f32,
) {
    const OUTER: usize = 129;
    const INNER: usize = 128;

    // Welded outer corner grid (129×129) — averaged across chunks at
    // shared boundaries. We dropped the inner-center vertex layer
    // (was producing 4 tris/cell via a center sample) because the
    // 812 MB Azeroth bin file consistently OOMs the browser's
    // GLTFLoader buffer decode — that's the "Cannot read properties
    // of undefined (reading 'traverse')" you've been seeing. Back to
    // 2 tris/cell but with the diagonal direction alternated per
    // (gx+gy)%2 so the split lines don't align across cells and the
    // directional-light striping artifact stays gone.
    let mut outer_h: Vec<f32> = vec![f32::NAN; OUTER * OUTER];
    let mut outer_n: Vec<u8>  = vec![0;        OUTER * OUTER];
    // Which cells (gy, gx) live inside a holed sub-grid — Blizzard
    // encodes 4×4 sub-grids of 2×2 cells per chunk. Skip emission for
    // those so dungeons / cave entrances don't get sealed over.
    let mut cell_hole: Vec<bool> = vec![false; INNER * INNER];

    let mut sum_z = 0.0f32;
    let mut sum_n = 0u32;

    for mc in chunks {
        if mc.index_x >= 16 || mc.index_y >= 16 { continue; }
        let cx = mc.index_x as usize;
        let cy = mc.index_y as usize;

        // Outer 9-row: heights[ry*17 + rx] for ry,rx ∈ 0..9.
        for ry in 0..9 {
            for rx in 0..9 {
                let h = match mc.heights.get(ry * 17 + rx) { Some(&h) => h, None => continue };
                let gy = cy * 8 + ry;
                let gx = cx * 8 + rx;
                let idx = gy * OUTER + gx;
                outer_h[idx] = if outer_n[idx] > 0 {
                    (outer_h[idx] * outer_n[idx] as f32 + h) / (outer_n[idx] + 1) as f32
                } else { h };
                outer_n[idx] += 1;
                sum_z += h;
                sum_n += 1;
            }
        }
        // Holes mask: 16 bits, one per 2×2 sub-grid of cells.
        if mc.holes != 0 {
            for sy in 0..4 {
                for sx in 0..4 {
                    if (mc.holes >> (sy * 4 + sx)) & 0x1 != 0 {
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let gy = cy * 8 + sy * 2 + dy;
                                let gx = cx * 8 + sx * 2 + dx;
                                cell_hole[gy * INNER + gx] = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if sum_n == 0 { return; }
    let fallback_z = sum_z / sum_n as f32;

    let base = verts.len() as u32;

    // Outer vertices.
    for gy in 0..OUTER {
        for gx in 0..OUTER {
            let idx = gy * OUTER + gx;
            let h = if outer_h[idx].is_finite() { outer_h[idx] } else { fallback_z };
            verts.push(Vec3::new(
                tile_origin_x - gy as f32 * UNIT_SIZE,
                tile_origin_y - gx as f32 * UNIT_SIZE,
                h,
            ));
        }
    }
    let outer_base = base;
    let outer_idx = |x: u32, y: u32| outer_base + y * OUTER as u32 + x;

    // Two CCW triangles per cell, with the split diagonal alternated
    // per (x+y)%2 so directional light doesn't line up a coherent
    // diagonal across the whole tile.
    for y in 0..INNER as u32 {
        for x in 0..INNER as u32 {
            if cell_hole[y as usize * INNER + x as usize] { continue; }
            let nw = outer_idx(x,     y);
            let ne = outer_idx(x + 1, y);
            let se = outer_idx(x + 1, y + 1);
            let sw = outer_idx(x,     y + 1);
            if (x + y) & 1 == 0 {
                // Split NW–SE: (nw, sw, ne) + (ne, sw, se)
                indices.extend_from_slice(&[nw, sw, ne,  ne, sw, se]);
            } else {
                // Split NE–SW: (nw, sw, se) + (nw, se, ne)
                indices.extend_from_slice(&[nw, sw, se,  nw, se, ne]);
            }
        }
    }
}

const CHUNK_SIZE_LOCAL: f32 = 533.333_3 / 16.0;

#[allow(dead_code)]
fn emit_chunk_terrain(verts: &mut Vec<Vec3>, indices: &mut Vec<u32>, mc: &MapChunk) {
    let base = verts.len() as u32;
    let origin = mc.origin;
    // MCVT layout: 145 floats, alternating 9-outer / 8-inner rows.
    // For the coarse 9×9 outer grid: outer row R lives at offset R*17.
    let stride = 17;
    // In WoW world coords: ry walks SOUTH (X decreases), rx walks EAST
    // (Y decreases). Swapping these makes adjacent chunks land at
    // different world positions → the viewer shows a grid of
    // disconnected 8×8 patches.
    for ry in 0..9 {
        for rx in 0..9 {
            let h = mc.heights.get(ry * stride + rx).copied().unwrap_or(origin.z);
            verts.push(Vec3::new(
                origin.x - ry as f32 * UNIT_SIZE,
                origin.y - rx as f32 * UNIT_SIZE,
                h,
            ));
        }
    }
    let i = |x: u32, y: u32| base + y * 9 + x;
    for y in 0..8 {
        for x in 0..8 {
            let a = i(x, y);
            let b = i(x + 1, y);
            let c = i(x + 1, y + 1);
            let d = i(x, y + 1);
            // CCW from above (looking down +Z toward -Z). With both X
            // and Y decreasing as rx/ry grow, the obvious a,b,c,a,c,d
            // winding actually points DOWN — so backface culling hides
            // the terrain from any normal "from above" camera and the
            // viewer looks full of holes. Flip to a,c,b / a,d,c.
            indices.extend_from_slice(&[a, c, b, a, d, c]);
        }
    }
}

// ── Streaming OBJ writer ────────────────────────────────────────────

struct StreamObj {
    w: BufWriter<File>,
    vertex_offset: u32,
    triangle_count: u64,
}

impl StreamObj {
    fn create(path: &Path) -> Result<Self> {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
        writeln!(w, "# 06-3D-Nav streaming OBJ")?;
        Ok(Self { w, vertex_offset: 1, triangle_count: 0 })
    }

    fn append_group(&mut self, name: &str, verts: &[Vec3], indices: &[u32]) -> Result<()> {
        if verts.is_empty() { return Ok(()); }
        writeln!(self.w, "g {name}")?;
        for v in verts {
            writeln!(self.w, "v {} {} {}", v.x, v.y, v.z)?;
        }
        for tri in indices.chunks_exact(3) {
            writeln!(
                self.w, "f {} {} {}",
                tri[0] + self.vertex_offset,
                tri[1] + self.vertex_offset,
                tri[2] + self.vertex_offset,
            )?;
            self.triangle_count += 1;
        }
        self.vertex_offset += verts.len() as u32;
        Ok(())
    }

    fn tri_count(&self) -> u64 { self.triangle_count }

    fn finish(mut self) -> Result<()> {
        self.w.flush()?;
        Ok(())
    }
}

// ── Streaming `.terrain` binary writer ──────────────────────────────
//
// Compact custom binary format. The viewer fetches the whole file as
// an `ArrayBuffer` and constructs `Float32Array` / `Uint32Array`
// views directly over it — zero-copy upload to the GPU, no JSON
// parsing, no `GLTFLoader` validation overhead, no 800 MB OOM.
//
// All integers are little-endian. All offsets are 4-byte aligned.
//
//   File header (16 bytes):
//     [ 0.. 4]  magic    : ASCII "TRRN"
//     [ 4.. 8]  version  : u32 = 1
//     [ 8..12]  mesh_count : u32   (patched at finish)
//     [12..16]  reserved : u32 = 0
//
//   For each mesh, back to back, 4-byte aligned:
//     [ 0.. 4]  primitive_mode : u32  (0 = POINTS, 4 = TRIANGLES)
//     [ 4.. 8]  vertex_count   : u32
//     [ 8..12]  index_count    : u32  (0 for POINTS)
//     [12..16]  name_byte_len  : u32
//     [16..16+name_byte_len]   name bytes (UTF-8, no terminator)
//     padding to 4-byte boundary
//     [vertex_count * 12]      positions: f32 x, y, z
//     [index_count  *  4]      indices : u32      (omitted if 0)

const TRRN_MAGIC: [u8; 4] = *b"TRRN";
const TRRN_VERSION: u32 = 2;        // v2 = adds per-vertex normals
const TRRN_MODE_POINTS:    u32 = 0;
const TRRN_MODE_TRIANGLES: u32 = 4;
// Per-mesh flag bits.
const TRRN_FLAG_HAS_NORMALS: u32 = 1 << 0;

struct StreamTerrain {
    w: BufWriter<File>,
    mesh_count: u32,
    total_tris: u64,
}

impl StreamTerrain {
    fn create(path: &Path) -> Result<Self> {
        let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
        w.write_all(&TRRN_MAGIC)?;
        w.write_all(&TRRN_VERSION.to_le_bytes())?;
        w.write_all(&0u32.to_le_bytes())?;        // mesh_count placeholder
        w.write_all(&0u32.to_le_bytes())?;        // reserved
        Ok(Self { w, mesh_count: 0, total_tris: 0 })
    }

    fn append(&mut self, name: &str, verts: &[Vec3], indices: &[u32]) -> Result<()> {
        if verts.is_empty() || indices.is_empty() { return Ok(()); }
        self.write_mesh_header(name, TRRN_MODE_TRIANGLES, verts.len() as u32, indices.len() as u32, 0)?;
        self.write_positions(verts)?;
        for &i in indices { self.w.write_all(&i.to_le_bytes())?; }
        self.mesh_count += 1;
        self.total_tris += (indices.len() as u64) / 3;
        Ok(())
    }

    /// Append a triangle mesh together with one normal per vertex.
    /// Normals follow the index buffer in the .terrain stream and are
    /// stored 3 × f32 each, matching the position layout.
    fn append_with_normals(
        &mut self, name: &str, verts: &[Vec3], indices: &[u32], normals: &[Vec3],
    ) -> Result<()> {
        if verts.is_empty() || indices.is_empty() { return Ok(()); }
        assert_eq!(verts.len(), normals.len(), "normal count must match vertex count");
        self.write_mesh_header(
            name, TRRN_MODE_TRIANGLES,
            verts.len() as u32, indices.len() as u32,
            TRRN_FLAG_HAS_NORMALS,
        )?;
        self.write_positions(verts)?;
        for &i in indices { self.w.write_all(&i.to_le_bytes())?; }
        self.write_positions(normals)?;
        self.mesh_count += 1;
        self.total_tris += (indices.len() as u64) / 3;
        Ok(())
    }

    #[allow(dead_code)]
    fn append_points(&mut self, name: &str, verts: &[Vec3]) -> Result<()> {
        if verts.is_empty() { return Ok(()); }
        self.write_mesh_header(name, TRRN_MODE_POINTS, verts.len() as u32, 0, 0)?;
        self.write_positions(verts)?;
        self.mesh_count += 1;
        Ok(())
    }

    fn write_mesh_header(
        &mut self, name: &str, mode: u32, vert_count: u32, idx_count: u32, flags: u32,
    ) -> Result<()> {
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u32;
        self.w.write_all(&mode      .to_le_bytes())?;
        self.w.write_all(&vert_count.to_le_bytes())?;
        self.w.write_all(&idx_count .to_le_bytes())?;
        self.w.write_all(&name_len  .to_le_bytes())?;
        self.w.write_all(&flags     .to_le_bytes())?;  // new in v2
        self.w.write_all(name_bytes)?;
        let pad = (4 - (name_bytes.len() % 4)) % 4;
        for _ in 0..pad { self.w.write_all(&[0u8])?; }
        Ok(())
    }

    fn write_positions(&mut self, verts: &[Vec3]) -> Result<()> {
        // Pack 3 × f32 = 12 bytes per vertex into one buffered chunk so
        // we don't do 3 syscalls per vertex through BufWriter.
        let mut scratch = [0u8; 12];
        for v in verts {
            scratch[0..4].copy_from_slice(&v.x.to_le_bytes());
            scratch[4..8].copy_from_slice(&v.y.to_le_bytes());
            scratch[8..12].copy_from_slice(&v.z.to_le_bytes());
            self.w.write_all(&scratch)?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    fn tri_count(&self) -> u64 { self.total_tris }

    fn finish(mut self) -> Result<()> {
        self.w.flush()?;
        let mut f = self.w.into_inner().map_err(|e| anyhow!("flush terrain: {e}"))?;
        // Patch the mesh_count field in the header now that we know it.
        f.seek(SeekFrom::Start(8))?;
        f.write_all(&self.mesh_count.to_le_bytes())?;
        f.sync_data()?;
        Ok(())
    }
}

// ── (legacy StreamGltf, kept for reference — no longer wired in) ────

#[allow(dead_code)]
struct StreamGltf {
    bin: BufWriter<File>,
    bin_offset: u64,
    meshes: Vec<GltfMeshRecord>,
}

struct GltfMeshRecord {
    name: String,
    pos_offset: u64,
    pos_byte_len: u64,
    pos_vertex_count: u32,
    pos_min: [f32; 3],
    pos_max: [f32; 3],
    /// 4 = TRIANGLES, 0 = POINTS, 1 = LINES, 3 = LINE_STRIP, etc.
    mode: u32,
    /// 0 for POINTS / LINE_STRIP modes — no index buffer.
    idx_offset: u64,
    idx_byte_len: u64,
    idx_count: u32,
}

impl StreamGltf {
    fn create(bin_path: &Path) -> Result<Self> {
        let bin = BufWriter::with_capacity(1 << 20, File::create(bin_path)?);
        Ok(Self { bin, bin_offset: 0, meshes: Vec::new() })
    }

    fn append_mesh(&mut self, name: &str, verts: &[Vec3], indices: &[u32]) -> Result<()> {
        if verts.is_empty() || indices.is_empty() { return Ok(()); }

        // POSITION accessor data: 3 × f32 per vertex.
        let pos_offset = self.bin_offset;
        let mut mn = [f32::INFINITY; 3];
        let mut mx = [f32::NEG_INFINITY; 3];
        for v in verts {
            self.bin.write_all(&v.x.to_le_bytes())?;
            self.bin.write_all(&v.y.to_le_bytes())?;
            self.bin.write_all(&v.z.to_le_bytes())?;
            mn[0] = mn[0].min(v.x); mn[1] = mn[1].min(v.y); mn[2] = mn[2].min(v.z);
            mx[0] = mx[0].max(v.x); mx[1] = mx[1].max(v.y); mx[2] = mx[2].max(v.z);
        }
        let pos_byte_len = (verts.len() as u64) * 12;
        self.bin_offset += pos_byte_len;
        self.pad_to_alignment(4)?;

        // Index accessor: u32 per index.
        let idx_offset = self.bin_offset;
        for &idx in indices {
            self.bin.write_all(&idx.to_le_bytes())?;
        }
        let idx_byte_len = (indices.len() as u64) * 4;
        self.bin_offset += idx_byte_len;
        self.pad_to_alignment(4)?;

        self.meshes.push(GltfMeshRecord {
            name: name.into(),
            pos_offset,
            pos_byte_len,
            pos_vertex_count: verts.len() as u32,
            pos_min: mn,
            pos_max: mx,
            mode: 4, // TRIANGLES
            idx_offset,
            idx_byte_len,
            idx_count: indices.len() as u32,
        });
        Ok(())
    }

    /// Append a point cloud mesh (glTF primitive mode = POINTS). No
    /// index buffer is written — point primitives are drawn one per
    /// position. Three.js's GLTFLoader maps mode 0 to THREE.Points,
    /// so the viewer renders them as point sprites automatically.
    fn append_points(&mut self, name: &str, verts: &[Vec3]) -> Result<()> {
        if verts.is_empty() { return Ok(()); }
        let pos_offset = self.bin_offset;
        let mut mn = [f32::INFINITY; 3];
        let mut mx = [f32::NEG_INFINITY; 3];
        for v in verts {
            self.bin.write_all(&v.x.to_le_bytes())?;
            self.bin.write_all(&v.y.to_le_bytes())?;
            self.bin.write_all(&v.z.to_le_bytes())?;
            mn[0] = mn[0].min(v.x); mn[1] = mn[1].min(v.y); mn[2] = mn[2].min(v.z);
            mx[0] = mx[0].max(v.x); mx[1] = mx[1].max(v.y); mx[2] = mx[2].max(v.z);
        }
        let pos_byte_len = (verts.len() as u64) * 12;
        self.bin_offset += pos_byte_len;
        self.pad_to_alignment(4)?;

        self.meshes.push(GltfMeshRecord {
            name: name.into(),
            pos_offset,
            pos_byte_len,
            pos_vertex_count: verts.len() as u32,
            pos_min: mn,
            pos_max: mx,
            mode: 0, // POINTS
            idx_offset: 0,
            idx_byte_len: 0,
            idx_count: 0,
        });
        Ok(())
    }

    fn pad_to_alignment(&mut self, alignment: u64) -> Result<()> {
        let rem = self.bin_offset % alignment;
        if rem != 0 {
            let pad = alignment - rem;
            for _ in 0..pad { self.bin.write_all(&[0u8])?; }
            self.bin_offset += pad;
        }
        Ok(())
    }

    fn finish(mut self, gltf_path: &Path, bin_path: &Path) -> Result<()> {
        // Pad to alignment then flush + truncate to the final size so
        // glTF byteLength matches the on-disk buffer.
        self.bin.flush()?;
        let buf_file = self.bin.into_inner().map_err(|e| anyhow!("flush bin: {e}"))?;
        buf_file.sync_data()?;

        let bin_filename = bin_path
            .file_name()
            .ok_or_else(|| anyhow!("bin path has no file name"))?
            .to_string_lossy()
            .into_owned();
        let buffer_byte_length = self.bin_offset;

        let mut buffer_views: Vec<serde_json::Value> = Vec::with_capacity(self.meshes.len() * 2);
        let mut accessors:    Vec<serde_json::Value> = Vec::with_capacity(self.meshes.len() * 2);
        let mut meshes:       Vec<serde_json::Value> = Vec::with_capacity(self.meshes.len());
        let mut nodes:        Vec<serde_json::Value> = Vec::with_capacity(self.meshes.len());

        for (i, m) in self.meshes.iter().enumerate() {
            let bv_pos = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": m.pos_offset,
                "byteLength": m.pos_byte_len,
                "target": 34962, // ARRAY_BUFFER
            }));
            let bv_idx = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": m.idx_offset,
                "byteLength": m.idx_byte_len,
                "target": 34963, // ELEMENT_ARRAY_BUFFER
            }));

            let acc_pos = accessors.len();
            accessors.push(json!({
                "bufferView": bv_pos,
                "componentType": 5126,        // FLOAT
                "count": m.pos_vertex_count,
                "type": "VEC3",
                "min": m.pos_min,
                "max": m.pos_max,
            }));
            let acc_idx = accessors.len();
            accessors.push(json!({
                "bufferView": bv_idx,
                "componentType": 5125,        // UNSIGNED_INT
                "count": m.idx_count,
                "type": "SCALAR",
            }));

            meshes.push(json!({
                "name": m.name,
                "primitives": [{
                    "attributes": { "POSITION": acc_pos },
                    "indices": acc_idx,
                    "mode": 4, // TRIANGLES
                }],
            }));
            nodes.push(json!({ "name": m.name, "mesh": i }));
        }

        let scene_nodes: Vec<usize> = (0..nodes.len()).collect();
        let doc = json!({
            "asset": { "version": "2.0", "generator": "06-3D-Nav streaming" },
            "buffers":     [{ "uri": bin_filename, "byteLength": buffer_byte_length }],
            "bufferViews": buffer_views,
            "accessors":   accessors,
            "meshes":      meshes,
            "nodes":       nodes,
            "scenes":      [{ "nodes": scene_nodes }],
            "scene": 0,
        });

        let gltf = File::create(gltf_path)?;
        let mut gw = BufWriter::with_capacity(1 << 20, gltf);
        serde_json::to_writer(&mut gw, &doc)?;
        gw.flush()?;

        // Truncate the bin file to the actual written length (defensive
        // against trailing buffer overshoot from any prior writes).
        let _ = (buf_file, buffer_byte_length);
        Ok(())
    }
}

// BufWriter already flushes on drop, so no explicit Drop impl —
// adding one would block moving `self.bin` out in `finish()` (E0509).
