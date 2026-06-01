# 06-3D-Nav

Build a 3D navigation graph for flying AI in MPQ-derived worlds (WoW TBC
client data). The output is a hashed, adjacency-driven, retopologized
flight graph that any AI client (pal, custom bot, model viewer, world
authoring tool) can A* over to actually fly between two world points
instead of crashing into mountains.

## Independence

This project is a **standalone library + CLI**. It has no dependency on
any specific bot framework, server, or web stack.

- Input: a directory of TBC `.MPQ` archives.
- Output: a `world.nav` artifact (single zstd-compressed bincode file)
  + an in-process query API (`nav-runtime::Planner`).

Consumers (cmangos-web, pal C++ runtime, our own `nav-cli`) **pull
this in** via either the file artifact or the runtime crate — they
don't co-build with it, and we don't co-build with them. The web layer
uploads / serves `world.nav` to whatever needs it.

This independence is by design: the same library should be useful to
anyone touching TBC client data, not just the cmangos-custom realm.
The sibling `pal-assets` project follows the same rule — it's an HTTP
server that happens to use the same input data, but its public API is
URL-based and it doesn't share Rust types with this crate.

## Pipeline

```
MPQ archives
   │
   ▼
ADT / WMO / M2 parsers          ← crates/wow-formats
   │
   ▼
unified triangle soup            ← crates/world-mesh
   │
   ▼
solid → air cavity (boolean)     ← crates/cavity
   │
   ▼
voxel / Poisson samples          ← crates/sampling
   │
   ▼
LOS-validated edges + hashes     ← crates/transitions
   │
   ▼
super-node retopology            ← crates/retopology
   │
   ▼
A* / JPS with cost shaping       ← crates/pathing
   │
   ▼
streaming runtime cache          ← crates/nav-runtime
```

Each phase reads a serialized intermediate produced by the previous, so
slow passes (cavity, sampling) only run once per data update.

## Phase notes

### Phase 2 — geometry acquisition

- **ADT** holds the heightmap (16 chunks × 145 verts) + texture splat
  + WMO/M2 placements for one 533⅓-yard tile.
- **WMO** is the architectural object format — sealed interiors with
  portals between groups. Critical for getting the cavity *into*
  buildings.
- **M2** is the entity/doodad mesh (trees, signs, decorations). Usually
  collision-static; we treat as opaque for flight blocking.

We do NOT need:
- Texture atlases, animations, particles, sound — geometry only.
- LOD chunks beyond level 0 — we want the densest collision form.

### Phase 3 — boolean air cavity

The plan's "boolean subtract terrain + WMOs + doodads from world bounds"
is the abstract operation. In practice doing a mesh-level CSG on a
continent-sized triangle soup is expensive and error-prone.

We voxelize instead: rasterize the union of terrain + WMO + M2 into a
3D occupancy grid, then the air cavity is just `!occupied`. This
naturally feeds Phase 4 (sampling = pick non-blocked voxels). It also
avoids the watertightness problem — voxels don't care about T-junctions.

### Phase 4 — sampling

Two strategies, both implemented:

- **Voxel-centroid**: every empty voxel becomes a node (deterministic,
  large graph).
- **Poisson-disk**: blue-noise sample in 3D, enforce min-distance from
  geometry. Gives a much smaller graph with better motion quality but
  needs a spatial index (`rstar`).

### Phase 5 — transition hashing

For each sample point, scan neighbors within `R_max` and validate a
straight-line ray via `parry3d`. Each surviving edge gets a hash:

```
key = stable_hash((round(from / G), round(to / G)))
```

where `G` is the grid quantization. Identical local connectivity in
different parts of the world map to the same hash — that's what Phase 6
exploits for retopology.

### Phase 6 — retopologizing

Cluster nodes by their full adjacency hash signature. Identical signature
= structurally interchangeable. Merge into a super-node, record member
nodes for the path projection. The super-graph is what A* actually runs
on; the member-node list is only consulted at smoothing time.

### Phase 7b — 2.5D ↔ 3D bridge (mmap handoff)

The existing pal walks via cmangos's Detour mmaps (2.5D ground). The 3D
air graph this project builds isn't useful in isolation — it has to
*hand off* cleanly to the ground graph at takeoff and back at landing.

Every air node within `H_ground` of the terrain surface (default 4y) is
tagged as **bridgeable**. Each bridgeable node holds a back-reference
to the nearest mmap poly + a touchdown world point. The path query is
unified:

```
plan(start, goal) {
    if both on ground & reachable via mmap → 2.5D path
    if both in air → 3D path
    mixed → 2.5D from start → takeoff bridge → 3D → landing bridge → 2.5D to goal
}
```

Bridges are bidirectional — the air node and the mmap poly each know
about the other. Reciprocity matters: a flap of the wings at the
bridge node is a takeoff; a stall lands at the same point. The C++
caller doesn't care which graph a leg was found on; it gets a single
polyline and pal walks/flies the segments based on each waypoint's
mode flag.

Cost shaping at the bridge: forcing pal through a takeoff has a
non-trivial penalty (taking off costs animation time and looks awkward
for short trips). The planner only crosses the bridge if the ground
path is materially worse or impossible.

### Phase 7 — pathfinding

`petgraph`-backed A* with composite cost:

```
cost = distance + α·max(0, dz) + β·turn_angle + γ·near_geometry_penalty
```

where dz penalizes climbs (gravity isn't modeled, but we want flat
direct routes by default), turn_angle is the dot-product with prior
heading, and the geometry penalty pulls trajectories away from walls.

### Phase 8 — runtime integration

The pal C++ side calls a small `nav-runtime` query — given start and
target world coords, return either a polyline of world points or an
error. We stream the region containing pal's current tile + neighbors,
keep an LRU of recent regions, eject under memory pressure.

## Library choices and why

- `parry3d` over `nphysics`: parry is the math/collision-only layer,
  no physics simulation overhead. Exact mesh-ray intersections + BVH
  for batch queries.
- `glam` over `nalgebra` for hot-path vectors: SIMD, cache-friendly.
  `nalgebra` shows up only where parry insists.
- `pathfinding` crate over hand-rolled: production-quality A* / JPS,
  generic over graph backend.
- `rstar` for proximity: R*-tree wins over kd-tree under updates (we
  don't expect updates, but R-tree is also faster on static spatial
  queries with many neighbors).
- No `manifold` (C++ CSG): voxelization sidesteps the boolean-on-mesh
  problem entirely and feeds the next phase's data structure directly.

## Build

```bash
cargo build --release
cargo run --release -p nav-cli -- --mpq-dir ~/Games/WoW-TBC/Data \
    --map azeroth --out world.nav
```

The pipeline produces `world.nav` — a single zstd-compressed bincode
file that nav-runtime maps in.
