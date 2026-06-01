//! glTF 2.0 exporter. JSON-only (no binary embedded buffers) for the
//! smallest possible diff/inspect surface; consumers that need
//! binary blobs can pipe through `gltfpack`.
//!
//! Renderers: <https://gltf-viewer.donmccurdy.com>, Blender ≥ 3.0,
//! Three.js, Babylon.js, Houdini.

use std::path::Path;

use serde_json::json;
use world_mesh::TriMesh;

use crate::{Error, Scene};

pub fn write(scene: &Scene, path: impl AsRef<Path>) -> Result<(), Error> {
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();

    let mut push_mesh = |name: &str, m: &TriMesh| {
        let positions: Vec<f32> = m.vertices.iter().flatten().copied().collect();
        let indices: Vec<u32> = m.indices.clone();
        meshes.push(json!({
            "name": name,
            "primitives": [{
                "attributes": { "POSITION": positions },
                "indices": indices,
                "mode": 4, // TRIANGLES
            }],
        }));
        nodes.push(json!({ "name": name, "mesh": meshes.len() - 1 }));
    };

    if let Some(m) = &scene.terrain { push_mesh("terrain", m); }
    if let Some(m) = &scene.wmo_solids { push_mesh("wmo", m); }
    if let Some(m) = &scene.m2_solids { push_mesh("m2", m); }

    // Points / lines are emitted as inline "extras" rather than full
    // glTF primitives — that way consumers can render them as overlays
    // without choking parsers that don't speak POINTS/LINES modes.
    let extras = json!({
        "cavity_voxels": scene.cavity_voxels.as_ref().map(|c| &c.points),
        "samples": &scene.sample_points,
        "edges": scene.edges.as_ref().map(serialize_edges),
        "super_nodes": scene.super_nodes.as_ref().map(|sg|
            sg.super_nodes.iter().map(|n| n.centroid).collect::<Vec<_>>()
        ),
        "path": &scene.path_polyline,
    });

    let doc = json!({
        "asset": { "version": "2.0", "generator": "06-3D-Nav viz" },
        "scenes": [{ "nodes": (0..nodes.len()).collect::<Vec<_>>() }],
        "scene": 0,
        "nodes": nodes,
        "meshes": meshes,
        "extras": extras,
    });

    std::fs::write(path.as_ref(), serde_json::to_vec_pretty(&doc)?)?;
    Ok(())
}

fn serialize_edges(e: &transitions::EdgeGraph) -> serde_json::Value {
    let mut lines: Vec<[[f32; 3]; 2]> = Vec::new();
    for (i, list) in e.edges.iter().enumerate() {
        for er in list {
            if (i as u32) >= er.to { continue; }
            lines.push([e.nodes[i], e.nodes[er.to as usize]]);
        }
    }
    serde_json::to_value(lines).unwrap_or(serde_json::Value::Null)
}
