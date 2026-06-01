//! `nav serve` — HTTP backend for the web viewer.
//!
//! Endpoints:
//!
//!   POST /api/parse?map=<internal>     start extract for the given map
//!                                      (cancels any in-flight job).
//!                                      Returns the JSON report when the
//!                                      extraction completes.
//!   POST /api/generate?map=<internal>  run navmesh pipeline.
//!   POST /api/cancel                   cancel the current job.
//!   GET  /api/progress                 { kind, map, percent, status,
//!                                        tiles_probed, tiles_found }
//!   GET  /api/manifest                 current manifest.
//!   GET  /api/info                     server config.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

use crate::extract::{extract_map_to_files, generate_navmesh_to_files, ProgressHandle};
use mpq::ArchiveSet;

#[derive(Clone)]
struct AppState {
    data_dir: PathBuf,
    web_dir: PathBuf,
    artifacts_subdir: String,
    job: Arc<Mutex<JobSlot>>,
}

#[derive(Default, Clone)]
struct JobSlot {
    kind: String,        // "parse" | "generate" | ""
    map: String,
    status: String,      // "idle" | "running" | "done" | "failed" | "cancelled"
    progress: Option<Arc<ProgressHandle>>,
}

pub async fn run(
    data_dir: PathBuf,
    web_dir: PathBuf,
    artifacts_subdir: String,
    addr: SocketAddr,
) -> Result<()> {
    let state = Arc::new(AppState {
        data_dir: data_dir.clone(),
        web_dir: web_dir.clone(),
        artifacts_subdir: artifacts_subdir.clone(),
        job: Arc::new(Mutex::new(JobSlot {
            status: "idle".into(),
            ..Default::default()
        })),
    });

    let _ = regenerate_manifest(&state).await;

    let app = Router::new()
        .route("/api/parse",    post(api_parse))
        .route("/api/generate", post(api_generate))
        .route("/api/cancel",   post(api_cancel))
        .route("/api/progress", get (api_progress))
        .route("/api/manifest", get (api_manifest))
        .route("/api/maps",     get (api_maps))
        .route("/api/info",     get (api_info))
        .with_state(state.clone())
        .fallback_service(ServeDir::new(&web_dir).append_index_html_on_directories(true))
        .layer(CorsLayer::permissive());

    tracing::info!("nav serve listening on http://{}", addr);
    tracing::info!("  data dir : {}", data_dir.display());
    tracing::info!("  web dir  : {}", web_dir.display());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[derive(serde::Deserialize)]
struct MapQ { map: String }

async fn api_info(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    Json(json!({
        "data_dir":         s.data_dir,
        "web_dir":          s.web_dir,
        "artifacts_subdir": s.artifacts_subdir,
    }))
}

async fn api_manifest(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    match read_manifest(&s.web_dir).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Enumerate every map present in the TBC MPQ chain by scanning the
/// `(listfile)` for `World/Maps/<Internal>/<Internal>.wdt` entries.
/// This includes continents AND every instance / battleground / arena
/// the client ships — none of the hardcoded-31 limit.
async fn api_maps(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    let data_dir = s.data_dir.clone();
    let web_dir = s.web_dir.clone();
    let artifacts_subdir = s.artifacts_subdir.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<serde_json::Value> {
        let archives = ArchiveSet::new().with_standard_tbc_chain(&data_dir)?;
        let list = archives.listfile().unwrap_or_default();
        let mut maps: Vec<serde_json::Value> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for entry in list {
            // Filter to World\Maps\<Name>\<Name>.wdt
            let lower = entry.to_ascii_lowercase().replace('\\', "/");
            if !lower.starts_with("world/maps/") || !lower.ends_with(".wdt") { continue; }
            let parts: Vec<&str> = lower.split('/').collect();
            if parts.len() != 4 { continue; }
            let dir  = parts[2];
            let file = parts[3].trim_end_matches(".wdt");
            if dir != file { continue; }
            // Recover the original case from the entry.
            let parts_orig: Vec<&str> = entry.split(['\\', '/']).collect();
            if parts_orig.len() != 4 { continue; }
            let internal = parts_orig[2].to_owned();
            if !seen.insert(internal.clone()) { continue; }
            let pre_rel  = format!("{}/{}_pre.terrain",  artifacts_subdir, internal);
            let post_rel = format!("{}/{}_post.terrain", artifacts_subdir, internal);
            let pre  = if web_dir.join(&pre_rel).exists()  { json!(pre_rel)  } else { json!(null) };
            let post = if web_dir.join(&post_rel).exists() { json!(post_rel) } else { json!(null) };
            maps.push(json!({
                "id":       0,                         // legacy field, viewer doesn't strictly need it
                "internal": internal,
                "name":     pretty_name(&parts_orig[2]),
                "pre":      pre,
                "post":     post,
            }));
        }
        // Stable order — continents first (the well-known names), then
        // everything else alphabetical.
        let priority = ["Azeroth", "Kalimdor", "Expansion01"];
        maps.sort_by_key(|m| {
            let n = m.get("internal").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let p = priority.iter().position(|x| *x == n.as_str()).unwrap_or(usize::MAX);
            (p, n)
        });
        Ok(json!({ "maps": maps }))
    }).await;
    match result {
        Ok(Ok(v))  => Json(v).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        Err(e)     => (StatusCode::INTERNAL_SERVER_ERROR, format!("task: {e}")).into_response(),
    }
}

fn pretty_name(internal: &str) -> String {
    // Insert spaces before capitals: "RagefireChasm" → "Ragefire Chasm"
    let mut out = String::with_capacity(internal.len() + 4);
    for (i, c) in internal.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() && !out.ends_with(' ') {
            // only insert a space when the previous char is lowercase
            if let Some(prev) = out.chars().last() {
                if prev.is_ascii_lowercase() { out.push(' '); }
            }
        }
        out.push(c);
    }
    out
}

async fn api_progress(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    let job = s.job.lock().await.clone();
    let (percent, tiles_probed, tiles_found, total_slots) = match &job.progress {
        Some(p) => (
            p.percent(),
            p.tiles_probed.load(Ordering::Relaxed),
            p.tiles_found.load(Ordering::Relaxed),
            p.total_slots.load(Ordering::Relaxed),
        ),
        None => (0.0, 0, 0, 0),
    };
    Json(json!({
        "kind":         job.kind,
        "map":          job.map,
        "status":       job.status,
        "percent":      percent,
        "tiles_probed": tiles_probed,
        "tiles_found":  tiles_found,
        "total_slots":  total_slots,
    }))
}

async fn api_cancel(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    let job = s.job.lock().await.clone();
    if let Some(p) = &job.progress { p.request_cancel(); }
    Json(json!({"ok": true, "cancelling": job.kind != "", "map": job.map}))
}

async fn api_parse(
    State(s): State<Arc<AppState>>,
    Query(q): Query<MapQ>,
) -> impl IntoResponse {
    let internal = q.map.clone();

    // Pre-empt any in-flight job: signal cancel and wait briefly for it
    // to drop the slot. The blocking extractor checks the cancel flag
    // between every tile probe so this returns in <1 ms in practice.
    {
        let mut slot = s.job.lock().await;
        if let Some(p) = &slot.progress { p.request_cancel(); }
        let progress = ProgressHandle::new();
        *slot = JobSlot {
            kind: "parse".into(),
            map: internal.clone(),
            status: "running".into(),
            progress: Some(progress),
        };
    }

    let s_clone = s.clone();
    let internal_for_task = internal.clone();
    let progress_arc = s.job.lock().await.progress.clone().unwrap();
    let report_result = tokio::task::spawn_blocking(move || {
        let out = s_clone.web_dir
            .join(&s_clone.artifacts_subdir)
            .join(format!("{internal_for_task}_pre"));
        if let Some(parent) = out.parent() { let _ = std::fs::create_dir_all(parent); }
        extract_map_to_files(&s_clone.data_dir, &internal_for_task, &out, progress_arc)
    })
    .await;

    let (status_word, response) = match report_result {
        Ok(Ok(r)) => ("done", Json(json!({"ok": true, "report": r})).into_response()),
        Ok(Err(e)) => {
            let msg = e.to_string();
            let word = if msg.starts_with("cancelled") { "cancelled" } else { "failed" };
            let code = if word == "cancelled" { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR };
            (word, (code, Json(json!({"ok": false, "error": msg, "status": word}))).into_response())
        }
        Err(e) => ("failed", (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": format!("task: {e}")})),
        ).into_response()),
    };

    {
        let mut slot = s.job.lock().await;
        // Only flip the slot if it's still the one we set — a newer
        // parse request may already have taken ownership.
        if slot.kind == "parse" && slot.map == internal {
            slot.status = status_word.into();
        }
    }

    let _ = regenerate_manifest(&s).await;
    response
}

async fn api_generate(
    State(s): State<Arc<AppState>>,
    Query(q): Query<MapQ>,
) -> impl IntoResponse {
    let internal = q.map.clone();
    {
        let mut slot = s.job.lock().await;
        if let Some(p) = &slot.progress { p.request_cancel(); }
        *slot = JobSlot {
            kind: "generate".into(),
            map: internal.clone(),
            status: "running".into(),
            progress: Some(ProgressHandle::new()),
        };
    }

    let s_clone = s.clone();
    let internal_for_task = internal.clone();
    let report_result = tokio::task::spawn_blocking(move || {
        let out = s_clone.web_dir
            .join(&s_clone.artifacts_subdir)
            .join(format!("{internal_for_task}_post"));
        if let Some(parent) = out.parent() { let _ = std::fs::create_dir_all(parent); }
        generate_navmesh_to_files(&out)
    })
    .await;

    let (status_word, response) = match report_result {
        Ok(Ok(r))  => ("done",   Json(json!({"ok": true, "report": r})).into_response()),
        Ok(Err(e)) => ("failed", (StatusCode::INTERNAL_SERVER_ERROR,
                                  Json(json!({"ok": false, "error": e.to_string()}))).into_response()),
        Err(e)     => ("failed", (StatusCode::INTERNAL_SERVER_ERROR,
                                  Json(json!({"ok": false, "error": format!("task: {e}")}))).into_response()),
    };

    {
        let mut slot = s.job.lock().await;
        if slot.kind == "generate" && slot.map == internal {
            slot.status = status_word.into();
        }
    }

    let _ = regenerate_manifest(&s).await;
    response
}

// ── Manifest helpers ────────────────────────────────────────────────

async fn read_manifest(web_dir: &PathBuf) -> Result<serde_json::Value> {
    let path = web_dir.join("manifest.json");
    let bytes = tokio::fs::read(path).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn regenerate_manifest(s: &AppState) -> Result<()> {
    let path = s.web_dir.join("manifest.json");
    let existing: serde_json::Value = match tokio::fs::read(&path).await {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(_) => return Ok(()),
    };

    let Some(maps) = existing.get("maps").and_then(|m| m.as_array()) else { return Ok(()) };

    let mut new_maps = Vec::with_capacity(maps.len());
    for m in maps {
        let internal = m.get("internal").and_then(|v| v.as_str()).unwrap_or("");
        let pre_rel  = format!("{}/{}_pre.terrain",  s.artifacts_subdir, internal);
        let post_rel = format!("{}/{}_post.terrain", s.artifacts_subdir, internal);
        let pre  = if s.web_dir.join(&pre_rel).exists()  { json!(pre_rel)  } else { json!(null) };
        let post = if s.web_dir.join(&post_rel).exists() { json!(post_rel) } else { json!(null) };
        let mut merged: HashMap<String, serde_json::Value> = serde_json::from_value(m.clone()).unwrap_or_default();
        merged.insert("pre".into(), pre);
        merged.insert("post".into(), post);
        new_maps.push(serde_json::to_value(&merged)?);
    }

    let mut top: HashMap<String, serde_json::Value> = serde_json::from_value(existing).unwrap_or_default();
    top.insert("maps".into(), serde_json::Value::Array(new_maps));

    let serialized = serde_json::to_vec_pretty(&top)?;
    tokio::fs::write(&path, serialized).await?;
    Ok(())
}
