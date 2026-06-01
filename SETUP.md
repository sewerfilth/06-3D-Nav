# 06-3D-Nav — Setup

Standalone Rust workspace. No coupling to any bot framework, server, or web stack — the same library should be usable by anyone touching WoW TBC client data.

## Requirements

- Rust 1.75+ (stable). Install via [rustup](https://rustup.rs).
- A directory of WoW TBC `.MPQ` archives (build 8606 = `2.4.3`). Typical archive list:
  ```
  common.MPQ        common-2.MPQ      expansion.MPQ
  patch.MPQ         patch-2.MPQ       patch-3.MPQ
  enGB/locale-enGB.MPQ  (or your locale)
  ```
- ~8 GB free disk for the intermediate cache (`*.bincode.zst` between phases).

## Build

```bash
cd 06-3D-Nav
cargo build --release
```

This builds every crate. The first build takes 2–4 min (rstar, parry3d, petgraph aren't tiny).

## Run the full pipeline

Two artifact strategies. Pick based on how you ship.

### One file, all maps (default — simplest to deploy)

```bash
cargo run --release -p nav-cli -- bake \
    --mpq-dir /path/to/Data \
    --maps 0,1,530 \
    --out world.nav
```

Produces a single `world.nav` containing every requested map.
`Planner::open("world.nav")` loads them all into one queryable
index. Typical size: ~150 MB compressed per continent.

### One file per map (better for updates + partial deploys)

```bash
cargo run --release -p nav-cli -- bake \
    --mpq-dir /path/to/Data \
    --maps 0,1,530 \
    --per-map \
    --out out-dir/world.nav
```

Produces `out-dir/map-0.nav`, `out-dir/map-1.nav`, `out-dir/map-530.nav`.
`Planner::open_dir("out-dir/")` unions them at runtime. Re-baking
one map only writes that file — easier CDN diffs and easier to
ship to environments that only need a subset (e.g. PvP test realms
that only care about EK).

Outputs:
- `*.nav` — final zstd-compressed bincode graph
- `cache/` — intermediates (terrain mesh, voxel occupancy, sample points, raw edges). Re-runs skip phases whose inputs are unchanged.

## Shipping a baked navmesh

A `world.nav` is a single self-contained blob — drop it on a CDN, S3,
or a static file server and consumers fetch it once at boot. There's
nothing realm-specific in it (the file is derived purely from client
data), so the same artifact works for any TBC realm running build
8606.

Suggested layout for a multi-realm operator:

```
https://nav.example.com/
    tbc-8606/
        manifest.json   ← { "world": "world.nav", "version": 1, "size": ... }
        world.nav       ← single-file build for simple consumers
        per-map/
            map-0.nav
            map-1.nav
            map-530.nav
```

Consumers cache by the manifest's `sha256` and only re-download when
it changes. The `nav_version()` C ABI export returns the format
version so consumers can refuse mismatched files cleanly.

For embedded consumers (game clients, simulators), shipping the
`world.nav` inside the application bundle is fine — it's
client-derived data, no realm secrets.

Pipeline phases (run in order):

| Phase | Crate | What it produces |
|---|---|---|
| 2a | `mpq` | Open archives, file lookup |
| 2b | `wow-formats` | Parsed ADT, WMO, M2 chunks |
| 2c | `world-mesh` | Unified triangle soup |
| 3 | `cavity` | Voxel occupancy grid (terrain ∪ WMO ∪ M2 ⇒ solid) |
| 4 | `sampling` | Voxel-centroid or Poisson sample points |
| 5 | `transitions` | LOS-validated edges + adjacency hash |
| 6 | `retopology` | Super-node graph |
| 7 | `pathing` | A* / JPS layer |
| 7b | `mmap-bridge` | 2.5D ↔ 3D handoff (pairs with cmangos Detour mmaps) |
| 8 | `nav-runtime` | Streaming query API |
| 8b | `landmarks` | Coastal / peaks / road-junctions / flight-masters |

## Use as a library

In another Rust project's `Cargo.toml`:

```toml
[dependencies]
nav-runtime = { path = "../06-3D-Nav/crates/nav-runtime" }
landmarks   = { path = "../06-3D-Nav/crates/landmarks" }
glam        = "0.27"
```

```rust
use glam::Vec3;
use nav_runtime::Planner;
use landmarks::{LandmarkIndex, LandmarkKind, Regime};

let planner   = Planner::open("world.nav")?;
let landmarks = LandmarkIndex::open("world.landmarks")?;

// "Closest coastal point reachable from my position by swimming"
let coast = landmarks.closest(
    /*map=*/ 1, LandmarkKind::Coastal,
    Vec3::new(120.0, -3800.0, 5.0),
    Some(Regime::Water),
);

let path = planner.plan(
    Vec3::new(120.0, -3800.0, 5.0),  // start
    coast.unwrap().pos,              // goal
)?;

for leg in &path.legs {
    println!("{:?}: {:?} → {:?}", leg.mode, leg.from, leg.to);
}
```

## Use via the artifact only (no Rust)

Other languages can consume `world.nav` by linking the small C ABI we
ship in `crates/nav-runtime/cabi/`:

```c
nav_handle h = nav_open("world.nav");
nav_path  *p = nav_plan(h, &start, &goal);
for (size_t i = 0; i < p->len; i++) { ... }
nav_path_free(p);
nav_close(h);
```

Or, simplest: spawn `nav-cli query --start x,y,z --goal x,y,z` and parse the JSON output.

## Status

This is scaffold-stage. What's implemented:

- ✅ Workspace + crate layout per phase
- ✅ `mmap-bridge` data model (`Bridge`, `BridgeIndex`, `LegMode`, `UnifiedPath`)
- ✅ `landmarks` regime-aware queries (`closest`, `k_closest`, `within_radius`)
- ✅ Coastal/peak/road-junction/FM/portal/gate/deep-water taxonomy
- 🚧 MPQ reader: header + hash table + block table parsed; file extraction (compressed sectors) is the next pass
- 🚧 ADT / WMO / M2 parsers: stubs only
- 🚧 Voxelization, sampling, transitions, retopology, pathing: scaffold only

If you only need the regime-aware landmark API, the `landmarks` crate is usable today.
