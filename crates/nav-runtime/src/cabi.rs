//! C ABI for nav-runtime.
//!
//! Other languages link `libnav_runtime.{so,dylib,dll}` and call:
//!
//! ```c
//! nav_handle h = nav_open("world.nav");
//! nav_vec3 start = {1318, -4641, 56};
//! nav_vec3 goal  = {2055,   286, 97};
//! nav_path *p = nav_plan(h, 1, &start, &goal);
//! if (p) {
//!     for (size_t i = 0; i < p->leg_count; i++) {
//!         printf("%zu: mode=%d (%f,%f,%f) -> (%f,%f,%f)\n",
//!             i, p->legs[i].mode,
//!             p->legs[i].from.x, p->legs[i].from.y, p->legs[i].from.z,
//!             p->legs[i].to.x,   p->legs[i].to.y,   p->legs[i].to.z);
//!     }
//!     nav_path_free(p);
//! }
//! nav_close(h);
//! ```
//!
//! A `cbindgen.toml` is provided in the crate root so consumers can
//! regenerate `nav_runtime.h` against any version.

use std::ffi::{c_char, CStr};
use std::ptr;

use glam::Vec3;

use crate::Planner;

#[repr(C)]
pub struct NavVec3 { pub x: f32, pub y: f32, pub z: f32 }

#[repr(C)]
pub enum NavLegMode { Ground = 0, Air = 1, Bridge = 2, Water = 3, Open = 4 }

#[repr(C)]
pub struct NavLeg { pub mode: NavLegMode, pub from: NavVec3, pub to: NavVec3 }

#[repr(C)]
pub struct NavPath { pub leg_count: usize, pub legs: *mut NavLeg }

/// Opaque handle; consumers treat this as a pointer.
pub struct NavHandle { planner: Planner }

#[no_mangle]
pub extern "C" fn nav_open(path: *const c_char) -> *mut NavHandle {
    if path.is_null() { return ptr::null_mut(); }
    let p = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
    match Planner::open(&p) {
        Ok(planner) => Box::into_raw(Box::new(NavHandle { planner })),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn nav_close(handle: *mut NavHandle) {
    if handle.is_null() { return; }
    unsafe { drop(Box::from_raw(handle)) };
}

#[no_mangle]
pub extern "C" fn nav_plan(
    handle: *mut NavHandle,
    map_id: u32,
    start: *const NavVec3,
    goal: *const NavVec3,
) -> *mut NavPath {
    if handle.is_null() || start.is_null() || goal.is_null() { return ptr::null_mut(); }
    let h = unsafe { &*handle };
    let s = unsafe { &*start };
    let g = unsafe { &*goal };
    let result = h.planner.plan(
        map_id,
        Vec3::new(s.x, s.y, s.z),
        Vec3::new(g.x, g.y, g.z),
    );
    let Ok(path) = result else { return ptr::null_mut(); };

    let mut legs: Vec<NavLeg> = path.legs.into_iter().map(|l| {
        let mode = match l.mode {
            mmap_bridge::LegMode::Ground => NavLegMode::Ground,
            mmap_bridge::LegMode::Air => NavLegMode::Air,
            mmap_bridge::LegMode::Bridge { .. } => NavLegMode::Bridge,
        };
        NavLeg {
            mode,
            from: NavVec3 { x: l.from.x, y: l.from.y, z: l.from.z },
            to:   NavVec3 { x: l.to.x,   y: l.to.y,   z: l.to.z   },
        }
    }).collect();

    let leg_count = legs.len();
    legs.shrink_to_fit();
    let legs_ptr = legs.as_mut_ptr();
    std::mem::forget(legs);

    Box::into_raw(Box::new(NavPath { leg_count, legs: legs_ptr }))
}

#[no_mangle]
pub extern "C" fn nav_path_free(path: *mut NavPath) {
    if path.is_null() { return; }
    let boxed = unsafe { Box::from_raw(path) };
    if !boxed.legs.is_null() {
        // Reconstruct the Vec to free.
        let _ = unsafe { Vec::from_raw_parts(boxed.legs, boxed.leg_count, boxed.leg_count) };
    }
}

/// Look up the closest landmark of the given kind. `kind` matches
/// `landmarks::LandmarkKind` numeric ordering:
/// 0=Coastal 1=Peak 2=RoadJunction 3=FlightMaster 4=Portal 5=Gate 6=DeepWater.
#[no_mangle]
pub extern "C" fn nav_closest_landmark(
    handle: *mut NavHandle,
    map_id: u32,
    kind: u32,
    p: *const NavVec3,
    out: *mut NavVec3,
) -> i32 {
    if handle.is_null() || p.is_null() || out.is_null() { return 0; }
    let h = unsafe { &*handle };
    let s = unsafe { &*p };
    let Some(idx) = h.planner.landmarks(map_id) else { return 0; };
    let kind_enum = match kind {
        0 => landmarks::LandmarkKind::Coastal,
        1 => landmarks::LandmarkKind::Peak,
        2 => landmarks::LandmarkKind::RoadJunction,
        3 => landmarks::LandmarkKind::FlightMaster,
        4 => landmarks::LandmarkKind::Portal,
        5 => landmarks::LandmarkKind::Gate,
        6 => landmarks::LandmarkKind::DeepWater,
        _ => return 0,
    };
    let q = Vec3::new(s.x, s.y, s.z);
    let Some(lm) = idx.closest(map_id, kind_enum, q, None) else { return 0; };
    unsafe {
        (*out).x = lm.pos.x; (*out).y = lm.pos.y; (*out).z = lm.pos.z;
    }
    1
}

#[no_mangle]
pub extern "C" fn nav_version() -> u32 { crate::NAV_FORMAT_VERSION }
