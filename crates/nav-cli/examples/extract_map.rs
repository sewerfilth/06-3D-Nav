//! Pull a single map's terrain out of real TBC MPQ archives and
//! export it as `.obj` + `.gltf` for visual inspection. Use this to
//! sanity-check the assembled navmesh before baking continents.
//!
//! ```
//! cargo run --release -p nav-cli --example extract_map -- \
//!     /path/to/Data Azeroth out/azeroth
//! ```
//!
//! The internal map name (passed in argv[2]) is the directory name
//! under `World\Maps\` in the MPQ. Some common TBC examples:
//!
//!   Map name (DB)         Internal name      English
//!   ─────────────────     ───────────────    ─────────
//!   Eastern Kingdoms      Azeroth            "the world map"
//!   Kalimdor              Kalimdor
//!   Outland               Expansion01
//!   Ragefire Chasm        RagefireChasm      Flammenschlund
//!   The Stockade          Stockades
//!   Wailing Caverns       WailingCaverns
//!   Hellfire Citadel:
//!     Ramparts            HellfireRampart
//!     Blood Furnace       HellfireDemon
//!     Shattered Halls     HellfireMilitary
//!     Magtheridon         HellfireRaid
//!
//! See https://wowdev.wiki/DBC/Map for the full DBC mapping.

use std::path::PathBuf;

use anyhow::{Context, Result};
use glam::Vec3;

use mpq::ArchiveSet;
use viz::Scene;
use world_mesh::TriMesh;
use wow_formats::adt::{Adt, MapChunk, CHUNK_SIZE, UNIT_SIZE};

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let mut args = std::env::args().skip(1);
    let data_dir = PathBuf::from(args.next().context("data dir required")?);
    let map_name = args.next().context("map name required (e.g. Azeroth, RagefireChasm)")?;
    let basename = PathBuf::from(args.next().unwrap_or_else(|| format!("{map_name}_scene")));

    eprintln!("[extract_map] opening MPQ chain in {}", data_dir.display());
    let archives = ArchiveSet::new().with_standard_tbc_chain(&data_dir)?;
    eprintln!("[extract_map] {} archives loaded:", archives.archive_paths().len());
    for p in archives.archive_paths() {
        eprintln!("              {}", p.display());
    }

    // List ADT tiles. Probing 64×64 is wasteful but simple; a real
    // bake reads the WDT first.
    let mut adts: Vec<(u32, u32, Adt)> = Vec::new();
    let mut probed = 0u32;
    eprintln!("[extract_map] scanning map '{}' for present tiles…", map_name);
    for ty in 0u32..64 {
        for tx in 0u32..64 {
            let path = Adt::mpq_path(&map_name, tx, ty);
            probed += 1;
            if !archives.exists(&path) { continue; }
            match archives.read(&path) {
                Ok(bytes) => {
                    match Adt::parse(&bytes, /*map_id=*/ 0, tx, ty) {
                        Ok(adt) => {
                            eprintln!("              tile {:>2},{:<2}: {} chunks, {} WMO refs, {} M2 refs",
                                tx, ty, adt.chunks.len(), adt.wmo_filenames.len(), adt.m2_filenames.len());
                            adts.push((tx, ty, adt));
                        }
                        Err(e) => eprintln!("              tile {},{}: parse failed: {}", tx, ty, e),
                    }
                }
                Err(e) => eprintln!("              tile {},{}: read failed: {}", tx, ty, e),
            }
        }
    }
    eprintln!("[extract_map] probed {} tile slots, found {} present", probed, adts.len());

    if adts.is_empty() {
        eprintln!("[extract_map] no ADTs found — check the map name and that the MPQ contains World\\Maps\\<name>\\");
        return Ok(());
    }

    // Assemble all tiles into one TriMesh. Each MCNK is a 9×9 grid +
    // a centered 8×8 grid (centers of each quad). We emit only the
    // outer 9×9 here — enough to see the terrain shape; the inner
    // 8×8 refinement folds in during a higher-fidelity bake.
    let mut terrain = TriMesh::default();
    for (_, _, adt) in &adts {
        for mc in &adt.chunks {
            emit_chunk_terrain(&mut terrain, mc);
        }
    }
    eprintln!("[extract_map] assembled terrain: {} tris, bounds {:?} → {:?}",
        terrain.tri_count(), terrain.bounds.min, terrain.bounds.max);

    // Names of placement assets we'd need to resolve next. Not loaded
    // here — show them so you can verify the references are present
    // in the archive chain.
    let mut wmo_refs = std::collections::BTreeSet::new();
    let mut m2_refs = std::collections::BTreeSet::new();
    for (_, _, adt) in &adts {
        for w in &adt.wmo_filenames { wmo_refs.insert(w.clone()); }
        for m in &adt.m2_filenames { m2_refs.insert(m.clone()); }
    }
    eprintln!("[extract_map] {} unique WMO refs, {} unique M2 refs", wmo_refs.len(), m2_refs.len());

    let scene = Scene {
        terrain: Some(terrain),
        ..Default::default()
    };
    viz::write_scene(&scene, &basename)?;
    println!("wrote {}.obj and {}.gltf", basename.display(), basename.display());
    println!("open either in Blender / gltf-viewer.donmccurdy.com / Preview.app");
    Ok(())
}

/// Emit one MCNK's outer 9×9 height grid as a triangle strip.
fn emit_chunk_terrain(mesh: &mut TriMesh, mc: &MapChunk) {
    let outer = build_outer_grid(mc);
    // outer is 9 rows × 9 cols, world coords. Triangulate.
    for y in 0..8 {
        for x in 0..8 {
            let i = |x: usize, y: usize| y * 9 + x;
            let a = outer[i(x, y)];
            let b = outer[i(x + 1, y)];
            let c = outer[i(x + 1, y + 1)];
            let d = outer[i(x, y + 1)];
            mesh.push_triangle(a, b, c);
            mesh.push_triangle(a, c, d);
        }
    }
}

fn build_outer_grid(mc: &MapChunk) -> Vec<Vec3> {
    let mut outer = Vec::with_capacity(81);
    let origin = mc.origin;
    // The 145 heights are stored interleaved: row 0 (9 outer), row 1
    // (8 inner offset by half), row 2 (9 outer), …, ending with row
    // 8 outer. Each "outer row" is 9 floats; each "inner row" is 8.
    // We index into that interleaved stream to recover the 9×9 outer grid.
    let stride = 17; // 9 + 8 per row pair
    for ry in 0..9 {
        for rx in 0..9 {
            let height_idx = ry * stride + rx;
            let h = mc.heights.get(height_idx).copied().unwrap_or(origin.z);
            // World position for outer vertex (rx, ry).
            // ADT internal Y descends from north — flip into a more
            // intuitive XY plane: keep MCNK's positional origin and
            // offset by chunk units.
            let p = Vec3::new(
                origin.x - rx as f32 * UNIT_SIZE,
                origin.y - ry as f32 * UNIT_SIZE,
                h,
            );
            outer.push(p);
        }
    }
    let _ = CHUNK_SIZE; // referenced for module use
    outer
}
