//! Interactive viewer (optional, behind `viewer` feature).
//!
//! `three-d` gives us a single-file embedded canvas with mouse-orbit
//! camera, no boilerplate. Layers map to render targets so the
//! consumer can show/hide them via key chords.
//!
//! Skeleton implementation — fills in the pieces once we have real
//! meshes flowing through. Cheaper to leave the window code stubbed
//! and ensure the `Scene` shape is right than to debug
//! glutin/winit/three-d wiring on empty meshes.

use crate::Scene;

pub fn run(_scene: Scene) -> anyhow::Result<()> {
    // Wire `three_d::Window::new` here. Camera, axes, frame loop,
    // layer toggles. The Scene is the source of truth — every
    // pipeline phase pushes into it.
    anyhow::bail!("embedded viewer not yet implemented — use `nav export-mesh` and open in Blender / glTF Viewer for now");
}
