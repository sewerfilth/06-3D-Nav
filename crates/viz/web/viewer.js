// 06-3D-Nav web viewer.
//
// Two distinct stages, kept independently visible for comparison:
//
//   PRE   — raw terrain/WMO/M2 mesh extracted from MPQ
//           (produced by `nav extract-map`).
//   POST  — full pipeline output: cavity voxels, sample points,
//           transition edges, super-node centroids, optional path
//           (produced by `nav generate-navmesh`).
//
// No auto-loading. The user picks a map from the dropdown, clicks
// "Parse map" to load PRE, then "Generate navmesh" to load POST. Each
// stage has an independent visibility toggle so you can compare side
// by side, overlay them, or hide either.
//
// Manifest schema:
//
//   {
//     "maps": [
//       {
//         "id":   1,
//         "name": "Kalimdor",
//         "pre":  "kalimdor_pre.gltf",   // optional — Parse button disabled if missing
//         "post": "kalimdor_post.gltf"   // optional — Generate button disabled if missing
//       }
//     ]
//   }

import * as THREE from 'three';
import { OrbitControls } from 'three/addons/controls/OrbitControls.js';

// ── .terrain loader ──────────────────────────────────────────────────
// Compact binary format produced by `nav serve`. The whole file lands
// in one ArrayBuffer; positions and indices become Typed-Array VIEWS
// over that buffer (no copy), then go straight to the GPU as a
// BufferGeometry. No JSON parsing, no GLTFLoader, no OOM at 800 MB.
//
//   Header:
//     [ 0.. 4]  magic "TRRN"
//     [ 4.. 8]  version u32
//     [ 8..12]  mesh_count u32
//     [12..16]  reserved
//   Per mesh, 4-byte aligned:
//     [ 0.. 4]  primitive_mode u32  (4 = TRIANGLES, 0 = POINTS)
//     [ 4.. 8]  vertex_count   u32
//     [ 8..12]  index_count    u32
//     [12..16]  name_byte_len  u32
//     name bytes (padded to 4)
//     positions f32 [vertex_count * 3]
//     indices   u32 [index_count]

async function fetchTerrain(url, onProgress) {
    const res = await fetch(url, { cache: 'no-store' });
    if (!res.ok) throw new Error(`${url}: ${res.status}`);
    const total = Number(res.headers.get('content-length')) || 0;
    if (!res.body || !total) {
        return res.arrayBuffer();  // small files / no content-length
    }
    const reader = res.body.getReader();
    const chunks = [];
    let received = 0;
    while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        chunks.push(value);
        received += value.byteLength;
        onProgress?.(received, total);
    }
    const buf = new Uint8Array(received);
    let off = 0;
    for (const c of chunks) { buf.set(c, off); off += c.byteLength; }
    return buf.buffer;
}

function parseTerrain(buffer) {
    const dv = new DataView(buffer);
    const magic = String.fromCharCode(dv.getUint8(0), dv.getUint8(1), dv.getUint8(2), dv.getUint8(3));
    if (magic !== 'TRRN') throw new Error(`bad magic: ${magic}`);
    const version    = dv.getUint32(4,  true);
    const meshCount  = dv.getUint32(8,  true);
    let off = 16;
    const meshes = [];
    const FLAG_HAS_NORMALS = 0x1;
    for (let i = 0; i < meshCount; i++) {
        const mode        = dv.getUint32(off + 0,  true);
        const vertexCount = dv.getUint32(off + 4,  true);
        const indexCount  = dv.getUint32(off + 8,  true);
        const nameLen     = dv.getUint32(off + 12, true);
        const flags       = version >= 2 ? dv.getUint32(off + 16, true) : 0;
        off += version >= 2 ? 20 : 16;
        const nameBytes = new Uint8Array(buffer, off, nameLen);
        const name = new TextDecoder().decode(nameBytes);
        off += nameLen;
        off += (4 - (nameLen % 4)) % 4;
        const positions = new Float32Array(buffer, off, vertexCount * 3);
        off += vertexCount * 12;
        const indices = indexCount > 0 ? new Uint32Array(buffer, off, indexCount) : null;
        off += indexCount * 4;
        let normals = null;
        if (flags & FLAG_HAS_NORMALS) {
            normals = new Float32Array(buffer, off, vertexCount * 3);
            off += vertexCount * 12;
        }
        meshes.push({ name, mode, vertexCount, indexCount, positions, indices, normals });
    }
    return { version, meshes };
}

// ── Custom terrain shader ────────────────────────────────────────────
// Uses smoothly interpolated vertex normals (computed once via
// computeVertexNormals on the BufferGeometry) instead of screen-space
// derivatives — derivatives give one normal per rasterized triangle,
// which lights every cell-quad as a flat patch and the alternating
// triangulation diagonal aliases into the "crop row" stripe pattern.
const TERRAIN_VERT = /* glsl */`
    varying vec3 vWorldPos;
    varying vec3 vNormal;
    void main() {
        vec4 wp = modelMatrix * vec4(position, 1.0);
        vWorldPos = wp.xyz;
        // normalMatrix is the inverse-transpose of the modelView's
        // 3×3 block — correct for non-uniform scale, which we don't
        // have but it's still the canonical thing.
        vNormal = normalize(normalMatrix * normal);
        gl_Position = projectionMatrix * viewMatrix * wp;
    }
`;
const TERRAIN_FRAG = /* glsl */`
    precision highp float;
    varying vec3 vWorldPos;
    varying vec3 vNormal;
    uniform vec3 uLightDir;
    uniform float uLowZ;
    uniform float uHighZ;
    void main() {
        vec3 n = normalize(vNormal);
        if (n.z < 0.0) n = -n;
        float lambert = max(dot(n, normalize(uLightDir)), 0.0);
        float ambient = 0.30;
        // Height ramp: low = bluegrey, mid = green, high = greybrown.
        float t = clamp((vWorldPos.z - uLowZ) / max(1.0, uHighZ - uLowZ), 0.0, 1.0);
        vec3 cLow  = vec3(0.18, 0.24, 0.32);
        vec3 cMid  = vec3(0.30, 0.46, 0.26);
        vec3 cHigh = vec3(0.55, 0.50, 0.42);
        vec3 base = mix(cLow, cMid, smoothstep(0.0, 0.5, t));
        base      = mix(base, cHigh, smoothstep(0.4, 1.0, t));
        // Slope shading — steeper = darker. Smoothly interpolated
        // normals here so cliffs read as cliffs without per-cell noise.
        float slope = 1.0 - clamp(n.z, 0.0, 1.0);
        base *= mix(1.0, 0.55, slope);
        gl_FragColor = vec4(base * (ambient + (1.0 - ambient) * lambert), 1.0);
    }
`;

function makeTerrainMaterial() {
    return new THREE.ShaderMaterial({
        vertexShader:   TERRAIN_VERT,
        fragmentShader: TERRAIN_FRAG,
        uniforms: {
            uLightDir: { value: new THREE.Vector3(1, -1, 1).normalize() },
            uLowZ:     { value: -500.0 },
            uHighZ:    { value:  500.0 },
        },
        side: THREE.DoubleSide,  // forgive any winding inconsistency
    });
}

const uiPanel    = document.getElementById('ui');
const btnMin     = document.getElementById('minimize');
btnMin.addEventListener('click', () => {
    const collapsed = uiPanel.classList.toggle('collapsed');
    btnMin.textContent = collapsed ? '+' : '–';
    btnMin.title = collapsed ? 'Expand panel' : 'Minimize panel';
});
const stage      = document.getElementById('stage');
const mapSel     = document.getElementById('mapSel');
const btnParse   = document.getElementById('btnParse');
const btnGen     = document.getElementById('btnGenerate');
const preStatus  = document.getElementById('preStatus');
const postStatus = document.getElementById('postStatus');
const preVisible = document.getElementById('preVisible');
const postVisible= document.getElementById('postVisible');
const status_    = document.getElementById('status');
const metaDiv    = document.getElementById('meta');

const renderer = new THREE.WebGLRenderer({ antialias: true });
renderer.setSize(window.innerWidth, window.innerHeight);
renderer.setClearColor(0x0e1014);
stage.appendChild(renderer.domElement);

const scene = new THREE.Scene();
const camera = new THREE.PerspectiveCamera(60, window.innerWidth / window.innerHeight, 0.1, 50000);
camera.position.set(200, -200, 200);
camera.up.set(0, 0, 1);

const controls = new OrbitControls(camera, renderer.domElement);
controls.enableDamping = true;

scene.add(new THREE.AmbientLight(0xffffff, 0.5));
const dir = new THREE.DirectionalLight(0xffffff, 0.7);
dir.position.set(1, -1, 1).normalize();
scene.add(dir);

// Two stage roots — flip the whole stage on/off in one toggle.
const preRoot  = new THREE.Group(); preRoot.name  = 'PRE';   scene.add(preRoot);
const postRoot = new THREE.Group(); postRoot.name = 'POST';  scene.add(postRoot);

// Per-layer roots inside each stage so the granular toggles still work.
const preLayers  = { terrain: new THREE.Group(), wmo: new THREE.Group(), m2: new THREE.Group() };
const postLayers = { cavity_voxels: new THREE.Group(), samples: new THREE.Group(),
                     edges: new THREE.Group(), super_nodes: new THREE.Group(), path: new THREE.Group() };
for (const g of Object.values(preLayers))  preRoot.add(g);
for (const g of Object.values(postLayers)) postRoot.add(g);

// Layer toggle wiring.
const LAYER_KEYS_PRE  = { L_terrain: 'terrain', L_wmo: 'wmo', L_m2: 'm2' };
const LAYER_KEYS_POST = { L_cavity: 'cavity_voxels', L_samples: 'samples',
                          L_edges: 'edges', L_supers: 'super_nodes', L_path: 'path' };
for (const id of Object.keys(LAYER_KEYS_PRE))
    document.getElementById(id).addEventListener('change', e => { preLayers[LAYER_KEYS_PRE[id]].visible = e.target.checked; });
for (const id of Object.keys(LAYER_KEYS_POST))
    document.getElementById(id).addEventListener('change', e => { postLayers[LAYER_KEYS_POST[id]].visible = e.target.checked; });

preVisible.addEventListener('change',  e => { preRoot.visible  = e.target.checked; });
postVisible.addEventListener('change', e => { postRoot.visible = e.target.checked; });

window.addEventListener('resize', () => {
    camera.aspect = window.innerWidth / window.innerHeight;
    camera.updateProjectionMatrix();
    renderer.setSize(window.innerWidth, window.innerHeight);
});

(function animate() {
    requestAnimationFrame(animate);
    controls.update();
    renderer.render(scene, camera);
})();

async function loadManifest() {
    // Prefer /api/maps if the backend is up — that returns every map
    // present in the TBC MPQ chain (continents + every instance /
    // battleground / arena), instead of the static 31-entry fallback.
    try {
        const res = await fetch('./api/maps');
        if (res.ok) {
            const data = await res.json();
            if (data.maps && data.maps.length) return data;
        }
    } catch {}
    try {
        const res = await fetch('./manifest.json');
        if (!res.ok) throw new Error(`manifest.json: ${res.status}`);
        return await res.json();
    } catch {
        status_.textContent = 'no manifest.json found — write one to enable the picker';
        return { maps: [] };
    }
}

function clearStage(root) {
    root.traverse(child => {
        if (child.geometry) child.geometry.dispose?.();
        if (child.material) child.material.dispose?.();
    });
    // Clear all children of nested layer groups but keep the groups
    // so layer toggles still find them.
    root.children.forEach(layer => {
        for (let i = layer.children.length - 1; i >= 0; i--) {
            layer.remove(layer.children[i]);
        }
    });
}

function pointsMesh(arr, color, size) {
    if (!arr || arr.length === 0) return null;
    const positions = new Float32Array(arr.length * 3);
    for (let i = 0; i < arr.length; i++) {
        positions[i * 3 + 0] = arr[i][0];
        positions[i * 3 + 1] = arr[i][1];
        positions[i * 3 + 2] = arr[i][2];
    }
    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    return new THREE.Points(geom, new THREE.PointsMaterial({ color, size, sizeAttenuation: true }));
}

function linesMesh(pairs, color) {
    if (!pairs || pairs.length === 0) return null;
    const positions = new Float32Array(pairs.length * 6);
    for (let i = 0; i < pairs.length; i++) {
        positions[i * 6 + 0] = pairs[i][0][0];
        positions[i * 6 + 1] = pairs[i][0][1];
        positions[i * 6 + 2] = pairs[i][0][2];
        positions[i * 6 + 3] = pairs[i][1][0];
        positions[i * 6 + 4] = pairs[i][1][1];
        positions[i * 6 + 5] = pairs[i][1][2];
    }
    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    return new THREE.LineSegments(geom, new THREE.LineBasicMaterial({ color }));
}

function pathMesh(points, color) {
    if (!points || points.length < 2) return null;
    const positions = new Float32Array(points.length * 3);
    for (let i = 0; i < points.length; i++) {
        positions[i * 3 + 0] = points[i][0];
        positions[i * 3 + 1] = points[i][1];
        positions[i * 3 + 2] = points[i][2];
    }
    const geom = new THREE.BufferGeometry();
    geom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    return new THREE.Line(geom, new THREE.LineBasicMaterial({ color, linewidth: 3 }));
}

async function loadPre(map) {
    if (!map.pre) { preStatus.textContent = 'not available'; return; }
    status_.textContent = `loading ${map.name}…`;
    clearStage(preRoot);

    const buf = await fetchTerrain(map.pre, (got, tot) => {
        preStatus.textContent = `downloading ${(got/1024/1024).toFixed(1)}/${(tot/1024/1024).toFixed(1)} MB`;
    });
    const { meshes } = parseTerrain(buf);
    const mat = makeTerrainMaterial();

    // Compute scene-wide Z range for the height ramp uniforms.
    let zMin = Infinity, zMax = -Infinity;
    for (const m of meshes) {
        const p = m.positions;
        for (let i = 2; i < p.length; i += 3) {
            if (p[i] < zMin) zMin = p[i];
            if (p[i] > zMax) zMax = p[i];
        }
    }
    if (isFinite(zMin) && isFinite(zMax) && zMax > zMin) {
        mat.uniforms.uLowZ .value = zMin;
        mat.uniforms.uHighZ.value = zMax;
    }

    let triCount = 0;
    for (const m of meshes) {
        const g = new THREE.BufferGeometry();
        g.setAttribute('position', new THREE.BufferAttribute(m.positions, 3));
        if (m.indices) g.setIndex(new THREE.BufferAttribute(m.indices, 1));
        // Prefer server-shipped normals — they're computed from the
        // global welded heightmap so every shared world-grid coord
        // gets the same normal regardless of which tile holds it (no
        // shading seam at the 533-y tile boundaries). Fall back to
        // computeVertexNormals only if the server didn't ship them.
        if (m.normals) {
            g.setAttribute('normal', new THREE.BufferAttribute(m.normals, 3));
        } else if (m.indices) {
            g.computeVertexNormals();
        }
        g.computeBoundingBox();
        g.computeBoundingSphere();
        const mesh = m.mode === 0
            ? new THREE.Points(g, mat)
            : new THREE.Mesh(g, mat);
        mesh.name = m.name;
        // Route to the correct layer so the L_terrain / L_wmo / L_m2
        // checkboxes actually have something to toggle once WMO/M2
        // extraction lands. Mesh names from the server are
        // "terrain_…", "wmo_…", "m2_…" by prefix.
        const layer = m.name.startsWith('wmo')     ? preLayers.wmo
                    : m.name.startsWith('m2')      ? preLayers.m2
                    :                                preLayers.terrain;
        layer.add(mesh);
        triCount += (m.indexCount || m.vertexCount) / 3;
    }

    preStatus.textContent = `loaded · ${Math.round(triCount).toLocaleString()} tris · ${meshes.length} meshes`;
    btnParse.classList.add('active');
    status_.textContent = '';
    frameScene();
    updateMeta();
}

async function loadPost(map) {
    if (!map.post) { postStatus.textContent = 'not available'; return; }
    status_.textContent = `loading navmesh for ${map.name}…`;
    clearStage(postRoot);
    const buf = await fetchTerrain(map.post);
    const { meshes } = parseTerrain(buf);
    // Per-layer materials so each kind of post artifact reads with a
    // distinct colour and the L_cavity / L_samples / L_edges /
    // L_supers / L_path checkboxes affect their own thing.
    const matCavity = new THREE.PointsMaterial({ color: 0x335577, size: 1.0, sizeAttenuation: true });
    const matSample = new THREE.PointsMaterial({ color: 0xffaa44, size: 1.5, sizeAttenuation: true });
    const matSuper  = new THREE.PointsMaterial({ color: 0xff5577, size: 3.0, sizeAttenuation: true });
    const matEdge   = new THREE.LineBasicMaterial({ color: 0x4477ff });
    const matPath   = new THREE.LineBasicMaterial({ color: 0xffff44 });
    let pts = 0;
    for (const m of meshes) {
        const g = new THREE.BufferGeometry();
        g.setAttribute('position', new THREE.BufferAttribute(m.positions, 3));
        if (m.indices) g.setIndex(new THREE.BufferAttribute(m.indices, 1));
        // Route by name prefix → layer + material.
        const isPoints = m.mode === 0 || !m.indices;
        let layer, obj;
        if (m.name.startsWith('sample')) {
            layer = postLayers.samples;       obj = new THREE.Points(g, matSample);
        } else if (m.name.startsWith('super')) {
            layer = postLayers.super_nodes;   obj = new THREE.Points(g, matSuper);
        } else if (m.name.startsWith('edge')) {
            layer = postLayers.edges;         obj = new THREE.LineSegments(g, matEdge);
        } else if (m.name.startsWith('path')) {
            layer = postLayers.path;          obj = new THREE.Line(g, matPath);
        } else if (isPoints) {
            layer = postLayers.cavity_voxels; obj = new THREE.Points(g, matCavity);
            pts += m.vertexCount;
        } else {
            layer = postLayers.cavity_voxels; obj = new THREE.Mesh  (g, makeTerrainMaterial());
        }
        obj.name = m.name;
        layer.add(obj);
    }
    postStatus.textContent = meshes.length
        ? `loaded · ${meshes.length} meshes · ${pts.toLocaleString()} points`
        : 'loaded · (empty)';
    btnGen.classList.add('active');
    status_.textContent = '';
    frameScene();
    updateMeta();
}

function frameScene() {
    // Median-of-mesh-bboxes framing. A single rogue vertex (e.g. an
    // ADT chunk whose MCVT got garbled and pushed a height to 1e30)
    // would otherwise own the scene bbox and put every real triangle
    // at the camera's origin — that's the "radial fan" look. Take each
    // mesh's bbox center + radius, sort by radius, take the median's
    // center, then size the camera from the union of the 90th-pctile
    // bboxes so outliers get clipped rather than dominate.
    const meshes = [];
    scene.traverse(o => {
        if (!o.isMesh || !o.geometry) return;
        o.geometry.computeBoundingBox?.();
        if (!o.geometry.boundingBox || o.geometry.boundingBox.isEmpty()) return;
        const b = o.geometry.boundingBox.clone().applyMatrix4(o.matrixWorld);
        const c = b.getCenter(new THREE.Vector3());
        const r = b.getSize(new THREE.Vector3()).length();
        if (!isFinite(r) || r === 0) return;
        meshes.push({ c, r, b });
    });
    if (meshes.length === 0) return;
    meshes.sort((a, b) => a.r - b.r);
    const cutoff = Math.floor(meshes.length * 0.9);
    const robust = meshes.slice(0, Math.max(1, cutoff));
    // Union of the kept bboxes.
    const box = new THREE.Box3();
    robust.forEach(m => box.union(m.b));
    if (box.isEmpty()) return;
    const center = box.getCenter(new THREE.Vector3());
    const size = box.getSize(new THREE.Vector3()).length();
    controls.target.copy(center);
    camera.position.copy(center).add(new THREE.Vector3(size * 0.7, -size * 0.7, size * 0.5));
    camera.near = Math.max(0.1, size * 0.001);
    camera.far  = Math.max(2000, size * 6);
    camera.updateProjectionMatrix();
}

function updateMeta() {
    let tris = 0;
    scene.traverse(o => { if (o.isMesh && o.geometry?.index) tris += o.geometry.index.count / 3; });
    metaDiv.innerHTML = `
        scene triangles: <b>${Math.round(tris).toLocaleString()}</b><br>
        click + drag = orbit · scroll = zoom · right-drag = pan
    `;
}

function currentMap() {
    if (!mapSel.value) return null;
    return JSON.parse(mapSel.value);
}

function resetStageBadges(map) {
    btnParse.classList.remove('active');
    btnGen.classList.remove('active');
    if (backendAvailable) {
        preStatus.textContent  = map.pre  ? 'cached — click to reload' : 'click "Parse map"';
        postStatus.textContent = map.post ? 'cached — click to reload' : 'click "Generate navmesh"';
        btnParse.disabled = false;
        btnGen.disabled   = false;
    } else {
        preStatus.textContent  = map.pre  ? 'click "Parse map"'        : 'no artifact (run `nav serve`)';
        postStatus.textContent = map.post ? 'click "Generate navmesh"' : 'no artifact (run `nav serve`)';
        btnParse.disabled = !map.pre;
        btnGen.disabled   = !map.post;
    }
}

// When running under `nav serve`, /api/info returns the data dir +
// confirms the backend is alive. Without the backend we fall back to
// "static" mode where the buttons only load already-baked artifacts.
let backendAvailable = false;
fetch('./api/info')
    .then(r => r.ok ? r.json() : Promise.reject())
    .then(info => {
        backendAvailable = true;
        metaDiv.innerHTML = `backend: <b style="color:#9be">nav serve</b> · data dir: <code>${info.data_dir}</code>`;
    })
    .catch(() => {
        backendAvailable = false;
        metaDiv.innerHTML = 'backend: <b style="color:#a76">static</b> · ' +
            'Parse / Generate disabled. Run <code>nav serve</code> to enable.';
    });

async function refreshManifest() {
    // After a bake, synthesize the updated map record from the current
    // selection + known artifact path conventions, then refresh from
    // /api/maps (or static manifest.json) to confirm. We can't rely
    // solely on manifest.json because the dropdown may have been
    // populated by /api/maps (73 entries) while manifest.json only
    // ships the legacy 31 — that mismatch was making `find()` return
    // undefined and the viewer silently never started the download.
    const cur = currentMap();
    if (!cur) return null;
    // Best-effort: try the live backend list first.
    let updated = null;
    try {
        const res = await fetch('./api/maps?t=' + Date.now());
        if (res.ok) {
            const m = await res.json();
            updated = (m.maps || []).find(x => x.internal === cur.internal);
        }
    } catch {}
    if (!updated) {
        try {
            const res = await fetch('./manifest.json?t=' + Date.now());
            if (res.ok) {
                const m = await res.json();
                updated = (m.maps || []).find(x => x.internal === cur.internal);
            }
        } catch {}
    }
    // Final fallback: synthesize from convention so loadPre still fires
    // even if the manifest is stale or the static file is missing.
    if (!updated) {
        updated = {
            ...cur,
            pre:  `artifacts/${cur.internal}_pre.terrain`,
            post: `artifacts/${cur.internal}_post.terrain`,
        };
    }
    const opt = mapSel.selectedOptions[0];
    if (opt) opt.value = JSON.stringify(updated);
    return updated;
}

async function callApi(endpoint, internal) {
    const res = await fetch(`./api/${endpoint}?map=${encodeURIComponent(internal)}`, { method: 'POST' });
    if (!res.ok) {
        let err = `${res.status} ${res.statusText}`;
        try { const j = await res.json(); if (j.error) err = j.error; } catch {}
        throw new Error(err);
    }
    return res.json();
}

// ── Progress polling ─────────────────────────────────────────────────
let progressTimer = null;
let progressTarget = null;   // statusEl + label getter for the current job

function startProgressPolling(map, label, statusEl) {
    stopProgressPolling();
    progressTarget = { map, label, statusEl };
    const tick = async () => {
        try {
            const r = await fetch('./api/progress', { cache: 'no-store' });
            if (!r.ok) return;
            const p = await r.json();
            if (!progressTarget || p.status !== 'running' || p.map !== map.internal) return;
            const pct = p.percent.toFixed(1);
            const elapsed = (p.tiles_probed / Math.max(1, p.total_slots));
            const remainingFrac = Math.max(0, 1 - elapsed);
            // Crude ETA — assume linear time per tile probe. We don't
            // know the elapsed wall-clock from the server, so just
            // surface remaining-percent which is honest about uncertainty.
            statusEl.textContent =
                `${label} ${pct}% · ${p.tiles_probed.toLocaleString()}/${p.total_slots.toLocaleString()} probed · ` +
                `${p.tiles_found.toLocaleString()} tiles loaded · ${(remainingFrac*100).toFixed(1)}% left`;
        } catch {}
    };
    tick();
    progressTimer = setInterval(tick, 350);
}

function stopProgressPolling() {
    if (progressTimer) { clearInterval(progressTimer); progressTimer = null; }
    progressTarget = null;
}

async function cancelCurrentJob() {
    try { await fetch('./api/cancel', { method: 'POST' }); } catch {}
    stopProgressPolling();
}

btnParse.addEventListener('click', async () => {
    const map = currentMap();
    if (!map) return;
    btnParse.disabled = true;
    preStatus.textContent = 'parsing…';
    status_.textContent = `parsing ${map.name} from MPQ…`;
    const parsingFor = map.internal;
    try {
        if (backendAvailable) {
            startProgressPolling(map, `parsing ${map.name}`, status_);
            const result = await callApi('parse', map.internal);
            stopProgressPolling();
            if (result.ok === false) {
                preStatus.textContent = result.status === 'cancelled' ? 'cancelled' : 'failed';
                status_.textContent = result.error || 'unknown error';
                return;
            }
            status_.textContent = `parsed: ${result.report.tiles_found} tiles, ${result.report.tris.toLocaleString()} tris`;
            const cur = currentMap();
            if (cur && cur.internal !== parsingFor) return;
            const updated = await refreshManifest();
            if (updated) await loadPre(updated);
        } else if (map.pre) {
            await loadPre(map);
        } else {
            preStatus.textContent = 'no artifact + no backend';
            status_.textContent = 'no _pre.gltf and nav serve is not running';
        }
    } catch (e) {
        stopProgressPolling();
        status_.textContent = `parse error: ${e.message}`;
        preStatus.textContent = 'failed';
    } finally {
        btnParse.disabled = false;
    }
});

btnGen.addEventListener('click', async () => {
    const map = currentMap();
    if (!map) return;
    // We deliberately do NOT disable the dropdown or the Parse button.
    // The user can switch maps mid-generate (the change handler cancels
    // the in-flight job) or queue a parse on a different map. Only the
    // Generate button itself toggles to "generating…" so a double-click
    // doesn't spam the backend.
    btnGen.disabled = true;
    postStatus.textContent = 'generating…';
    status_.textContent = `generating navmesh for ${map.name}…`;
    const generatingFor = map.internal;
    try {
        if (backendAvailable) {
            startProgressPolling(map, `generating ${map.name}`, status_);
            const result = await callApi('generate', map.internal);
            stopProgressPolling();
            if (result.ok === false) {
                postStatus.textContent = result.status === 'cancelled' ? 'cancelled' : 'failed';
                status_.textContent = result.error || 'unknown error';
                return;
            }
            // If the user switched maps while generate was running, the
            // result is for the old map — don't auto-load it into the
            // scene since they've moved on.
            const cur = currentMap();
            if (cur && cur.internal !== generatingFor) {
                status_.textContent = `navmesh ready for ${map.name} (cached)`;
            } else {
                status_.textContent = `navmesh generated for ${map.name}`;
                const updated = await refreshManifest();
                if (updated) await loadPost(updated);
            }
        } else if (map.post) {
            await loadPost(map);
        } else {
            postStatus.textContent = 'no artifact + no backend';
            status_.textContent = 'no _post.gltf and nav serve is not running';
        }
    } catch (e) {
        stopProgressPolling();
        status_.textContent = `generate error: ${e.message}`;
        postStatus.textContent = 'failed';
    } finally {
        btnGen.disabled = false;
    }
});

mapSel.addEventListener('change', async () => {
    const map = currentMap();
    if (!map) return;
    // If there's an in-flight job, cancel it so we don't churn through
    // the rest of the previous continent for nothing.
    if (backendAvailable) await cancelCurrentJob();
    clearStage(preRoot);
    clearStage(postRoot);
    resetStageBadges(map);
    btnParse.disabled = false;
    btnGen.disabled = false;
    status_.textContent = `selected ${map.name} — click Parse map / Generate navmesh`;
});

(async () => {
    const manifest = await loadManifest();
    if (!manifest.maps || manifest.maps.length === 0) {
        status_.textContent = 'manifest has no maps — bake some artifacts and add them';
        btnParse.disabled = true; btnGen.disabled = true;
        return;
    }
    for (const map of manifest.maps) {
        const opt = document.createElement('option');
        opt.value = JSON.stringify(map);
        opt.textContent = `${map.name} (id ${map.id})`;
        mapSel.appendChild(opt);
    }
    resetStageBadges(manifest.maps[0]);
    status_.textContent = `${manifest.maps.length} map${manifest.maps.length === 1 ? '' : 's'} in manifest`;
})();
