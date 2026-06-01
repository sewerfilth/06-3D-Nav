//! OBJ exporter. Plain-text, one file per scene.
//!
//! Group naming convention:
//!   g terrain
//!   g wmo
//!   g m2
//!   g cavity_voxels   ← rendered as points
//!   g samples         ← rendered as points
//!   g edges           ← rendered as lines
//!   g super_nodes     ← rendered as points
//!   g path            ← rendered as a polyline
//!
//! Blender's OBJ importer respects the groups; Preview.app shows
//! everything as a single object but the geometry is correct.

use std::io::{BufWriter, Write};
use std::path::Path;

use world_mesh::TriMesh;

use crate::{Error, Scene};

pub fn write(scene: &Scene, path: impl AsRef<Path>) -> Result<(), Error> {
    let file = std::fs::File::create(path.as_ref())?;
    let mut w = BufWriter::new(file);

    writeln!(w, "# 06-3D-Nav scene export — OBJ v1")?;
    writeln!(w, "# layers: terrain, wmo, m2, cavity_voxels, samples, edges, super_nodes, path")?;

    let mut v_offset: u32 = 1; // OBJ vertices are 1-indexed.

    if let Some(m) = &scene.terrain {
        v_offset = write_mesh(&mut w, "terrain", m, v_offset)?;
    }
    if let Some(m) = &scene.wmo_solids {
        v_offset = write_mesh(&mut w, "wmo", m, v_offset)?;
    }
    if let Some(m) = &scene.m2_solids {
        v_offset = write_mesh(&mut w, "m2", m, v_offset)?;
    }
    if let Some(cloud) = &scene.cavity_voxels {
        v_offset = write_points(&mut w, "cavity_voxels", &cloud.points, v_offset)?;
    }
    if !scene.sample_points.is_empty() {
        v_offset = write_points(&mut w, "samples", &scene.sample_points, v_offset)?;
    }
    if let Some(edges) = &scene.edges {
        v_offset = write_edges(&mut w, "edges", edges, v_offset)?;
    }
    if let Some(sg) = &scene.super_nodes {
        let pts: Vec<[f32; 3]> = sg.super_nodes.iter().map(|n| n.centroid).collect();
        v_offset = write_points(&mut w, "super_nodes", &pts, v_offset)?;
    }
    if !scene.path_polyline.is_empty() {
        write_polyline(&mut w, "path", &scene.path_polyline, v_offset)?;
    }

    Ok(())
}

fn write_mesh<W: Write>(w: &mut W, group: &str, mesh: &TriMesh, mut v_off: u32) -> Result<u32, Error> {
    writeln!(w, "g {group}")?;
    for v in &mesh.vertices {
        writeln!(w, "v {} {} {}", v[0], v[1], v[2])?;
    }
    for tri in mesh.indices.chunks_exact(3) {
        writeln!(w, "f {} {} {}", tri[0] + v_off, tri[1] + v_off, tri[2] + v_off)?;
    }
    v_off += mesh.vertices.len() as u32;
    Ok(v_off)
}

fn write_points<W: Write>(w: &mut W, group: &str, pts: &[[f32; 3]], mut v_off: u32) -> Result<u32, Error> {
    writeln!(w, "g {group}")?;
    for p in pts {
        writeln!(w, "v {} {} {}", p[0], p[1], p[2])?;
        writeln!(w, "p {}", v_off)?;
        v_off += 1;
    }
    Ok(v_off)
}

fn write_edges<W: Write>(w: &mut W, group: &str, edges: &transitions::EdgeGraph, mut v_off: u32) -> Result<u32, Error> {
    writeln!(w, "g {group}")?;
    // Emit each unique edge once (i < to filter).
    for v in &edges.nodes {
        writeln!(w, "v {} {} {}", v[0], v[1], v[2])?;
    }
    let base = v_off;
    v_off += edges.nodes.len() as u32;
    for (i, list) in edges.edges.iter().enumerate() {
        for e in list {
            if (i as u32) >= e.to { continue; } // dedup
            writeln!(w, "l {} {}", base + i as u32, base + e.to)?;
        }
    }
    Ok(v_off)
}

fn write_polyline<W: Write>(w: &mut W, group: &str, pts: &[[f32; 3]], mut v_off: u32) -> Result<(), Error> {
    writeln!(w, "g {group}")?;
    let start = v_off;
    for p in pts {
        writeln!(w, "v {} {} {}", p[0], p[1], p[2])?;
        v_off += 1;
    }
    let mut buf = String::from("l");
    for i in 0..pts.len() {
        use std::fmt::Write as _;
        write!(buf, " {}", start + i as u32).unwrap();
    }
    writeln!(w, "{}", buf)?;
    Ok(())
}
