//! `nav` — end-to-end pipeline driver + query CLI.
//!
//! Subcommands:
//!   bake       — Run the full pipeline against an MPQ directory,
//!                produce `world.nav`.
//!   inspect    — Open a `world.nav` and print summary stats.
//!   query      — Plan a path between two world points; print JSON.
//!   landmark   — Closest landmark of a given kind near a point.
//!
//! See SETUP.md for the consumer-facing API examples.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use glam::Vec3;
use std::net::SocketAddr;
use std::path::PathBuf;

use nav_runtime::{NavData, Planner, NAV_FORMAT_VERSION};

mod extract;
mod serve;

#[derive(Parser, Debug)]
#[command(name = "nav", version, about = "06-3D-Nav: MPQ → world.nav pipeline + query CLI")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run the full pipeline. Produces either a single `world.nav`
    /// (all maps in one artifact, easier to ship) or per-map files
    /// (`map-0.nav`, `map-1.nav`, …) when `--per-map` is set —
    /// preferred for incremental rebakes and partial deployments.
    Bake {
        #[arg(long)]
        mpq_dir: PathBuf,
        /// Map ids to bake; default = all reachable.
        #[arg(long, value_delimiter = ',')]
        maps: Vec<u32>,
        #[arg(long, default_value = "world.nav")]
        out: PathBuf,
        /// One file per map (`map-<id>.nav` in `--out`'s directory).
        #[arg(long)]
        per_map: bool,
        /// Voxel size in yards. Smaller = denser graph, more RAM.
        #[arg(long, default_value_t = 2.0)]
        voxel_size: f32,
        /// Max neighbor radius for edge construction (yards).
        #[arg(long, default_value_t = 8.0)]
        r_max: f32,
    },
    /// Open a `world.nav` and print summary stats.
    Inspect { path: PathBuf },
    /// Plan a path and print the result as JSON.
    Query {
        path: PathBuf,
        #[arg(long)]
        map: u32,
        /// "x,y,z"
        #[arg(long)]
        start: String,
        #[arg(long)]
        goal: String,
    },
    /// Closest landmark of `kind` to `at`.
    Landmark {
        path: PathBuf,
        #[arg(long)]
        map: u32,
        /// Coastal | Peak | RoadJunction | FlightMaster | Portal | Gate | DeepWater
        #[arg(long)]
        kind: String,
        #[arg(long)]
        at: String,
    },
    /// Export the assembled mesh + sample points + edge graph as
    /// `.obj` and `.gltf` so any 3D viewer can render it. Useful
    /// during pipeline iteration — no embedded viewer needed.
    ExportMesh {
        path: PathBuf,
        #[arg(long)]
        map: u32,
        /// Output basename (`.obj` and `.gltf` are appended).
        #[arg(long, default_value = "scene")]
        out: PathBuf,
    },
    /// Run the pipeline on an already-parsed scene (e.g. produced by
    /// `nav extract-map`) and emit the POST artifact for the web
    /// viewer's "Generate navmesh" button. Currently writes an empty
    /// post-stage scene; wires real generation in as the pipeline
    /// crates land their implementations.
    GenerateNavmesh {
        /// Output basename (`_post.gltf` is appended).
        #[arg(long, default_value = "scene")]
        out: PathBuf,
    },
    /// Launch the HTTP viewer backend. Replaces the static-file
    /// approach: when the user clicks "Parse map" / "Generate
    /// navmesh" the backend runs the extraction inline, writes the
    /// .gltf into `web/artifacts/`, refreshes the manifest, and the
    /// viewer fetches the new file.
    Serve {
        /// Bind address.
        #[arg(long, default_value = "127.0.0.1:8067")]
        addr: SocketAddr,
        /// WoW TBC `Data/` directory.
        #[arg(long, env = "NAV_DATA_DIR")]
        data_dir: PathBuf,
        /// Web root (must contain viewer.html). Defaults to the
        /// `crates/viz/web/` folder relative to the binary location.
        #[arg(long)]
        web_dir: Option<PathBuf>,
        /// Subdirectory under web_dir where baked artifacts live.
        #[arg(long, default_value = "artifacts")]
        artifacts_subdir: String,
    },
}

fn parse_vec3(s: &str) -> Result<Vec3> {
    let parts: Vec<f32> = s.split(',').map(|p| p.trim().parse::<f32>().map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    if parts.len() != 3 { anyhow::bail!("expected x,y,z — got {:?}", s); }
    Ok(Vec3::new(parts[0], parts[1], parts[2]))
}

fn parse_landmark_kind(s: &str) -> Result<landmarks::LandmarkKind> {
    use landmarks::LandmarkKind::*;
    Ok(match s {
        "Coastal" | "coastal" => Coastal,
        "Peak" | "peak" => Peak,
        "RoadJunction" | "road" => RoadJunction,
        "FlightMaster" | "fm" => FlightMaster,
        "Portal" | "portal" => Portal,
        "Gate" | "gate" => Gate,
        "DeepWater" | "deep" => DeepWater,
        _ => anyhow::bail!("unknown landmark kind: {}", s),
    })
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Bake { mpq_dir, maps, out, per_map, voxel_size, r_max } => bake(mpq_dir, maps, out, per_map, voxel_size, r_max),
        Cmd::Inspect { path } => inspect(&path),
        Cmd::Query { path, map, start, goal } => query(&path, map, &start, &goal),
        Cmd::Landmark { path, map, kind, at } => landmark(&path, map, &kind, &at),
        Cmd::ExportMesh { path, map, out } => export_mesh(&path, map, &out),
        Cmd::GenerateNavmesh { out } => generate_navmesh(&out),
        Cmd::Serve { addr, data_dir, web_dir, artifacts_subdir } => run_serve(addr, data_dir, web_dir, artifacts_subdir),
    }
}

fn run_serve(addr: SocketAddr, data_dir: PathBuf, web_dir: Option<PathBuf>, artifacts_subdir: String) -> Result<()> {
    let web_dir = web_dir.unwrap_or_else(default_web_dir);
    if !web_dir.join("viewer.html").exists() {
        anyhow::bail!("web dir {} has no viewer.html — pass --web-dir to override", web_dir.display());
    }
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(serve::run(data_dir, web_dir, artifacts_subdir, addr))
}

/// Locate `crates/viz/web/` relative to the binary's location.
/// Works for both `cargo run` (target/{debug,release}/) and installed
/// binaries (../share/06-3d-nav/web/).
fn default_web_dir() -> PathBuf {
    let exe = std::env::current_exe().ok();
    let candidates: Vec<PathBuf> = exe
        .iter()
        .flat_map(|exe| {
            let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            vec![
                // target/debug or target/release
                exe_dir.join("../../crates/viz/web"),
                // installed: bin/ → share/06-3d-nav/web
                exe_dir.join("../share/06-3d-nav/web"),
                // standalone extract: crates/viz/web alongside the bin
                exe_dir.join("crates/viz/web"),
            ]
        })
        .chain(std::iter::once(PathBuf::from("crates/viz/web")))
        .collect();
    for c in &candidates {
        if c.join("viewer.html").exists() { return c.clone(); }
    }
    PathBuf::from("crates/viz/web")
}

fn generate_navmesh(out: &PathBuf) -> Result<()> {
    let scene = viz::Scene::default();
    let mut base = out.clone();
    let stem = base.file_name().and_then(|s| s.to_str()).unwrap_or("scene").to_string();
    base.set_file_name(format!("{stem}_post"));
    viz::write_scene(&scene, &base)?;
    println!("wrote {}.obj and {}.gltf", base.display(), base.display());
    Ok(())
}

fn export_mesh(_nav_path: &PathBuf, map: u32, out: &PathBuf) -> Result<()> {
    // The bake pipeline accumulates the assembled mesh into the
    // intermediate cache; once it's wired, this command reads that
    // cache and emits OBJ + glTF. For now we emit an empty scene
    // so the round-trip + file format compatibility can be verified
    // before real geometry flows.
    let scene = viz::Scene::default();
    viz::write_scene(&scene, out)?;
    println!("wrote {}.obj and {}.gltf for map {}", out.display(), out.display(), map);
    Ok(())
}

fn bake(_mpq_dir: PathBuf, maps: Vec<u32>, out: PathBuf, per_map: bool, _voxel_size: f32, _r_max: f32) -> Result<()> {
    // Currently produces an empty NavData scaffold. As the pipeline
    // crates land their real implementations, this is the integration
    // point that orchestrates them per-map.
    tracing::info!("baking maps {:?} (per_map={}) → {}", maps, per_map, out.display());

    if per_map {
        let dir = out.parent().unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(dir)?;
        for id in maps.iter().copied() {
            let nav = NavData { version: NAV_FORMAT_VERSION, maps: Vec::new() };
            let p = dir.join(format!("map-{id}.nav"));
            nav_runtime::write_nav(&nav, &p)?;
            println!("wrote {} ({} bytes)", p.display(), std::fs::metadata(&p)?.len());
        }
    } else {
        let nav = NavData { version: NAV_FORMAT_VERSION, maps: Vec::new() };
        nav_runtime::write_nav(&nav, &out)?;
        println!("wrote {} ({} bytes)", out.display(), std::fs::metadata(&out)?.len());
    }
    Ok(())
}

fn inspect(path: &PathBuf) -> Result<()> {
    let planner = Planner::open(path).with_context(|| format!("opening {}", path.display()))?;
    let maps = planner.map_ids();
    println!("nav-runtime v{}", NAV_FORMAT_VERSION);
    println!("maps: {}", maps.len());
    for m in maps {
        println!("  - {} (id {})", planner.map_name(m).unwrap_or("?"), m);
    }
    Ok(())
}

fn query(path: &PathBuf, map: u32, start: &str, goal: &str) -> Result<()> {
    let planner = Planner::open(path)?;
    let s = parse_vec3(start)?;
    let g = parse_vec3(goal)?;
    let result = planner.plan(map, s, g);
    let json = match result {
        Ok(p) => serde_json::to_string_pretty(&p)?,
        Err(e) => format!("{{\"error\": \"{}\"}}", e),
    };
    println!("{}", json);
    Ok(())
}

fn landmark(path: &PathBuf, map: u32, kind: &str, at: &str) -> Result<()> {
    let planner = Planner::open(path)?;
    let k = parse_landmark_kind(kind)?;
    let q = parse_vec3(at)?;
    let idx = planner.landmarks(map).context("map has no landmark index")?;
    match idx.closest(map, k, q, None) {
        Some(lm) => println!("{}", serde_json::to_string_pretty(lm)?),
        None => println!("{{\"error\": \"no landmarks of this kind on this map\"}}"),
    }
    Ok(())
}
